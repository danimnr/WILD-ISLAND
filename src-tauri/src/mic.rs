//! One-key microphone mute (Ctrl+Alt+M) and call timer.
//!
//! Threads (all event driven, none polls):
//! - hotkey thread: owns the only global shortcut (`RegisterHotKey` is bound to the thread that
//!   registers it) and runs a message loop. Commands wake it with a thread message.
//! - audio thread (MTA COM): owns every Core Audio object. Core Audio callbacks (device list,
//!   endpoint mute, session created, session state) only post a message to it; it re-reads the
//!   state, so callbacks never block or call back into COM. The only timer is the 3 s call
//!   grace period, and it exists only while a call is ending.
//!
//! Call detection: a capture session in the Active state that belongs to another process that is
//! not a Windows system component. The tracker keeps the call alive through brief gaps.
use std::{
    collections::{HashMap, HashSet},
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::oneshot;
use windows::{
    core::{implement, Interface, PCWSTR, PWSTR, HRESULT},
    Win32::{
        Foundation::{CloseHandle, BOOL, LPARAM, S_OK, WPARAM},
        Media::Audio::{
            eCapture, AudioSessionDisconnectReason, AudioSessionState, AudioSessionStateActive,
            Endpoints::{IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl},
            EDataFlow, ERole, IAudioSessionControl, IAudioSessionControl2, IAudioSessionEvents,
            IAudioSessionEvents_Impl, IAudioSessionManager2, IAudioSessionNotification,
            IAudioSessionNotification_Impl, IMMDevice, IMMDeviceEnumerator, IMMNotificationClient,
            IMMNotificationClient_Impl, MMDeviceEnumerator, AUDIO_VOLUME_NOTIFICATION_DATA,
            DEVICE_STATE, DEVICE_STATE_ACTIVE,
        },
        System::{
            Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED},
            Threading::{GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION},
        },
        UI::{
            Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT},
            Shell::PropertiesSystem::PROPERTYKEY,
            WindowsAndMessaging::{GetMessageW, PeekMessageW, PostThreadMessageW, MSG, PM_NOREMOVE, WM_APP, WM_HOTKEY, WM_QUIT, WM_USER},
        },
    },
};
use crate::{state::SharedState, store};

const SHORTCUT: &str = "Ctrl+Alt+M";
const HOTKEY_ID: i32 = 0x57_49; // "WI"
const VK_M: u32 = 0x4D;
const WM_HOTKEY_REQUEST: u32 = WM_APP + 1;
/// A call ends once no foreign capture session has been active for longer than this.
const CALL_GRACE: Duration = Duration::from_secs(3);
/// Win32 ERROR_HOTKEY_ALREADY_REGISTERED.
const ERROR_HOTKEY_ALREADY_REGISTERED: u32 = 1409;
/// Capture sessions of these processes are Windows plumbing, never a call.
const IGNORED_PROCESSES: &[&str] = &[
    "svchost.exe", "audiodg.exe", "system", "searchhost.exe", "searchapp.exe", "shellexperiencehost.exe",
    "startmenuexperiencehost.exe", "textinputhost.exe", "sihost.exe", "ctfmon.exe",
];

// ---------------------------------------------------------------------------------------------
// Call timer state machine (pure, unit tested)
// ---------------------------------------------------------------------------------------------

/// Starts when a foreign capture session becomes active; ends when none has been active for
/// longer than `grace`. A short gap inside the grace period does not restart the timer.
#[derive(Debug, Clone)]
pub struct CallTracker {
    grace: Duration,
    started: Option<Instant>,
    inactive_since: Option<Instant>,
}

impl CallTracker {
    pub fn new(grace: Duration) -> Self { Self { grace, started: None, inactive_since: None } }

    pub fn in_call(&self) -> bool { self.started.is_some() }

    /// Feed the current activity. Returns true when `in_call` changed.
    pub fn update(&mut self, now: Instant, active: bool) -> bool {
        if active {
            self.inactive_since = None;
            if self.started.is_none() {
                self.started = Some(now);
                return true;
            }
            return false;
        }
        if self.started.is_none() { return false; }
        let since = *self.inactive_since.get_or_insert(now);
        if now.saturating_duration_since(since) > self.grace {
            self.started = None;
            self.inactive_since = None;
            return true;
        }
        false
    }

    /// Whole seconds since the call started (the grace period counts: the call has not ended yet).
    pub fn seconds(&self, now: Instant) -> Option<u64> {
        self.started.map(|start| now.saturating_duration_since(start).as_secs())
    }

    /// When the call will be declared over if nothing becomes active; `None` when no timer is needed.
    pub fn deadline(&self) -> Option<Instant> {
        match (self.started, self.inactive_since) {
            (Some(_), Some(since)) => Some(since + self.grace + Duration::from_millis(1)),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Public data
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MicState {
    /// True when at least one capture device exists and every one of them is muted.
    pub muted: bool,
    /// Number of active capture endpoints.
    pub devices: u32,
    pub in_call: bool,
    pub call_seconds: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct HotkeyStatus {
    pub enabled: bool,
    pub registered: bool,
    pub shortcut: &'static str,
    /// Spanish message when enabling failed (e.g. another app owns the shortcut).
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct MicConfig {
    #[serde(default = "default_true")]
    hotkey_enabled: bool,
}
fn default_true() -> bool { true }
impl Default for MicConfig {
    fn default() -> Self { Self { hotkey_enabled: true } }
}

struct Inner {
    muted: bool,
    devices: u32,
    tracker: CallTracker,
    published: (bool, u32, bool),
    hotkey: HotkeyStatus,
}

impl Inner {
    fn state(&self, now: Instant) -> MicState {
        MicState { muted: self.muted, devices: self.devices, in_call: self.tracker.in_call(), call_seconds: self.tracker.seconds(now) }
    }
}

type Shared = Arc<Mutex<Inner>>;
fn lock(inner: &Shared) -> std::sync::MutexGuard<'_, Inner> { inner.lock().unwrap_or_else(|e| e.into_inner()) }

enum Msg {
    /// Toggle mute on every capture endpoint; the reply carries the new state.
    Toggle(Option<oneshot::Sender<Result<MicState, String>>>),
    /// The device list changed.
    Rescan,
    /// Mute state or a session changed.
    Refresh,
    Quit,
}

struct HotkeyRequest {
    enabled: bool,
    reply: Option<oneshot::Sender<HotkeyStatus>>,
}

/// Managed Tauri state.
pub struct MicService {
    inner: Shared,
    audio: mpsc::Sender<Msg>,
    hotkey: mpsc::Sender<HotkeyRequest>,
    hotkey_thread: u32,
    config_path: std::path::PathBuf,
    done: Mutex<Option<(mpsc::Receiver<()>, mpsc::Receiver<()>)>>,
}

impl MicService {
    /// Stops both threads (unregisters the hotkey and all Core Audio callbacks). Idempotent.
    pub fn shutdown(&self) {
        let Some((audio_done, hotkey_done)) = self.done.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        let _ = self.audio.send(Msg::Quit);
        unsafe { let _ = PostThreadMessageW(self.hotkey_thread, WM_QUIT, WPARAM(0), LPARAM(0)); }
        // Bounded: a stuck COM call must never hang the exit.
        let _ = audio_done.recv_timeout(Duration::from_millis(800));
        let _ = hotkey_done.recv_timeout(Duration::from_millis(800));
    }
}

impl Drop for MicService {
    fn drop(&mut self) { self.shutdown(); }
}

// ---------------------------------------------------------------------------------------------
// Tauri integration
// ---------------------------------------------------------------------------------------------

pub fn init(app: &AppHandle, shared: &Arc<SharedState>) -> Result<(), Box<dyn std::error::Error>> {
    let config_path = store::path(app, "mic.json")?;
    let config: MicConfig = match store::load(&config_path) {
        Ok(config) => config,
        Err(error) => {
            shared.report(app, format!("No se pudo leer la configuración del micrófono: {error}"));
            MicConfig::default()
        }
    };
    let inner: Shared = Arc::new(Mutex::new(Inner {
        muted: false,
        devices: 0,
        tracker: CallTracker::new(CALL_GRACE),
        published: (false, 0, false),
        hotkey: HotkeyStatus { enabled: config.hotkey_enabled, registered: false, shortcut: SHORTCUT, error: None },
    }));

    let (audio_tx, audio_rx) = mpsc::channel::<Msg>();
    let (audio_done_tx, audio_done_rx) = mpsc::channel::<()>();
    {
        let (app, shared, inner, tx) = (app.clone(), shared.clone(), inner.clone(), audio_tx.clone());
        std::thread::Builder::new().name("wild-island-mic-audio".into())
            .spawn(move || {
                audio_thread(&app, &shared, &inner, audio_rx, tx);
                let _ = audio_done_tx.send(());
            })?;
    }

    let (hotkey_tx, hotkey_rx) = mpsc::channel::<HotkeyRequest>();
    let (hotkey_done_tx, hotkey_done_rx) = mpsc::channel::<()>();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<u32>(1);
    {
        let (app, shared, inner, tx) = (app.clone(), shared.clone(), inner.clone(), audio_tx.clone());
        std::thread::Builder::new().name("wild-island-mic-hotkey".into())
            .spawn(move || {
                hotkey_thread(&app, &shared, &inner, &tx, hotkey_rx, ready_tx);
                let _ = hotkey_done_tx.send(());
            })?;
    }
    let hotkey_thread = ready_rx.recv_timeout(Duration::from_secs(5))
        .map_err(|_| "El hilo del atajo del micrófono no se inició.")?;

    app.manage(MicService {
        inner, audio: audio_tx, hotkey: hotkey_tx, hotkey_thread, config_path,
        done: Mutex::new(Some((audio_done_rx, hotkey_done_rx))),
    });

    // Release the shortcut and callbacks when the window goes away (tray exit relies on the OS
    // releasing them at process teardown).
    if let Some(window) = app.get_webview_window("main") {
        let handle = app.clone();
        window.on_window_event(move |event| {
            if matches!(event, tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed) {
                handle.state::<MicService>().shutdown();
            }
        });
    }
    Ok(())
}

#[tauri::command]
pub fn mic_state(service: State<'_, MicService>) -> MicState {
    lock(&service.inner).state(Instant::now())
}

#[tauri::command]
pub async fn mic_toggle(service: State<'_, MicService>) -> Result<MicState, String> {
    let (reply, result) = oneshot::channel();
    service.audio.send(Msg::Toggle(Some(reply)))
        .map_err(|_| "El servicio de micrófono no está disponible.".to_string())?;
    result.await.map_err(|_| "El servicio de micrófono se ha detenido.".to_string())?
}

#[tauri::command]
pub fn mic_hotkey_status(service: State<'_, MicService>) -> HotkeyStatus {
    lock(&service.inner).hotkey.clone()
}

/// Enables/disables the global shortcut. The preference is persisted even if registration fails
/// (the returned status carries the Spanish error, e.g. the shortcut belongs to another app).
#[tauri::command]
pub async fn mic_set_hotkey(enabled: bool, service: State<'_, MicService>) -> Result<HotkeyStatus, String> {
    let (reply, result) = oneshot::channel();
    service.hotkey.send(HotkeyRequest { enabled, reply: Some(reply) })
        .map_err(|_| "El atajo del micrófono no está disponible.".to_string())?;
    unsafe { PostThreadMessageW(service.hotkey_thread, WM_HOTKEY_REQUEST, WPARAM(0), LPARAM(0)) }
        .map_err(|error| format!("No se pudo contactar con el atajo del micrófono: {error}"))?;
    let status = result.await.map_err(|_| "El atajo del micrófono se ha detenido.".to_string())?;
    store::save(&service.config_path, &MicConfig { hotkey_enabled: enabled })
        .map_err(|error| format!("No se pudo guardar el ajuste del atajo: {error}"))?;
    Ok(status)
}

// ---------------------------------------------------------------------------------------------
// Hotkey thread
// ---------------------------------------------------------------------------------------------

fn hotkey_message(error: &windows::core::Error) -> String {
    if error.code() == HRESULT::from_win32(ERROR_HOTKEY_ALREADY_REGISTERED) {
        format!("El atajo {SHORTCUT} ya está en uso por otra aplicación.")
    } else {
        format!("No se pudo registrar el atajo {SHORTCUT}: {error}")
    }
}

fn apply_hotkey(app: &AppHandle, shared: &SharedState, inner: &Shared, enabled: bool, registered: &mut bool) -> HotkeyStatus {
    let mut error = None;
    unsafe {
        if enabled && !*registered {
            match RegisterHotKey(None, HOTKEY_ID, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, VK_M) {
                Ok(()) => *registered = true,
                Err(e) => error = Some(hotkey_message(&e)),
            }
        } else if !enabled && *registered {
            let _ = UnregisterHotKey(None, HOTKEY_ID);
            *registered = false;
        }
    }
    let status = HotkeyStatus { enabled, registered: *registered, shortcut: SHORTCUT, error };
    lock(inner).hotkey = status.clone();
    if let Some(message) = &status.error { shared.report(app, message.clone()); }
    if let Err(e) = app.emit("mic-hotkey", &status) { eprintln!("No se pudo enviar el estado del atajo: {e}"); }
    status
}

fn hotkey_thread(
    app: &AppHandle, shared: &SharedState, inner: &Shared, audio: &mpsc::Sender<Msg>,
    requests: mpsc::Receiver<HotkeyRequest>, ready: mpsc::SyncSender<u32>,
) {
    let mut registered = false;
    unsafe {
        // Force the thread message queue into existence before anyone posts to it.
        let mut message = MSG::default();
        let _ = PeekMessageW(&mut message, None, WM_USER, WM_USER, PM_NOREMOVE);
        let _ = ready.send(GetCurrentThreadId());

        let initial = lock(inner).hotkey.enabled;
        if initial { apply_hotkey(app, shared, inner, true, &mut registered); }

        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            match message.message {
                WM_HOTKEY if message.wParam.0 == HOTKEY_ID as usize => { let _ = audio.send(Msg::Toggle(None)); }
                WM_HOTKEY_REQUEST => {
                    while let Ok(request) = requests.try_recv() {
                        let status = apply_hotkey(app, shared, inner, request.enabled, &mut registered);
                        if let Some(reply) = request.reply { let _ = reply.send(status); }
                    }
                }
                _ => {}
            }
        }
        if registered { let _ = UnregisterHotKey(None, HOTKEY_ID); }
    }
}

// ---------------------------------------------------------------------------------------------
// Core Audio callbacks: they only wake the audio thread
// ---------------------------------------------------------------------------------------------

#[implement(IMMNotificationClient)]
struct DeviceEvents { tx: mpsc::Sender<Msg> }

impl IMMNotificationClient_Impl for DeviceEvents_Impl {
    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> windows::core::Result<()> { let _ = self.tx.send(Msg::Rescan); Ok(()) }
    fn OnDeviceAdded(&self, _id: &PCWSTR) -> windows::core::Result<()> { let _ = self.tx.send(Msg::Rescan); Ok(()) }
    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> windows::core::Result<()> { let _ = self.tx.send(Msg::Rescan); Ok(()) }
    fn OnDefaultDeviceChanged(&self, _flow: EDataFlow, _role: ERole, _id: &PCWSTR) -> windows::core::Result<()> { Ok(()) }
    fn OnPropertyValueChanged(&self, _id: &PCWSTR, _key: &PROPERTYKEY) -> windows::core::Result<()> { Ok(()) }
}

#[implement(IAudioEndpointVolumeCallback)]
struct VolumeEvents { tx: mpsc::Sender<Msg> }

impl IAudioEndpointVolumeCallback_Impl for VolumeEvents_Impl {
    fn OnNotify(&self, _data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows::core::Result<()> { let _ = self.tx.send(Msg::Refresh); Ok(()) }
}

#[implement(IAudioSessionNotification)]
struct SessionCreated { tx: mpsc::Sender<Msg> }

impl IAudioSessionNotification_Impl for SessionCreated_Impl {
    fn OnSessionCreated(&self, _session: Option<&IAudioSessionControl>) -> windows::core::Result<()> { let _ = self.tx.send(Msg::Refresh); Ok(()) }
}

#[implement(IAudioSessionEvents)]
struct SessionEvents { tx: mpsc::Sender<Msg> }

impl IAudioSessionEvents_Impl for SessionEvents_Impl {
    fn OnDisplayNameChanged(&self, _n: &PCWSTR, _c: *const windows::core::GUID) -> windows::core::Result<()> { Ok(()) }
    fn OnIconPathChanged(&self, _n: &PCWSTR, _c: *const windows::core::GUID) -> windows::core::Result<()> { Ok(()) }
    fn OnSimpleVolumeChanged(&self, _v: f32, _m: BOOL, _c: *const windows::core::GUID) -> windows::core::Result<()> { Ok(()) }
    fn OnChannelVolumeChanged(&self, _n: u32, _a: *const f32, _c: u32, _e: *const windows::core::GUID) -> windows::core::Result<()> { Ok(()) }
    fn OnGroupingParamChanged(&self, _g: *const windows::core::GUID, _c: *const windows::core::GUID) -> windows::core::Result<()> { Ok(()) }
    fn OnStateChanged(&self, _state: AudioSessionState) -> windows::core::Result<()> { let _ = self.tx.send(Msg::Refresh); Ok(()) }
    fn OnSessionDisconnected(&self, _reason: AudioSessionDisconnectReason) -> windows::core::Result<()> { let _ = self.tx.send(Msg::Refresh); Ok(()) }
}

// ---------------------------------------------------------------------------------------------
// Audio thread
// ---------------------------------------------------------------------------------------------

struct SessionReg { control: IAudioSessionControl, events: IAudioSessionEvents }

impl Drop for SessionReg {
    fn drop(&mut self) { unsafe { let _ = self.control.UnregisterAudioSessionNotification(&self.events); } }
}

struct Endpoint {
    volume: IAudioEndpointVolume,
    volume_events: IAudioEndpointVolumeCallback,
    manager: IAudioSessionManager2,
    created_events: IAudioSessionNotification,
    sessions: HashMap<String, SessionReg>,
}

impl Endpoint {
    fn open(device: &IMMDevice, tx: &mpsc::Sender<Msg>) -> windows::core::Result<Self> {
        unsafe {
            let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
            let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
            let volume_events: IAudioEndpointVolumeCallback = VolumeEvents { tx: tx.clone() }.into();
            let created_events: IAudioSessionNotification = SessionCreated { tx: tx.clone() }.into();
            volume.RegisterControlChangeNotify(&volume_events)?;
            if let Err(error) = manager.RegisterSessionNotification(&created_events) {
                let _ = volume.UnregisterControlChangeNotify(&volume_events);
                return Err(error);
            }
            Ok(Self { volume, volume_events, manager, created_events, sessions: HashMap::new() })
        }
    }

    /// Registers state callbacks on new sessions, forgets ended ones and reports whether a
    /// foreign (call-like) session is active right now.
    fn sync_sessions(&mut self, tx: &mpsc::Sender<Msg>) -> bool {
        let mut active = false;
        let mut seen = HashSet::new();
        unsafe {
            let Ok(enumerator) = self.manager.GetSessionEnumerator() else { return false };
            let Ok(count) = enumerator.GetCount() else { return false };
            for index in 0..count {
                let Ok(control) = enumerator.GetSession(index) else { continue };
                let Ok(control2) = control.cast::<IAudioSessionControl2>() else { continue };
                let Some(id) = take_string(control2.GetSessionInstanceIdentifier()) else { continue };
                seen.insert(id.clone());
                if !self.sessions.contains_key(&id) {
                    let events: IAudioSessionEvents = SessionEvents { tx: tx.clone() }.into();
                    if control.RegisterAudioSessionNotification(&events).is_ok() {
                        self.sessions.insert(id, SessionReg { control: control.clone(), events });
                    }
                }
                // Read the state after registering: no transition can slip between both.
                if !active && control.GetState().map_or(false, |state| state == AudioSessionStateActive) && is_foreign(&control2) {
                    active = true;
                }
            }
        }
        self.sessions.retain(|id, _| seen.contains(id));
        active
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.sessions.clear();
        unsafe {
            let _ = self.manager.UnregisterSessionNotification(&self.created_events);
            let _ = self.volume.UnregisterControlChangeNotify(&self.volume_events);
        }
    }
}

/// Converts a CoTaskMem string result into a `String`, freeing the native buffer.
unsafe fn take_string(value: windows::core::Result<PWSTR>) -> Option<String> {
    let pointer = value.ok()?;
    if pointer.is_null() { return None; }
    let text = pointer.to_string().ok();
    CoTaskMemFree(Some(pointer.0 as *const _));
    text
}

fn process_name(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0u16; 520];
        let mut size = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut size);
        let _ = CloseHandle(handle);
        result.ok()?;
        let path = String::from_utf16_lossy(&buffer[..size as usize]);
        Some(path.rsplit(['\\', '/']).next().unwrap_or(&path).to_string())
    }
}

/// A session of another process that is not Windows plumbing or this app.
fn is_foreign(control: &IAudioSessionControl2) -> bool {
    unsafe {
        if control.IsSystemSoundsSession() == S_OK { return false; }
        let pid = control.GetProcessId().unwrap_or(0);
        if pid == 0 || pid == 4 || pid == std::process::id() { return false; }
        match process_name(pid) {
            Some(name) => !IGNORED_PROCESSES.iter().any(|ignored| name.eq_ignore_ascii_case(ignored)),
            None => true, // cannot inspect it: it is still another app capturing audio
        }
    }
}

struct Audio {
    app: AppHandle,
    shared: Arc<SharedState>,
    inner: Shared,
    tx: mpsc::Sender<Msg>,
    enumerator: IMMDeviceEnumerator,
    endpoints: HashMap<String, Endpoint>,
    /// Mute state new endpoints must adopt (follows what we observe on the existing ones).
    desired_muted: bool,
}

impl Audio {
    fn rescan(&mut self) {
        unsafe {
            let collection = match self.enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) {
                Ok(collection) => collection,
                Err(error) => {
                    self.shared.report(&self.app, format!("No se pudieron listar los micrófonos: {error}"));
                    return;
                }
            };
            let count = collection.GetCount().unwrap_or(0);
            let mut present = HashSet::new();
            for index in 0..count {
                let Ok(device) = collection.Item(index) else { continue };
                let Some(id) = take_string(device.GetId()) else { continue };
                present.insert(id.clone());
                if self.endpoints.contains_key(&id) { continue; }
                match Endpoint::open(&device, &self.tx) {
                    Ok(endpoint) => {
                        if self.desired_muted { let _ = endpoint.volume.SetMute(BOOL::from(true), std::ptr::null()); }
                        self.endpoints.insert(id, endpoint);
                    }
                    Err(error) => self.shared.report(&self.app, format!("No se pudo abrir un micrófono: {error}")),
                }
            }
            self.endpoints.retain(|id, _| present.contains(id));
        }
    }

    /// Re-reads mute and call state, updates the shared snapshot and emits on change.
    fn refresh(&mut self) -> MicState {
        let mut active = false;
        let mut all_muted = true;
        let mut readable = 0u32;
        for endpoint in self.endpoints.values_mut() {
            if let Ok(muted) = unsafe { endpoint.volume.GetMute() } {
                readable += 1;
                if !muted.as_bool() { all_muted = false; }
            }
            if endpoint.sync_sessions(&self.tx) { active = true; }
        }
        let muted = readable > 0 && all_muted;
        if readable > 0 { self.desired_muted = muted; }
        let devices = self.endpoints.len() as u32;
        let now = Instant::now();
        let (state, changed) = {
            let mut inner = lock(&self.inner);
            inner.tracker.update(now, active);
            inner.muted = muted;
            inner.devices = devices;
            let key = (muted, devices, inner.tracker.in_call());
            let changed = key != inner.published;
            inner.published = key;
            (inner.state(now), changed)
        };
        if changed {
            if let Err(error) = self.app.emit("mic-state", &state) { eprintln!("No se pudo enviar el estado del micrófono: {error}"); }
        }
        state
    }

    fn toggle(&mut self) -> Result<MicState, String> {
        let observed = self.refresh();
        if self.endpoints.is_empty() { return Err("No hay ningún micrófono activo.".to_string()); }
        let target = !observed.muted;
        self.desired_muted = target;
        let mut failures = 0;
        for endpoint in self.endpoints.values() {
            if unsafe { endpoint.volume.SetMute(BOOL::from(target), std::ptr::null()) }.is_err() { failures += 1; }
        }
        let state = self.refresh();
        if failures > 0 {
            return Err(if failures == 1 { "No se pudo cambiar el silencio de un micrófono.".to_string() }
                else { format!("No se pudo cambiar el silencio de {failures} micrófonos.") });
        }
        Ok(state)
    }
}

fn audio_thread(app: &AppHandle, shared: &Arc<SharedState>, inner: &Shared, rx: mpsc::Receiver<Msg>, tx: mpsc::Sender<Msg>) {
    unsafe {
        if let Err(error) = CoInitializeEx(None, COINIT_MULTITHREADED).ok() {
            shared.report(app, format!("No se pudo iniciar el audio del sistema: {error}"));
            return;
        }
        let enumerator: IMMDeviceEnumerator = match CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) {
            Ok(enumerator) => enumerator,
            Err(error) => {
                shared.report(app, format!("No se pudo acceder a los dispositivos de audio: {error}"));
                CoUninitialize();
                return;
            }
        };
        let device_events: IMMNotificationClient = DeviceEvents { tx: tx.clone() }.into();
        if let Err(error) = enumerator.RegisterEndpointNotificationCallback(&device_events) {
            shared.report(app, format!("No se pudo vigilar los micrófonos conectados: {error}"));
        }
        let mut audio = Audio {
            app: app.clone(), shared: shared.clone(), inner: inner.clone(), tx, enumerator: enumerator.clone(),
            endpoints: HashMap::new(), desired_muted: false,
        };
        audio.rescan();
        audio.refresh();

        loop {
            let deadline = lock(&audio.inner).tracker.deadline();
            let first = match deadline {
                None => match rx.recv() { Ok(message) => Some(message), Err(_) => break },
                Some(deadline) => match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(message) => Some(message),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                },
            };
            let (mut toggles, mut rescan, mut quit) = (Vec::new(), false, false);
            for message in first.into_iter().chain(rx.try_iter()) {
                match message {
                    Msg::Toggle(reply) => toggles.push(reply),
                    Msg::Rescan => rescan = true,
                    Msg::Refresh => {}
                    Msg::Quit => quit = true,
                }
            }
            if quit { break; }
            if rescan { audio.rescan(); }
            audio.refresh();
            for reply in toggles {
                let result = audio.toggle();
                match reply {
                    Some(reply) => { let _ = reply.send(result); }
                    None => if let Err(message) = result { let _ = audio.app.emit("mic-error", message); },
                }
            }
        }

        let _ = enumerator.UnregisterEndpointNotificationCallback(&device_events);
        drop(audio); // unregisters endpoint and session callbacks before COM goes away
        drop(device_events);
        drop(enumerator);
        CoUninitialize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration { Duration::from_secs(n) }

    #[test]
    fn starts_when_active_and_counts_seconds() {
        let t0 = Instant::now();
        let mut tracker = CallTracker::new(CALL_GRACE);
        assert!(!tracker.in_call());
        assert_eq!(tracker.seconds(t0), None);
        assert!(tracker.update(t0, true));
        assert!(!tracker.update(t0 + secs(1), true));
        assert_eq!(tracker.seconds(t0 + secs(75)), Some(75));
        assert_eq!(tracker.deadline(), None);
    }

    #[test]
    fn inactive_without_call_is_noop() {
        let t0 = Instant::now();
        let mut tracker = CallTracker::new(CALL_GRACE);
        assert!(!tracker.update(t0, false));
        assert!(!tracker.in_call());
        assert_eq!(tracker.deadline(), None);
    }

    #[test]
    fn ends_only_after_grace_is_exceeded() {
        let t0 = Instant::now();
        let mut tracker = CallTracker::new(CALL_GRACE);
        tracker.update(t0, true);
        assert!(!tracker.update(t0 + secs(10), false));
        assert!(tracker.in_call());
        // exactly the grace period is still a call (strictly greater than 3 s ends it)
        assert!(!tracker.update(t0 + secs(13), false));
        assert!(tracker.in_call());
        assert_eq!(tracker.seconds(t0 + secs(13)), Some(13), "grace time still counts");
        assert!(tracker.update(t0 + secs(13) + Duration::from_millis(1), false));
        assert!(!tracker.in_call());
        assert_eq!(tracker.seconds(t0 + secs(14)), None);
        assert_eq!(tracker.deadline(), None);
    }

    #[test]
    fn deadline_triggers_the_end() {
        let t0 = Instant::now();
        let mut tracker = CallTracker::new(CALL_GRACE);
        tracker.update(t0, true);
        tracker.update(t0 + secs(20), false);
        let deadline = tracker.deadline().expect("grace timer armed");
        assert!(deadline > t0 + secs(23));
        assert!(tracker.update(deadline, false));
    }

    #[test]
    fn gap_inside_grace_keeps_the_same_call() {
        let t0 = Instant::now();
        let mut tracker = CallTracker::new(CALL_GRACE);
        tracker.update(t0, true);
        tracker.update(t0 + secs(30), false);
        assert!(!tracker.update(t0 + secs(32), true), "resuming is not a new call");
        assert_eq!(tracker.deadline(), None, "grace timer disarmed");
        assert_eq!(tracker.seconds(t0 + secs(40)), Some(40));
        // a later gap measures from its own start, not from the earlier one
        tracker.update(t0 + secs(50), false);
        assert!(!tracker.update(t0 + secs(52), false));
        assert!(tracker.in_call());
    }

    #[test]
    fn new_call_after_end_restarts_timer() {
        let t0 = Instant::now();
        let mut tracker = CallTracker::new(CALL_GRACE);
        tracker.update(t0, true);
        tracker.update(t0 + secs(5), false);
        assert!(tracker.update(t0 + secs(9), false));
        assert!(tracker.update(t0 + secs(20), true));
        assert_eq!(tracker.seconds(t0 + secs(25)), Some(5));
    }
}
