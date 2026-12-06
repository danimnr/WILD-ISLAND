//! Controles rápidos: volumen (Core Audio), brillo (WMI o DDC/CI), Wi-Fi/Bluetooth
//! (Windows.Devices.Radios) y modo de energía (overlay schemes de powrprof).
//!
//! Cada API de Windows vive en su propio hilo de trabajo con COM/WinRT inicializado en MTA y se
//! crea de forma perezosa la primera vez que se usa: si la pestaña nunca se abre no hay hilos.
//! Los hilos duermen en `recv()`; las suscripciones por eventos solo existen mientras la pestaña
//! está visible (`controls_watch`). No hay sondeo.
//!
//! No implementado a propósito: Luz nocturna y Asistente de concentración (Windows no ofrece API
//! pública) y selección de dispositivo de salida (requeriría la interfaz COM no documentada
//! `IPolicyConfig`).

use std::collections::{HashMap, HashSet};
use std::sync::{
    mpsc::{self, Receiver, Sender},
    Arc, Mutex, OnceLock,
};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use tokio::sync::oneshot;
use windows::{
    core::{implement, s, w, Error as WinError, IInspectable, Result as WinResult, BSTR, GUID, HRESULT, PCWSTR, VARIANT},
    Devices::Radios::{Radio, RadioAccessStatus, RadioKind, RadioState},
    Foundation::{EventRegistrationToken, TypedEventHandler},
    Win32::{
        Devices::{
            Display::{
                DestroyPhysicalMonitor, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR,
                GetPhysicalMonitorsFromHMONITOR, SetMonitorBrightness, PHYSICAL_MONITOR,
            },
            FunctionDiscovery::PKEY_Device_FriendlyName,
        },
        Foundation::{BOOL, HANDLE},
        Graphics::Gdi::{EnumDisplayDevicesW, DISPLAY_DEVICEW, DISPLAY_DEVICE_ACTIVE},
        Media::Audio::{
            eConsole, eRender,
            Endpoints::{IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl},
            EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl,
            MMDeviceEnumerator, AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE,
        },
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CoUninitialize, CLSCTX_ALL,
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE, STGM_READ,
            },
            LibraryLoader::{GetProcAddress, LoadLibraryW},
            WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
            Wmi::{
                IWbemClassObject, IWbemLocator, IWbemServices, WbemLocator, WBEM_FLAG_FORWARD_ONLY,
                WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_GENERIC_FLAG_TYPE, WBEM_INFINITE,
            },
        },
        UI::{Shell::PropertiesSystem::PROPERTYKEY, WindowsAndMessaging::EDD_GET_DEVICE_INTERFACE_NAME},
    },
};

use crate::{monitors, state::SharedState};

const E_NOTFOUND: i32 = 0x8007_0490_u32 as i32;
const WBEM_E_NOT_FOUND: i32 = 0x8004_1002_u32 as i32;
const UNSUPPORTED_BRIGHTNESS: &str = "No compatible con este monitor";
const SERVICE_DOWN: &str = "El servicio de Windows no está disponible.";
const NO_ANSWER: &str = "El servicio de Windows no respondió.";
/// Tras comprobar que el monitor no admite brillo no se vuelve a sondear (DDC/CI es lento) durante este tiempo.
const UNSUPPORTED_RETRY: Duration = Duration::from_secs(30);

type Reply<T> = oneshot::Sender<T>;

// ---------------------------------------------------------------------------------------------
// Estados serializados hacia la interfaz
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct VolumeState {
    pub available: bool,
    /// 0-100.
    pub level: u8,
    pub muted: bool,
    /// Nombre del dispositivo de salida predeterminado.
    pub device: Option<String>,
    pub reason: Option<String>,
}

impl VolumeState {
    fn new(scalar: f32, muted: bool, device: Option<String>) -> Self {
        Self { available: true, level: percent(scalar), muted, device, reason: None }
    }
    fn unavailable(reason: String) -> Self {
        Self { available: false, level: 0, muted: false, device: None, reason: Some(reason) }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BrightnessState {
    pub monitor_id: String,
    pub name: String,
    pub primary: bool,
    pub available: bool,
    /// 1-100 para cambios; Windows puede informar 0 al leer.
    pub level: u8,
    pub reason: Option<String>,
    /// "wmi" (panel interno) o "ddc" (monitor externo).
    pub source: Option<&'static str>,
}

impl BrightnessState {
    fn unavailable(monitor: &monitors::Monitor, reason: impl Into<String>) -> Self {
        Self {
            monitor_id: monitor.id.clone(), name: monitor.name.clone(), primary: monitor.primary,
            available: false, level: 0, reason: Some(reason.into()), source: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RadioInfo {
    /// "on" | "off" | "unavailable".
    pub state: &'static str,
    pub reason: Option<String>,
}

impl RadioInfo {
    fn unavailable(reason: impl Into<String>) -> Self {
        Self { state: "unavailable", reason: Some(reason.into()) }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RadiosState {
    pub wifi: RadioInfo,
    pub bluetooth: RadioInfo,
}

impl RadiosState {
    fn unavailable(reason: &str) -> Self {
        Self { wifi: RadioInfo::unavailable(reason), bluetooth: RadioInfo::unavailable(reason) }
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RadioTarget {
    Wifi,
    Bluetooth,
}

impl RadioTarget {
    fn kind(self) -> RadioKind {
        match self {
            RadioTarget::Wifi => RadioKind::WiFi,
            RadioTarget::Bluetooth => RadioKind::Bluetooth,
        }
    }
    fn label(self) -> &'static str {
        match self {
            RadioTarget::Wifi => "Wi-Fi",
            RadioTarget::Bluetooth => "Bluetooth",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PowerMode {
    Efficiency,
    Balanced,
    Performance,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PowerState {
    pub available: bool,
    /// "efficiency" | "balanced" | "performance" | "other" (modo del fabricante, no seleccionable aquí).
    pub mode: Option<&'static str>,
    pub reason: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Hilos de trabajo perezosos
// ---------------------------------------------------------------------------------------------

struct Worker<M> {
    sender: Mutex<Option<Sender<M>>>,
}

impl<M: Send + 'static> Worker<M> {
    fn new() -> Self {
        Self { sender: Mutex::new(None) }
    }

    /// Devuelve el canal del hilo, creándolo si aún no existe.
    fn get(&self, name: &str, run: impl FnOnce(Receiver<M>, Sender<M>) + Send + 'static) -> Result<Sender<M>, String> {
        let mut slot = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sender) = slot.as_ref() {
            return Ok(sender.clone());
        }
        let (tx, rx) = mpsc::channel();
        let own = tx.clone();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || run(rx, own))
            .map_err(|e| format!("No se pudo iniciar el servicio de controles: {e}"))?;
        *slot = Some(tx.clone());
        Ok(tx)
    }

    /// Canal del hilo solo si ya está en marcha (no lo crea).
    fn running(&self) -> Option<Sender<M>> {
        self.sender.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// El hilo murió (p. ej. COM no se pudo iniciar): el siguiente uso lo recrea.
    fn reset(&self) {
        *self.sender.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

async fn request<M: Send + 'static, R>(
    worker: &Worker<M>,
    sender: Sender<M>,
    make: impl FnOnce(Reply<R>) -> M,
) -> Result<R, String> {
    let (reply, answer) = oneshot::channel();
    if sender.send(make(reply)).is_err() {
        worker.reset();
        return Err(SERVICE_DOWN.into());
    }
    answer.await.map_err(|_| {
        worker.reset();
        NO_ANSWER.to_string()
    })
}

pub struct Controls {
    audio: Worker<AudioMsg>,
    brightness: Worker<BrightnessMsg>,
    radios: Worker<RadioMsg>,
    watching: Mutex<HashSet<String>>,
}

impl Controls {
    fn audio_sender(&self, app: &AppHandle) -> Result<Sender<AudioMsg>, String> {
        let app = app.clone();
        self.audio.get("wild-island-audio", move |rx, tx| audio_thread(app, rx, tx))
    }
    fn brightness_sender(&self) -> Result<Sender<BrightnessMsg>, String> {
        self.brightness.get("wild-island-brightness", brightness_thread)
    }
    fn radios_sender(&self, app: &AppHandle) -> Result<Sender<RadioMsg>, String> {
        let app = app.clone();
        self.radios.get("wild-island-radios", move |rx, tx| radio_thread(app, rx, tx))
    }

    fn watch(&self, label: &str, on: bool, app: &AppHandle) -> Result<(), String> {
        let audio = if on { Some(self.audio_sender(app)?) } else { self.audio.running() };
        let radios = if on { Some(self.radios_sender(app)?) } else { self.radios.running() };
        // Actualizar y enviar bajo el mismo cerrojo conserva el orden entre ventanas concurrentes.
        let mut watching = self.watching.lock().unwrap_or_else(|e| e.into_inner());
        if on {
            if !watching.contains(label) { watching.insert(label.to_owned()); }
        } else {
            watching.remove(label);
        }
        let active = !watching.is_empty();
        if let Some(sender) = audio { let _ = sender.send(AudioMsg::Watch(active)); }
        if let Some(sender) = radios { let _ = sender.send(RadioMsg::Watch(active)); }
        Ok(())
    }
}

pub fn init(app: &AppHandle, _shared: &Arc<SharedState>) -> Result<(), Box<dyn std::error::Error>> {
    app.manage(Controls {
        audio: Worker::new(), brightness: Worker::new(), radios: Worker::new(),
        watching: Mutex::new(HashSet::new()),
    });
    Ok(())
}

/// El coordinador llama también al destruir una isla sin desmontaje del frontend.
pub fn release_window(app: &AppHandle, label: &str) {
    if let Some(controls) = app.try_state::<Controls>() {
        let _ = controls.watch(label, false, app);
    }
}

// ---------------------------------------------------------------------------------------------
// Comandos
// ---------------------------------------------------------------------------------------------

/// Activa/desactiva las suscripciones por eventos (volumen y radios). Solo con la pestaña visible.
#[tauri::command]
pub async fn controls_watch(on: bool, window: WebviewWindow, app: AppHandle, controls: State<'_, Controls>) -> Result<(), String> {
    controls.watch(window.label(), on, &app)
}

#[tauri::command]
pub async fn controls_volume(app: AppHandle, controls: State<'_, Controls>) -> Result<VolumeState, String> {
    let sender = controls.audio_sender(&app)?;
    request(&controls.audio, sender, AudioMsg::Get).await
}

#[tauri::command]
pub async fn controls_volume_set(level: u8, app: AppHandle, controls: State<'_, Controls>) -> Result<VolumeState, String> {
    let sender = controls.audio_sender(&app)?;
    request(&controls.audio, sender, |reply| AudioMsg::Level(level, reply)).await?
}

#[tauri::command]
pub async fn controls_mute_set(muted: bool, app: AppHandle, controls: State<'_, Controls>) -> Result<VolumeState, String> {
    let sender = controls.audio_sender(&app)?;
    request(&controls.audio, sender, |reply| AudioMsg::Mute(muted, reply)).await?
}

#[tauri::command]
pub async fn controls_brightness(controls: State<'_, Controls>) -> Result<Vec<BrightnessState>, String> {
    let sender = controls.brightness_sender()?;
    request(&controls.brightness, sender, BrightnessMsg::Get).await?
}

#[tauri::command]
pub async fn controls_brightness_set(monitor_id: String, level: u8, controls: State<'_, Controls>) -> Result<BrightnessState, String> {
    let sender = controls.brightness_sender()?;
    request(&controls.brightness, sender, |reply| BrightnessMsg::Set(monitor_id, level, reply)).await?
}

#[tauri::command]
pub async fn controls_radios(app: AppHandle, controls: State<'_, Controls>) -> Result<RadiosState, String> {
    let sender = controls.radios_sender(&app)?;
    request(&controls.radios, sender, RadioMsg::Get).await
}

#[tauri::command]
pub async fn controls_radio_set(target: RadioTarget, on: bool, app: AppHandle, controls: State<'_, Controls>) -> Result<RadiosState, String> {
    let sender = controls.radios_sender(&app)?;
    request(&controls.radios, sender, |reply| RadioMsg::Set(target, on, reply)).await?
}

#[tauri::command]
pub async fn controls_power() -> Result<PowerState, String> {
    tauri::async_runtime::spawn_blocking(power_state).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn controls_power_set(mode: PowerMode) -> Result<PowerState, String> {
    tauri::async_runtime::spawn_blocking(move || power_set(mode)).await.map_err(|e| e.to_string())?
}

// ---------------------------------------------------------------------------------------------
// Volumen: Core Audio (IAudioEndpointVolume + notificaciones)
// ---------------------------------------------------------------------------------------------

enum AudioMsg {
    Get(Reply<VolumeState>),
    Level(u8, Reply<Result<VolumeState, String>>),
    Mute(bool, Reply<Result<VolumeState, String>>),
    Watch(bool),
    DefaultChanged,
}

fn percent(scalar: f32) -> u8 {
    (scalar.clamp(0.0, 1.0) * 100.0).round() as u8
}

struct Bound {
    endpoint: IAudioEndpointVolume,
    device: Option<String>,
    callback: Option<IAudioEndpointVolumeCallback>,
}

impl Drop for Bound {
    fn drop(&mut self) {
        if let Some(callback) = &self.callback {
            let _ = unsafe { self.endpoint.UnregisterControlChangeNotify(callback) };
        }
    }
}

struct Watching {
    client: IMMNotificationClient,
    bound: Option<Bound>,
}

struct Audio {
    app: AppHandle,
    tx: Sender<AudioMsg>,
    enumerator: Option<IMMDeviceEnumerator>,
    watching: Option<Watching>,
}

/// Se emite a cada cambio de volumen/silencio mientras la pestaña está visible.
#[implement(IAudioEndpointVolumeCallback)]
struct VolumeCallback {
    app: AppHandle,
    device: Option<String>,
}

impl IAudioEndpointVolumeCallback_Impl for VolumeCallback_Impl {
    fn OnNotify(&self, notify: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> WinResult<()> {
        // Llega desde un hilo RPC de Windows: solo copiar y emitir.
        if notify.is_null() {
            return Ok(());
        }
        let data = unsafe { &*notify };
        let state = VolumeState::new(data.fMasterVolume, data.bMuted.as_bool(), self.device.clone());
        let _ = self.app.emit("controls-volume", state);
        Ok(())
    }
}

/// Avisa al hilo de audio cuando cambia el dispositivo de salida predeterminado.
#[implement(IMMNotificationClient)]
struct DeviceWatcher {
    tx: Sender<AudioMsg>,
}

impl IMMNotificationClient_Impl for DeviceWatcher_Impl {
    fn OnDeviceStateChanged(&self, _device: &PCWSTR, _state: DEVICE_STATE) -> WinResult<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _device: &PCWSTR) -> WinResult<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _device: &PCWSTR) -> WinResult<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _device: &PCWSTR) -> WinResult<()> {
        if flow == eRender && role == eConsole {
            // Sin llamadas COM aquí (riesgo de interbloqueo): el hilo de audio hace el trabajo.
            let _ = self.tx.send(AudioMsg::DefaultChanged);
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _device: &PCWSTR, _key: &PROPERTYKEY) -> WinResult<()> {
        Ok(())
    }
}

fn friendly_name(device: &IMMDevice) -> Option<String> {
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        let value = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        let name = value.to_string();
        (!name.trim().is_empty()).then_some(name)
    }
}

fn describe_audio_error(error: &WinError) -> String {
    if error.code().0 == E_NOTFOUND {
        "No hay ningún dispositivo de salida de audio activo.".into()
    } else {
        format!("Windows no permite acceder al volumen ({error})")
    }
}

impl Audio {
    fn enumerator(&mut self) -> WinResult<IMMDeviceEnumerator> {
        if let Some(enumerator) = &self.enumerator {
            return Ok(enumerator.clone());
        }
        let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        self.enumerator = Some(enumerator.clone());
        Ok(enumerator)
    }

    /// Abre el dispositivo de salida predeterminado; con `subscribe` registra el aviso de cambios.
    fn bind(&mut self, subscribe: bool) -> WinResult<Bound> {
        let enumerator = self.enumerator()?;
        unsafe {
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let endpoint: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
            let name = friendly_name(&device);
            let callback = if subscribe {
                let callback: IAudioEndpointVolumeCallback =
                    VolumeCallback { app: self.app.clone(), device: name.clone() }.into();
                endpoint.RegisterControlChangeNotify(&callback)?;
                Some(callback)
            } else {
                None
            };
            Ok(Bound { endpoint, device: name, callback })
        }
    }

    fn endpoint(&mut self) -> WinResult<(IAudioEndpointVolume, Option<String>)> {
        if let Some(Watching { bound: Some(bound), .. }) = &self.watching {
            return Ok((bound.endpoint.clone(), bound.device.clone()));
        }
        let bound = self.bind(false)?;
        Ok((bound.endpoint.clone(), bound.device.clone()))
    }

    fn run<R>(&mut self, op: impl Fn(&IAudioEndpointVolume) -> WinResult<R>) -> WinResult<(R, Option<String>)> {
        let (endpoint, device) = self.endpoint()?;
        match op(&endpoint) {
            Ok(value) => Ok((value, device)),
            Err(_) if self.watching.is_some() => {
                // El dispositivo pudo cambiar antes de llegar el aviso: reenganchar una vez.
                self.rebind();
                let (endpoint, device) = self.endpoint()?;
                op(&endpoint).map(|value| (value, device))
            }
            Err(error) => Err(error),
        }
    }

    fn read(&mut self) -> WinResult<VolumeState> {
        let ((scalar, muted), device) = self.run(|endpoint| unsafe {
            Ok((endpoint.GetMasterVolumeLevelScalar()?, endpoint.GetMute()?.as_bool()))
        })?;
        Ok(VolumeState::new(scalar, muted, device))
    }

    fn state(&mut self) -> VolumeState {
        self.read().unwrap_or_else(|error| VolumeState::unavailable(describe_audio_error(&error)))
    }

    fn set_level(&mut self, level: u8) -> Result<VolumeState, String> {
        let scalar = f32::from(level.min(100)) / 100.0;
        self.run(|endpoint| unsafe {
            endpoint.SetMasterVolumeLevelScalar(scalar, std::ptr::null())?;
            // Como el control de Windows: subir el volumen desde silencio lo desactiva.
            if level > 0 && endpoint.GetMute()?.as_bool() {
                endpoint.SetMute(BOOL(0), std::ptr::null())?;
            }
            Ok(())
        })
        .map_err(|error| format!("No se pudo cambiar el volumen: {}", describe_audio_error(&error)))?;
        self.read().map_err(|error| describe_audio_error(&error))
    }

    fn set_muted(&mut self, muted: bool) -> Result<VolumeState, String> {
        self.run(|endpoint| unsafe { endpoint.SetMute(BOOL::from(muted), std::ptr::null()) })
            .map_err(|error| format!("No se pudo cambiar el silencio: {}", describe_audio_error(&error)))?;
        self.read().map_err(|error| describe_audio_error(&error))
    }

    fn start_watch(&mut self) {
        if self.watching.is_some() {
            return;
        }
        let Ok(enumerator) = self.enumerator() else { return };
        let client: IMMNotificationClient = DeviceWatcher { tx: self.tx.clone() }.into();
        if unsafe { enumerator.RegisterEndpointNotificationCallback(&client) }.is_err() {
            return;
        }
        // Sin dispositivo activo `bound` queda vacío; DefaultChanged lo enganchará cuando aparezca uno.
        let bound = self.bind(true).ok();
        self.watching = Some(Watching { client, bound });
    }

    fn stop_watch(&mut self) {
        let Some(watching) = self.watching.take() else { return };
        drop(watching.bound);
        if let Some(enumerator) = &self.enumerator {
            let _ = unsafe { enumerator.UnregisterEndpointNotificationCallback(&watching.client) };
        }
    }

    fn rebind(&mut self) {
        if let Some(watching) = self.watching.as_mut() {
            watching.bound = None; // da de baja el aviso del dispositivo anterior
        } else {
            return;
        }
        let bound = self.bind(true).ok();
        if let Some(watching) = self.watching.as_mut() {
            watching.bound = bound;
        }
    }

    fn default_changed(&mut self) {
        if self.watching.is_none() {
            return;
        }
        self.rebind();
        let state = self.state();
        let _ = self.app.emit("controls-volume", state);
    }
}

fn audio_thread(app: AppHandle, rx: Receiver<AudioMsg>, tx: Sender<AudioMsg>) {
    // MTA: Core Audio entrega las notificaciones desde hilos RPC propios.
    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
        return;
    }
    {
        let mut audio = Audio { app, tx, enumerator: None, watching: None };
        while let Ok(message) = rx.recv() {
            match message {
                AudioMsg::Get(reply) => {
                    let _ = reply.send(audio.state());
                }
                AudioMsg::Level(level, reply) => {
                    let _ = reply.send(audio.set_level(level));
                }
                AudioMsg::Mute(muted, reply) => {
                    let _ = reply.send(audio.set_muted(muted));
                }
                AudioMsg::Watch(true) => audio.start_watch(),
                AudioMsg::Watch(false) => audio.stop_watch(),
                AudioMsg::DefaultChanged => audio.default_changed(),
            }
        }
        audio.stop_watch();
    }
    unsafe { CoUninitialize() };
}

// ---------------------------------------------------------------------------------------------
// Brillo: WMI (panel interno de portátil) o DDC/CI (monitor externo, dxva2)
// ---------------------------------------------------------------------------------------------

enum BrightnessMsg {
    Get(Reply<Result<Vec<BrightnessState>, String>>),
    Set(String, u8, Reply<Result<BrightnessState, String>>),
}

#[derive(Clone, Copy)]
enum Backend {
    Wmi,
    Ddc { min: u32, max: u32 },
}

struct Brightness {
    backend: Option<Backend>,
    services: Option<IWbemServices>,
    retry_after: Option<Instant>,
    unsupported_reason: Option<String>,
    wmi_id: Option<String>,
    physical: Vec<PHYSICAL_MONITOR>,
}

fn brightness_ok(monitor: &monitors::Monitor, backend: Backend, level: u8) -> BrightnessState {
    BrightnessState {
        monitor_id: monitor.id.clone(), name: monitor.name.clone(), primary: monitor.primary,
        available: true, level, reason: None,
        source: Some(match backend { Backend::Wmi => "wmi", Backend::Ddc { .. } => "ddc" }),
    }
}

fn ddc_percent(min: u32, current: u32, max: u32) -> u8 {
    if max <= min {
        return 0;
    }
    let value = current.clamp(min, max) - min;
    (value as f32 * 100.0 / (max - min) as f32).round() as u8
}

fn ddc_target(min: u32, max: u32, level: u8) -> u32 {
    if max <= min {
        return min;
    }
    min + ((max - min) as f32 * f32::from(level.min(100)) / 100.0).round() as u32
}

fn wide_text(value: &[u16]) -> &[u16] {
    &value[..value.iter().position(|&c| c == 0).unwrap_or(value.len())]
}

fn wide_eq_id(wide: &[u16], text: &str) -> bool {
    wide_text(wide).iter().copied().map(|c| if (65..=90).contains(&c) { c + 32 } else { c })
        .eq(text.encode_utf16().map(|c| if (65..=90).contains(&c) { c + 32 } else { c }))
}

/// Los handles DXVA2 nunca sobreviven a una operación, tampoco al retornar un error.
/// El búfer pertenece al destino y conserva su capacidad entre movimientos del deslizador.
struct PhysicalMonitors<'a>(&'a mut Vec<PHYSICAL_MONITOR>);

impl Drop for PhysicalMonitors<'_> {
    fn drop(&mut self) {
        for physical in self.0.iter() {
            let handle = physical.hPhysicalMonitor;
            if !handle.is_invalid() {
                let _ = unsafe { DestroyPhysicalMonitor(handle) };
            }
        }
        self.0.clear();
    }
}

fn with_monitor<R>(
    monitor: &monitors::Monitor,
    scratch: &mut Vec<PHYSICAL_MONITOR>,
    op: impl FnOnce(HANDLE) -> Result<R, String>,
) -> Result<R, String> {
    // Resolver cada vez: un HMONITOR guardado puede acabar perteneciendo a otra pantalla tras hotplug.
    let handle = monitors::handle(&monitor.id)?;
    let mut device = [0u16; 128];
    if monitor.device_name.encode_utf16().count() >= device.len() {
        return Err("La ruta del monitor no es válida.".into());
    }
    for (out, c) in device.iter_mut().zip(monitor.device_name.encode_utf16()) { *out = c; }
    let mut description = None;
    let mut children = 0;
    let mut index = 0;
    loop {
        let mut child = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        if !unsafe { EnumDisplayDevicesW(PCWSTR(device.as_ptr()), index, &mut child, EDD_GET_DEVICE_INTERFACE_NAME) }.as_bool() { break; }
        index += 1;
        if child.StateFlags & DISPLAY_DEVICE_ACTIVE == 0 { continue; }
        children += 1;
        if wide_eq_id(&child.DeviceID, &monitor.id) { description = Some(child.DeviceString); }
    }
    let description = description.ok_or_else(|| "La pantalla ya no está conectada.".to_string())?;
    let mut count = 0;
    unsafe { GetNumberOfPhysicalMonitorsFromHMONITOR(handle, &mut count) }
        .map_err(|_| UNSUPPORTED_BRIGHTNESS.to_string())?;
    if count == 0 { return Err(UNSUPPORTED_BRIGHTNESS.into()); }
    scratch.resize(count as usize, PHYSICAL_MONITOR::default());
    let physical = PhysicalMonitors(scratch);
    unsafe { GetPhysicalMonitorsFromHMONITOR(handle, physical.0) }
        .map_err(|_| "El monitor no responde a DDC/CI.".to_string())?;
    let selected = if count == 1 && children == 1 {
        0
    } else {
        // DXVA2 no ofrece ID de interfaz: solo aceptar una descripción biunívoca con
        // EnumDisplayDevices. Nunca usar el primer handle ni aplicar a todos los clones.
        let wanted = wide_text(&description);
        let mut child_matches = 0;
        let mut index = 0;
        loop {
            let mut child = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
            if !unsafe { EnumDisplayDevicesW(PCWSTR(device.as_ptr()), index, &mut child, EDD_GET_DEVICE_INTERFACE_NAME) }.as_bool() { break; }
            index += 1;
            if child.StateFlags & DISPLAY_DEVICE_ACTIVE != 0 && wide_text(&child.DeviceString) == wanted { child_matches += 1; }
        }
        let mut matches = physical.0.iter().enumerate()
            .filter(|(_, p)| {
                let description = p.szPhysicalMonitorDescription;
                wide_text(&description) == wanted
            });
        let selected = matches.next().map(|(index, _)| index);
        if child_matches != 1 || selected.is_none() || matches.next().is_some() {
            return Err("DDC/CI no permite identificar de forma inequívoca esta pantalla duplicada.".into());
        }
        selected.unwrap()
    };
    op(physical.0[selected].hPhysicalMonitor)
}

fn ddc_read(monitor: &monitors::Monitor, scratch: &mut Vec<PHYSICAL_MONITOR>) -> Result<(u32, u32, u32), String> {
    with_monitor(monitor, scratch, |handle| unsafe {
        let (mut min, mut current, mut max) = (0, 0, 0);
        if GetMonitorBrightness(handle, &mut min, &mut current, &mut max) != 0 && max > min {
            Ok((min, current, max))
        } else {
            Err("El monitor no admite brillo DDC/CI o tiene DDC/CI desactivado.".into())
        }
    })
}

fn ddc_set(monitor: &monitors::Monitor, scratch: &mut Vec<PHYSICAL_MONITOR>, min: u32, max: u32, level: u8) -> Result<(), String> {
    with_monitor(monitor, scratch, |handle| unsafe {
        if SetMonitorBrightness(handle, ddc_target(min, max, level)) != 0 { Ok(()) }
        else { Err("El monitor rechazó el cambio (DDC/CI).".into()) }
    })
}

fn wmi_connect() -> WinResult<IWbemServices> {
    unsafe {
        let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
        let services = locator.ConnectServer(
            &BSTR::from("ROOT\\WMI"),
            &BSTR::new(),
            &BSTR::new(),
            &BSTR::new(),
            0,
            &BSTR::new(),
            None,
        )?;
        // RPC_C_AUTHN_WINNT = 10, RPC_C_AUTHZ_NONE = 0.
        CoSetProxyBlanket(
            &services,
            10,
            0,
            PCWSTR::null(),
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )?;
        Ok(services)
    }
}

/// La identidad PnP de la interfaz corresponde a InstanceName sin el sufijo de WMI.
fn wmi_device_id(interface: &str) -> Option<String> {
    let mut parts = interface.strip_prefix("\\\\?\\")?.split('#');
    let (kind, model, instance) = (parts.next()?, parts.next()?, parts.next()?);
    if !kind.eq_ignore_ascii_case("DISPLAY") || model.is_empty() || instance.is_empty() || !parts.next()?.starts_with('{') {
        return None;
    }
    Some(format!("{kind}\\{model}\\{instance}"))
}

fn wmi_instance_matches(device: &str, mut instance: impl Iterator<Item = u16>) -> bool {
    for expected in device.encode_utf16() {
        let Some(actual) = instance.next() else { return false };
        if expected != actual && !(expected <= 127 && actual <= 127 && (expected as u8).eq_ignore_ascii_case(&(actual as u8))) {
            return false;
        }
    }
    match instance.next() {
        None => true,
        Some(95) => {
            let mut digits = false;
            for c in instance {
                if !(48..=57).contains(&c) { return false; }
                digits = true;
            }
            digits
        }
        _ => false,
    }
}

/// Examinar todas las filas; nunca usar la primera pantalla integrada como sustituto.
fn wmi_matching(services: &IWbemServices, query: &str, device: &str) -> WinResult<Option<IWbemClassObject>> {
    unsafe {
        let rows = services.ExecQuery(
            &BSTR::from("WQL"), &BSTR::from(query),
            WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0), None,
        )?;
        let mut matched = None;
        loop {
            let mut objects: [Option<IWbemClassObject>; 1] = [None];
            let mut returned = 0;
            rows.Next(WBEM_INFINITE, &mut objects, &mut returned).ok()?;
            if returned == 0 { break; }
            let Some(object) = objects[0].take() else { break };
            let mut value = VARIANT::default();
            object.Get(w!("InstanceName"), 0, &mut value, None, None)?;
            let name = BSTR::try_from(&value)?;
            if wmi_instance_matches(device, name.as_wide().iter().copied()) {
                if matched.is_some() { return Err(WinError::from(HRESULT(WBEM_E_NOT_FOUND))); }
                matched = Some(object);
            }
        }
        Ok(matched)
    }
}

fn wmi_current_brightness(services: &IWbemServices, device: &str) -> WinResult<Option<u8>> {
    let Some(object) = wmi_matching(services, "SELECT InstanceName, CurrentBrightness FROM WmiMonitorBrightness WHERE Active = TRUE", device)? else {
        return Ok(None);
    };
    let mut value = VARIANT::default();
    unsafe { object.Get(w!("CurrentBrightness"), 0, &mut value, None, None)? };
    Ok(Some(u32::try_from(&value)?.min(100) as u8))
}

fn wmi_set_brightness(services: &IWbemServices, device: &str, level: u8) -> WinResult<()> {
    unsafe {
        let Some(instance) = wmi_matching(services, "SELECT * FROM WmiMonitorBrightnessMethods WHERE Active = TRUE", device)? else {
            return Err(WinError::from(HRESULT(WBEM_E_NOT_FOUND)));
        };
        let mut path = VARIANT::default();
        instance.Get(w!("__PATH"), 0, &mut path, None, None)?;
        let path = BSTR::try_from(&path)?;

        let mut class: Option<IWbemClassObject> = None;
        services.GetObject(&BSTR::from("WmiMonitorBrightnessMethods"), WBEM_GENERIC_FLAG_TYPE(0), None, Some(&mut class), None)?;
        let class = class.ok_or_else(|| WinError::from(HRESULT(WBEM_E_NOT_FOUND)))?;
        let mut signature: Option<IWbemClassObject> = None;
        class.GetMethod(w!("WmiSetBrightness"), 0, &mut signature, std::ptr::null_mut())?;
        let input = signature.ok_or_else(|| WinError::from(HRESULT(WBEM_E_NOT_FOUND)))?.SpawnInstance(0)?;
        input.Put(w!("Timeout"), 0, &VARIANT::from(0i32), 0)?;
        input.Put(w!("Brightness"), 0, &VARIANT::from(level), 0)?;
        services.ExecMethod(&path, &BSTR::from("WmiSetBrightness"), WBEM_GENERIC_FLAG_TYPE(0), None, &input, None, None)
    }
}

impl Brightness {
    fn new(monitor: &monitors::Monitor) -> Self {
        Self {
            backend: None, services: None, retry_after: None, unsupported_reason: None,
            wmi_id: wmi_device_id(&monitor.id), physical: Vec::new(),
        }
    }

    fn services(&mut self) -> WinResult<IWbemServices> {
        if let Some(services) = &self.services {
            return Ok(services.clone());
        }
        let services = wmi_connect()?;
        self.services = Some(services.clone());
        Ok(services)
    }

    fn wmi_level(&mut self) -> WinResult<Option<u8>> {
        if self.wmi_id.is_none() { return Ok(None); }
        let services = self.services()?;
        let result = wmi_current_brightness(&services, self.wmi_id.as_deref().unwrap());
        if result.is_err() {
            self.services = None; // conexión obsoleta (servicio WMI reiniciado): reconectar la próxima vez
        }
        result
    }

    fn probe(&mut self, monitor: &monitors::Monitor) -> Result<(Backend, u8), String> {
        if let Ok(Some(level)) = self.wmi_level() {
            return Ok((Backend::Wmi, level));
        }
        let (min, current, max) = ddc_read(monitor, &mut self.physical)?;
        Ok((Backend::Ddc { min, max }, ddc_percent(min, current, max)))
    }

    fn read(&mut self, monitor: &monitors::Monitor, backend: Backend) -> Result<u8, String> {
        match backend {
            Backend::Wmi => self
                .wmi_level()
                .map_err(|error| format!("No se pudo leer el brillo ({error})"))?
                .ok_or_else(|| UNSUPPORTED_BRIGHTNESS.to_string()),
            Backend::Ddc { .. } => ddc_read(monitor, &mut self.physical)
                .map(|(min, current, max)| ddc_percent(min, current, max)),
        }
    }

    fn state(&mut self, monitor: &monitors::Monitor) -> BrightnessState {
        let Some(backend) = self.backend else {
            if self.retry_after.is_some_and(|until| Instant::now() < until) {
                return BrightnessState::unavailable(monitor, self.unsupported_reason.as_deref().unwrap_or(UNSUPPORTED_BRIGHTNESS));
            }
            return match self.probe(monitor) {
                Ok((backend, level)) => {
                    self.backend = Some(backend);
                    self.retry_after = None;
                    self.unsupported_reason = None;
                    brightness_ok(monitor, backend, level)
                }
                Err(reason) => {
                    self.retry_after = Some(Instant::now() + UNSUPPORTED_RETRY);
                    self.unsupported_reason = Some(reason.clone());
                    BrightnessState::unavailable(monitor, reason)
                }
            };
        };
        match self.read(monitor, backend) {
            Ok(level) => brightness_ok(monitor, backend, level),
            Err(reason) => {
                self.backend = None;
                BrightnessState::unavailable(monitor, reason)
            }
        }
    }

    fn apply(&mut self, monitor: &monitors::Monitor, level: u8) -> Result<BrightnessState, String> {
        let level = level.clamp(1, 100);
        if self.backend.is_none() {
            let state = self.state(monitor);
            if !state.available {
                return Err(state.reason.unwrap_or_else(|| UNSUPPORTED_BRIGHTNESS.into()));
            }
        }
        let Some(backend) = self.backend else {
            return Err(UNSUPPORTED_BRIGHTNESS.into());
        };
        let done = match backend {
            Backend::Wmi => {
                // Comprobar conexión por ID antes de invocar el método de esa misma instancia.
                monitors::handle(&monitor.id)?;
                self.services().and_then(|services| {
                    let device = self.wmi_id.as_deref().ok_or_else(|| WinError::from(HRESULT(WBEM_E_NOT_FOUND)))?;
                    wmi_set_brightness(&services, device, level)
                }).map_err(|error| error.to_string())
            }
            Backend::Ddc { min, max } => ddc_set(monitor, &mut self.physical, min, max, level),
        };
        match done {
            Ok(()) => Ok(brightness_ok(monitor, backend, level)),
            Err(error) => {
                self.backend = None;
                self.services = None;
                Err(format!("No se pudo cambiar el brillo: {error}"))
            }
        }
    }
}

#[derive(Default)]
struct PendingBrightness {
    level: u8,
    replies: Vec<Reply<Result<BrightnessState, String>>>,
    outcome: Option<Result<BrightnessState, String>>,
}

fn queue_brightness(
    pending: &mut HashMap<String, PendingBrightness>, id: String, level: u8,
    reply: Reply<Result<BrightnessState, String>>,
) {
    let target = pending.entry(id).or_default();
    target.level = level.clamp(1, 100);
    target.replies.push(reply);
}

fn finish_brightness(job: &mut PendingBrightness, outcome: Result<BrightnessState, String>) {
    for reply in job.replies.drain(..) { let _ = reply.send(outcome.clone()); }
    job.outcome = Some(outcome);
}

fn brightness_thread(rx: Receiver<BrightnessMsg>, _own: Sender<BrightnessMsg>) {
    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() { return; }
    {
        let mut targets: HashMap<String, Brightness> = HashMap::new();
        let mut pending: HashMap<String, PendingBrightness> = HashMap::new();
        let mut reads = Vec::new();
        while let Ok(first) = rx.recv() {
            for target in pending.values_mut() { target.outcome = None; }
            // Una cola por ID: el último movimiento de B jamás sustituye el de A.
            for message in std::iter::once(first).chain(rx.try_iter()) {
                match message {
                    BrightnessMsg::Get(reply) => reads.push(reply),
                    BrightnessMsg::Set(id, level, reply) => queue_brightness(&mut pending, id, level, reply),
                }
            }
            let inventory = monitors::enumerate();
            for (id, job) in pending.iter_mut().filter(|(_, job)| !job.replies.is_empty()) {
                let outcome = match &inventory {
                    Ok(inventory) => inventory.iter().find(|monitor| monitor.id == *id)
                        .ok_or_else(|| "La pantalla ya no está conectada.".to_string())
                        .and_then(|monitor| {
                            if !targets.contains_key(id) { targets.insert(id.clone(), Brightness::new(monitor)); }
                            targets.get_mut(id).unwrap().apply(monitor, job.level)
                        }),
                    Err(error) => Err(error.clone()),
                };
                finish_brightness(job, outcome);
            }
            if !reads.is_empty() {
                let outcome = inventory.as_ref().map_err(Clone::clone).map(|inventory| {
                    inventory.iter().map(|monitor| {
                        if let Some(Some(outcome)) = pending.get(&monitor.id).map(|job| job.outcome.as_ref()) {
                            return outcome.clone().unwrap_or_else(|reason| BrightnessState::unavailable(monitor, reason));
                        }
                        if !targets.contains_key(&monitor.id) {
                            targets.insert(monitor.id.clone(), Brightness::new(monitor));
                        }
                        targets.get_mut(&monitor.id).unwrap().state(monitor)
                    }).collect::<Vec<_>>()
                });
                for reply in reads.drain(..) { let _ = reply.send(outcome.clone()); }
            }
            if let Ok(inventory) = &inventory {
                targets.retain(|id, _| inventory.iter().any(|monitor| monitor.id == *id));
                pending.retain(|id, _| inventory.iter().any(|monitor| monitor.id == *id));
            }
        }
    }
    unsafe { CoUninitialize() };
}

// ---------------------------------------------------------------------------------------------
// Wi-Fi y Bluetooth: Windows.Devices.Radios
// ---------------------------------------------------------------------------------------------

enum RadioMsg {
    Get(Reply<RadiosState>),
    Set(RadioTarget, bool, Reply<Result<RadiosState, String>>),
    Watch(bool),
    Changed,
}

struct Radios {
    app: AppHandle,
    tx: Sender<RadioMsg>,
    subscriptions: Vec<(Radio, EventRegistrationToken)>,
    last: Option<RadiosState>,
}

fn radio_access() -> Result<(), String> {
    match Radio::RequestAccessAsync().and_then(|operation| operation.get()) {
        Ok(status) if status == RadioAccessStatus::Allowed => Ok(()),
        Ok(_) => Err("Windows no permite controlar las radios (Configuración › Privacidad y seguridad › Radios).".into()),
        Err(error) => Err(format!("Windows no permite acceder a las radios ({error}).")),
    }
}

fn list_radios() -> Result<Vec<Radio>, String> {
    let view = Radio::GetRadiosAsync()
        .and_then(|operation| operation.get())
        .map_err(|error| format!("No se pudieron consultar las radios ({error})."))?;
    let count = view.Size().map_err(|error| error.to_string())?;
    Ok((0..count).filter_map(|index| view.GetAt(index).ok()).collect())
}

fn radio_info(states: &[RadioState], name: &str) -> RadioInfo {
    if states.is_empty() {
        return RadioInfo::unavailable(format!("No hay adaptador {name}."));
    }
    if states.iter().any(|state| *state == RadioState::On) {
        return RadioInfo { state: "on", reason: None };
    }
    if states.iter().any(|state| *state == RadioState::Off) {
        return RadioInfo { state: "off", reason: None };
    }
    if states.iter().all(|state| *state == RadioState::Disabled) {
        return RadioInfo::unavailable("Desactivado por Windows o por un interruptor del equipo.");
    }
    RadioInfo::unavailable("Windows no informa del estado.")
}

fn summarize(radios: &[Radio]) -> RadiosState {
    let states_of = |kind: RadioKind| -> Vec<RadioState> {
        radios
            .iter()
            .filter(|radio| radio.Kind().map(|k| k == kind).unwrap_or(false))
            .filter_map(|radio| radio.State().ok())
            .collect()
    };
    RadiosState {
        wifi: radio_info(&states_of(RadioKind::WiFi), RadioTarget::Wifi.label()),
        bluetooth: radio_info(&states_of(RadioKind::Bluetooth), RadioTarget::Bluetooth.label()),
    }
}

impl Radios {
    fn read(&mut self) -> RadiosState {
        let state = match radio_access().and_then(|_| list_radios()) {
            Ok(radios) => summarize(&radios),
            Err(reason) => RadiosState::unavailable(&reason),
        };
        self.last = Some(state.clone());
        state
    }

    fn set(&mut self, target: RadioTarget, on: bool) -> Result<RadiosState, String> {
        radio_access()?;
        let wanted = if on { RadioState::On } else { RadioState::Off };
        let mut touched = false;
        for radio in list_radios()? {
            if radio.Kind().map(|kind| kind != target.kind()).unwrap_or(true) {
                continue;
            }
            if radio.State().map(|state| state == RadioState::Disabled).unwrap_or(false) {
                continue;
            }
            touched = true;
            let status = radio
                .SetStateAsync(wanted)
                .and_then(|operation| operation.get())
                .map_err(|error| format!("No se pudo cambiar {} ({error}).", target.label()))?;
            if status != RadioAccessStatus::Allowed {
                return Err(format!("Windows denegó el cambio de {}.", target.label()));
            }
        }
        if !touched {
            return Err(format!("{} no está disponible para cambiar.", target.label()));
        }
        Ok(self.read())
    }

    fn subscribe(&mut self) {
        self.unsubscribe();
        if radio_access().is_err() {
            return;
        }
        let Ok(radios) = list_radios() else { return };
        for radio in radios {
            let tx = self.tx.clone();
            let handler = TypedEventHandler::<Radio, IInspectable>::new(move |_, _| {
                let _ = tx.send(RadioMsg::Changed);
                Ok(())
            });
            if let Ok(token) = radio.StateChanged(&handler) {
                self.subscriptions.push((radio, token));
            }
        }
    }

    fn unsubscribe(&mut self) {
        for (radio, token) in self.subscriptions.drain(..) {
            let _ = radio.RemoveStateChanged(token);
        }
    }

    fn changed(&mut self) {
        if self.subscriptions.is_empty() {
            return;
        }
        let previous = self.last.clone();
        let state = self.read();
        if previous.as_ref() != Some(&state) {
            let _ = self.app.emit("controls-radios", state);
        }
    }
}

fn radio_thread(app: AppHandle, rx: Receiver<RadioMsg>, tx: Sender<RadioMsg>) {
    // WinRT en MTA y en un hilo propio: las esperas `.get()` nunca bloquean la interfaz.
    if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_err() {
        return;
    }
    {
        let mut radios = Radios { app, tx, subscriptions: Vec::new(), last: None };
        let mut watching = false;
        while let Ok(message) = rx.recv() {
            match message {
                RadioMsg::Get(reply) => {
                    let _ = reply.send(radios.read());
                }
                RadioMsg::Set(target, on, reply) => {
                    let _ = reply.send(radios.set(target, on));
                }
                RadioMsg::Watch(on) => {
                    if on != watching {
                        watching = on;
                        if on { radios.subscribe(); } else { radios.unsubscribe(); }
                    }
                }
                RadioMsg::Changed => radios.changed(),
            }
        }
        radios.unsubscribe();
    }
    unsafe { RoUninitialize() };
}

// ---------------------------------------------------------------------------------------------
// Modo de energía: overlay schemes de powrprof (cargados dinámicamente)
// ---------------------------------------------------------------------------------------------

const OVERLAY_EFFICIENCY: GUID = GUID::from_u128(0x961cc777_2547_4f9d_8174_7d86181b8a7a);
const OVERLAY_BALANCED: GUID = GUID::from_u128(0);
const OVERLAY_PERFORMANCE: GUID = GUID::from_u128(0x3af9b8d9_7c97_431d_ad78_34a8bfea439f);

type GetOverlayFn = unsafe extern "system" fn(*mut GUID) -> u32;
type SetOverlayFn = unsafe extern "system" fn(GUID) -> u32;

/// `PowerGetEffectiveOverlayScheme`/`PowerSetActiveOverlayScheme`: se resuelven en tiempo de ejecución
/// para no depender de que la biblioteca de importación los incluya (Windows 10 1709 o posterior).
fn overlay_api() -> Option<(GetOverlayFn, SetOverlayFn)> {
    static API: OnceLock<Option<(GetOverlayFn, SetOverlayFn)>> = OnceLock::new();
    *API.get_or_init(|| unsafe {
        let module = LoadLibraryW(w!("powrprof.dll")).ok()?;
        let get = GetProcAddress(module, s!("PowerGetEffectiveOverlayScheme"))?;
        let set = GetProcAddress(module, s!("PowerSetActiveOverlayScheme"))?;
        Some((
            std::mem::transmute::<unsafe extern "system" fn() -> isize, GetOverlayFn>(get),
            std::mem::transmute::<unsafe extern "system" fn() -> isize, SetOverlayFn>(set),
        ))
    })
}

fn overlay_guid(mode: PowerMode) -> GUID {
    match mode {
        PowerMode::Efficiency => OVERLAY_EFFICIENCY,
        PowerMode::Balanced => OVERLAY_BALANCED,
        PowerMode::Performance => OVERLAY_PERFORMANCE,
    }
}

fn mode_name(guid: &GUID) -> &'static str {
    if *guid == OVERLAY_EFFICIENCY {
        "efficiency"
    } else if *guid == OVERLAY_BALANCED {
        "balanced"
    } else if *guid == OVERLAY_PERFORMANCE {
        "performance"
    } else {
        "other"
    }
}

fn power_unavailable(reason: impl Into<String>) -> PowerState {
    PowerState { available: false, mode: None, reason: Some(reason.into()) }
}

fn power_state() -> PowerState {
    let Some((get, _)) = overlay_api() else {
        return power_unavailable("El modo de energía no está disponible en esta versión de Windows.");
    };
    let mut guid = GUID::from_u128(0);
    let code = unsafe { get(&mut guid) };
    if code != 0 {
        return power_unavailable(format!("Windows no informa del modo de energía (código {code})."));
    }
    PowerState { available: true, mode: Some(mode_name(&guid)), reason: None }
}

fn power_set(mode: PowerMode) -> Result<PowerState, String> {
    let Some((_, set)) = overlay_api() else {
        return Err("El modo de energía no está disponible en esta versión de Windows.".into());
    };
    let code = unsafe { set(overlay_guid(mode)) };
    if code != 0 {
        return Err(format!("Windows rechazó el cambio de modo de energía (código {code})."));
    }
    Ok(power_state())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wmi_identity_is_exact_and_never_uses_an_unrelated_panel() {
        let device = wmi_device_id(r"\\?\display#AUO1234#5&abc&0&UID256#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}").unwrap();
        assert!(wmi_instance_matches(&device, r"DISPLAY\AUO1234\5&abc&0&UID256_0".encode_utf16()));
        assert!(wmi_instance_matches(&device, r"DISPLAY\AUO1234\5&abc&0&UID256".encode_utf16()));
        assert!(!wmi_instance_matches(&device, r"DISPLAY\AUO1234\5&abc&0&UID257_0".encode_utf16()));
        assert!(!wmi_instance_matches(&device, r"DISPLAY\AUO1234\5&abc&0&UID2560_0".encode_utf16()));
        assert!(!wmi_instance_matches(&device, r"DISPLAY\DEL5678\5&abc&0&UID256_0".encode_utf16()));
        assert!(!wmi_instance_matches(&device, r"DISPLAY\AUO1234\5&abc&0&UID256_0_other".encode_utf16()));
        assert!(wmi_device_id(r"\\.\DISPLAY1").is_none());
    }

    #[test]
    fn brightness_coalesces_only_the_same_target_and_keeps_replies_isolated() {
        let mut pending = HashMap::new();
        let (a1, mut answer_a1) = oneshot::channel();
        let (b, mut answer_b) = oneshot::channel();
        let (a2, mut answer_a2) = oneshot::channel();
        queue_brightness(&mut pending, "A".into(), 15, a1);
        queue_brightness(&mut pending, "B".into(), 72, b);
        queue_brightness(&mut pending, "A".into(), 35, a2);
        assert_eq!(pending["A"].level, 35);
        assert_eq!(pending["B"].level, 72);
        assert_eq!(pending["A"].replies.len(), 2);
        let state = BrightnessState {
            monitor_id: "A".into(), name: "Pantalla A".into(), primary: true,
            available: true, level: 35, reason: None, source: Some("ddc"),
        };
        finish_brightness(pending.get_mut("A").unwrap(), Ok(state));
        assert_eq!(answer_a1.try_recv().unwrap().unwrap().monitor_id, "A");
        assert_eq!(answer_a2.try_recv().unwrap().unwrap().level, 35);
        assert!(matches!(answer_b.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
        finish_brightness(pending.get_mut("B").unwrap(), Err("B desconectada".into()));
        assert_eq!(answer_b.try_recv().unwrap().unwrap_err(), "B desconectada");
    }

    #[test]
    fn ddc_range_maps_both_ways() {
        assert_eq!(ddc_percent(0, 50, 100), 50);
        assert_eq!(ddc_percent(20, 20, 80), 0);
        assert_eq!(ddc_percent(20, 80, 80), 100);
        assert_eq!(ddc_percent(20, 50, 80), 50);
        // Valor fuera de rango y rango degenerado no desbordan.
        assert_eq!(ddc_percent(20, 5, 80), 0);
        assert_eq!(ddc_percent(20, 200, 80), 100);
        assert_eq!(ddc_percent(50, 50, 50), 0);
        assert_eq!(ddc_target(20, 80, 100), 80);
        assert_eq!(ddc_target(20, 80, 1), 21);
        assert_eq!(ddc_target(20, 80, 250), 80);
        assert_eq!(ddc_target(50, 50, 40), 50);
    }

    #[test]
    fn volume_percent_clamps_and_rounds() {
        assert_eq!(percent(0.0), 0);
        assert_eq!(percent(0.495), 50);
        assert_eq!(percent(1.7), 100);
        assert_eq!(percent(-0.2), 0);
    }

    #[test]
    fn radio_states_collapse_per_kind() {
        assert_eq!(radio_info(&[], "Wi-Fi").state, "unavailable");
        assert_eq!(radio_info(&[RadioState::Off, RadioState::On], "Wi-Fi").state, "on");
        assert_eq!(radio_info(&[RadioState::Disabled, RadioState::Off], "Wi-Fi").state, "off");
        assert_eq!(radio_info(&[RadioState::Disabled], "Wi-Fi").state, "unavailable");
        assert_eq!(radio_info(&[RadioState::Unknown], "Wi-Fi").state, "unavailable");
    }

    #[test]
    fn power_modes_round_trip() {
        for (mode, name) in [
            (PowerMode::Efficiency, "efficiency"),
            (PowerMode::Balanced, "balanced"),
            (PowerMode::Performance, "performance"),
        ] {
            assert_eq!(mode_name(&overlay_guid(mode)), name);
        }
        assert_eq!(mode_name(&GUID::from_u128(0xded574b5_45a0_4f42_8737_46345c09c238)), "other");
    }
}
