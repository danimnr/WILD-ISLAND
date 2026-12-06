use std::{collections::BTreeMap, mem::size_of, path::PathBuf, sync::{atomic::{AtomicBool, AtomicU64, Ordering}, mpsc, Arc, Mutex}, time::{Duration, Instant}};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::{oneshot, watch};
use windows::{
    core::{Error as WinError, Result as WinResult, HRESULT},
    Win32::{
        Foundation::{GetLastError, SetLastError, HWND, LPARAM, LRESULT, RECT, WPARAM, ERROR_SUCCESS},
        Graphics::{
            Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
            Gdi::{CreateRectRgn, DeleteObject, SetWindowRgn},
        },
        System::{
            Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
            WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
        },
        UI::{
            // DPI is supplied by the common physical-monitor inventory.
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                GetClassNameW, GetDesktopWindow, GetForegroundWindow, GetShellWindow,
                GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindowVisible, SetWindowLongPtrW,
                SetWindowPos, ShowWindow, GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST, SW_HIDE,
                SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
                SWP_NOSIZE, SWP_SHOWWINDOW, WS_CAPTION, WS_THICKFRAME, WS_EX_CLIENTEDGE,
                WS_EX_WINDOWEDGE, WM_NCACTIVATE, WM_NCDESTROY, WM_NCPAINT,
            },
        },
    },
};
use crate::{appearance::{Appearance, FullscreenMode, Profiles}, blur, monitors::{self, Monitor}, state::{Battery, SharedState}};

/// Logical canvas of the native window. It never changes size; only the window region does.
const HOT_ZONE: u32 = 3;
const STRIP_WIDTH: u32 = 340;
const STRIP_HEIGHT: u32 = 30;
const EXPANDED_WIDTH: u32 = 420;
const EXPANDED_HEIGHT: u32 = 280;
/// Expanded region includes the soft shadow gutter below the surface.
const EXPANDED_REGION_HEIGHT: u32 = 300;

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum SurfaceMode { Compact, Transition, Expanded, Hidden, Strip }

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct BlurBounds {
    pub width: f64,
    pub height: f64,
    pub radius: f64,
}

impl BlurBounds {
    fn validate(self) -> Result<Self, String> {
        if !self.width.is_finite() || !(280.0..=560.0).contains(&self.width)
            || !self.height.is_finite() || !(4.0..=f64::from(EXPANDED_HEIGHT)).contains(&self.height)
            || !self.radius.is_finite() || !(0.0..=32.0).contains(&self.radius) {
            return Err("Los límites del desenfoque deben tener ancho de 280 a 560 px, alto de 4 a 280 px y radio de 0 a 32 px.".into());
        }
        Ok(self)
    }

    fn settled(mode: SurfaceMode, appearance: Appearance) -> Self {
        match mode {
            SurfaceMode::Expanded => Self { width: f64::from(EXPANDED_WIDTH), height: f64::from(EXPANDED_HEIGHT), radius: 30.0 },
            SurfaceMode::Strip => Self { width: f64::from(STRIP_WIDTH), height: f64::from(STRIP_HEIGHT), radius: 15.0 },
            _ => Self { width: f64::from(appearance.width), height: f64::from(appearance.height), radius: 22.0 },
        }
    }
}

pub enum Request {
    Mode { mode: SurfaceMode, reply: oneshot::Sender<Result<bool, String>> },
    Appearance { appearance: Appearance, reply: oneshot::Sender<Result<Appearance, String>> },
    BlurBounds { bounds: BlurBounds, reply: oneshot::Sender<Result<bool, String>> },
    Stop,
}

pub struct Island {
    hwnd: usize,
    label: String,
    monitor_id: String,
    monitor: Mutex<Primary>,
    backdrop: blur::Backdrop,
    requests: mpsc::Sender<Request>,
    appearance: Mutex<Appearance>,
    profiles: Arc<Mutex<ProfileStorage>>,
    stopped: AtomicBool,
    /// True while the fullscreen strip replaces the capsule (read by the UI on startup).
    strip: AtomicBool,
}

struct Layout {
    mode: SurfaceMode,
    /// Window hidden because another app is fullscreen (fullscreen = hide).
    fullscreen: bool,
    /// Fullscreen strip presented instead of the capsule (fullscreen = strip).
    strip: bool,
    primary: Option<Primary>,
    bounds: BlurBounds,
    /// Whether the composition backdrop is currently enabled.
    blur_on: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct Primary {
    rect: RECT,
    dpi: u32,
}

const BORDERLESS_SUBCLASS_ID: usize = 1;

unsafe extern "system" fn borderless_proc(
    hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, id: usize, _: usize,
) -> LRESULT {
    match message {
        // This window has no native non-client surface to draw. Preserve Tao's
        // activation bookkeeping, but tell DefWindowProc not to repaint a caption.
        WM_NCACTIVATE => DefSubclassProc(hwnd, message, wparam, LPARAM(-1)),
        WM_NCPAINT => LRESULT(0),
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(borderless_proc), id);
            DefSubclassProc(hwnd, message, wparam, lparam)
        }
        _ => DefSubclassProc(hwnd, message, wparam, lparam),
    }
}

impl Island {
    fn new(window: &WebviewWindow, monitor: &Monitor, profiles: Arc<Mutex<ProfileStorage>>) -> Result<(Self, mpsc::Receiver<Request>), String> {
        let appearance = profiles.lock().unwrap_or_else(|e| e.into_inner()).data.profiles
            .get(&monitor.id).ok_or("No se encontró el perfil de la pantalla.")?.appearance;
        let hwnd = window.hwnd().map_err(|error| error.to_string())?.0 as usize;
        // Created on the HWND-owning UI thread, before this invisible window can
        // be shown. Keep the backdrop disabled until both silhouettes exist.
        let native = HWND(hwnd as *mut std::ffi::c_void);
        if !unsafe { SetWindowSubclass(native, Some(borderless_proc), BORDERLESS_SUBCLASS_ID, 0) }.as_bool() {
            return Err("No se pudo configurar la ventana sin marco nativo.".into());
        }
        let backdrop = blur::Backdrop::new(native)?;
        let (requests, receiver) = mpsc::channel();
        Ok((Self {
            hwnd, label: window.label().into(), monitor_id: monitor.id.clone(),
            monitor: Mutex::new(Primary::from(monitor)), backdrop, requests,
            appearance: Mutex::new(appearance), profiles, stopped: AtomicBool::new(false),
            strip: AtomicBool::new(false),
        }, receiver))
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.requests.send(Request::Stop);
    }

    fn handle(&self) -> HWND { HWND(self.hwnd as *mut std::ffi::c_void) }

    pub fn appearance(&self) -> Appearance {
        *self.appearance.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn strip_active(&self) -> bool { self.strip.load(Ordering::Relaxed) }

    pub async fn set_surface_mode(&self, mode: SurfaceMode) -> Result<bool, String> {
        let (reply, result) = oneshot::channel();
        self.requests.send(Request::Mode { mode, reply })
            .map_err(|_| "El servicio de escritorio no está disponible.".to_string())?;
        result.await.map_err(|_| "El servicio de escritorio se ha detenido.".to_string())?
    }

    pub async fn set_appearance(&self, appearance: Appearance) -> Result<Appearance, String> {
        let appearance = appearance.validate()?;
        let (reply, result) = oneshot::channel();
        self.requests.send(Request::Appearance { appearance, reply })
            .map_err(|_| "El servicio de escritorio no está disponible.".to_string())?;
        result.await.map_err(|_| "El servicio de escritorio se ha detenido.".to_string())?
    }

    pub async fn set_blur_bounds(&self, bounds: BlurBounds) -> Result<bool, String> {
        let (reply, result) = oneshot::channel();
        self.requests.send(Request::BlurBounds { bounds, reply })
            .map_err(|_| "El servicio de escritorio no está disponible.".to_string())?;
        result.await.map_err(|_| "El servicio de escritorio se ha detenido.".to_string())?
    }

    // Post-setup HWND mutations run on the desktop worker. No shared lock is held
    // while Windows synchronously delivers messages to the owning UI thread.
    fn place(&self, primary: Primary, layout: &mut Layout) -> WinResult<()> {
        let width = ((600 * primary.dpi + 48) / 96) as i32;
        let height = ((320 * primary.dpi + 48) / 96) as i32;
        let x = primary.rect.left + (primary.rect.right - primary.rect.left - width) / 2;
        unsafe {
            // Tao keeps caption/edge styles even with decorations=false. With a
            // transparent client these can paint through on native activation.
            let mut frame_flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER;
            for (index, mask) in [
                (GWL_STYLE, (WS_CAPTION | WS_THICKFRAME).0),
                (GWL_EXSTYLE, (WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE).0),
            ] {
                SetLastError(ERROR_SUCCESS);
                let previous = GetWindowLongPtrW(self.handle(), index);
                if previous == 0 { GetLastError().ok()?; }
                let borderless = previous & !(mask as isize);
                if borderless != previous {
                    SetLastError(ERROR_SUCCESS);
                    if SetWindowLongPtrW(self.handle(), index, borderless) == 0 {
                        GetLastError().ok()?;
                    }
                    frame_flags |= SWP_FRAMECHANGED;
                }
            }
            SetWindowPos(self.handle(), HWND_TOPMOST, x, primary.rect.top, width, height, frame_flags)?;
        }
        let (mode, appearance, bounds) = (layout.mode, self.appearance(), layout.bounds);
        self.surface(primary, mode, appearance, bounds, &mut layout.blur_on)
            .map_err(|message| WinError::new(HRESULT(0x80004005_u32 as i32), message.as_str()))
    }

    fn sync_primary(&self, layout: &mut Layout) -> WinResult<Primary> {
        let current = *self.monitor.lock().unwrap_or_else(|e| e.into_inner());
        if layout.primary != Some(current) {
            self.place(current, layout)?;
            layout.primary = Some(current);
        }
        Ok(current)
    }

    /// Install the composition silhouette and input region for `mode`. Disable
    /// the backdrop before shrinking to the hot zone and enable it only after
    /// both silhouettes are installed.
    fn surface(&self, primary: Primary, mode: SurfaceMode, appearance: Appearance, bounds: BlurBounds, blur_on: &mut bool) -> Result<(), String> {
        let want = appearance.blur && mode != SurfaceMode::Hidden;
        if *blur_on && !want {
            self.backdrop.set_enabled(false)?;
            *blur_on = false;
        }
        let visual_bounds = if mode == SurfaceMode::Transition { bounds } else { BlurBounds::settled(mode, appearance) };
        self.backdrop.set_bounds(primary.dpi, visual_bounds.width, visual_bounds.height, visual_bounds.radius)?;
        self.clip(primary, mode, appearance, bounds, want)
            .map_err(|error| format!("No se pudo cambiar la región de la isla: {error}"))?;
        if !*blur_on && want {
            self.backdrop.set_enabled(true)?;
            *blur_on = true;
        }
        Ok(())
    }

    fn clip(&self, primary: Primary, mode: SurfaceMode, appearance: Appearance, bounds: BlurBounds, silhouette: bool) -> WinResult<()> {
        if silhouette {
            let bounds = if mode == SurfaceMode::Transition { bounds } else { BlurBounds::settled(mode, appearance) };
            return blur::clip(self.handle(), primary.dpi, bounds.width, bounds.height, bounds.radius);
        }
        let (width, height) = match mode {
            SurfaceMode::Compact => (appearance.width, appearance.height + 12),
            SurfaceMode::Transition => (appearance.width.max(EXPANDED_WIDTH), EXPANDED_REGION_HEIGHT),
            SurfaceMode::Expanded => (EXPANDED_WIDTH, EXPANDED_REGION_HEIGHT),
            SurfaceMode::Hidden => (appearance.width, HOT_ZONE),
            SurfaceMode::Strip => (STRIP_WIDTH, STRIP_HEIGHT + 12),
        };
        // Round outward from logical canvas coordinates so fractional DPI cannot
        // clip a surface edge. The region, unlike CSS pointer-events, passes the
        // remaining transparent canvas through to other applications.
        let left = ((600 - width) * primary.dpi / 192) as i32;
        let right = (((600 + width) * primary.dpi + 191) / 192) as i32;
        let bottom = ((height * primary.dpi + 95) / 96) as i32;
        unsafe {
            let region = CreateRectRgn(left, 0, right, bottom);
            if region.is_invalid() { return Err(WinError::from_win32()); }
            if SetWindowRgn(self.handle(), region, true) == 0 {
                let error = WinError::from_win32();
                // Windows owns the HRGN only after SetWindowRgn succeeds.
                let _ = DeleteObject(region);
                return Err(error);
            }
        }
        Ok(())
    }

    fn present(&self, visible: bool, strip: bool, primary: Primary, layout: &mut Layout) -> Result<(), String> {
        let appearance = self.appearance();
        if !visible {
            layout.fullscreen = true;
            layout.strip = false;
            layout.mode = SurfaceMode::Compact;
            layout.bounds = BlurBounds::settled(SurfaceMode::Compact, appearance);
            unsafe { let _ = ShowWindow(self.handle(), SW_HIDE); }
            self.surface(primary, SurfaceMode::Compact, appearance, layout.bounds, &mut layout.blur_on)?;
        } else {
            // Restoration always starts from the resting state, never at a stale hover
            // size queued before the island was hidden.
            layout.mode = if strip || layout.strip { SurfaceMode::Compact } else { layout.mode };
            layout.bounds = BlurBounds::settled(layout.mode, appearance);
            self.surface(primary, layout.mode, appearance, layout.bounds, &mut layout.blur_on)?;
            unsafe {
                SetWindowPos(self.handle(), HWND_TOPMOST, 0, 0, 0, 0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW)
                    .map_err(|error| format!("No se pudo mostrar la isla: {error}"))?;
            }
            layout.fullscreen = false;
            layout.strip = strip;
        }
        self.strip.store(layout.strip, Ordering::Relaxed);
        Ok(())
    }

    fn request(&self, request: Request, layout: &mut Layout, app: &AppHandle, shared: &SharedState) {
        match request {
            Request::Mode { mode, reply } => {
                let rejected = if layout.strip { !matches!(mode, SurfaceMode::Transition | SurfaceMode::Strip) }
                    else { mode == SurfaceMode::Strip || (layout.fullscreen && !matches!(mode, SurfaceMode::Compact | SurfaceMode::Hidden)) };
                let result = if rejected {
                    Ok(false)
                } else {
                    (|| -> Result<bool, String> {
                        let current = self.sync_primary(layout)
                            .map_err(|error| format!("No se pudo actualizar el monitor: {error}"))?;
                        let appearance = self.appearance();
                        self.surface(current, mode, appearance, layout.bounds, &mut layout.blur_on)?;
                        layout.mode = mode;
                        if mode != SurfaceMode::Transition {
                            layout.bounds = BlurBounds::settled(mode, appearance);
                        }
                        Ok(true)
                    })()
                };
                if let Err(error) = &result { shared.report(app, error); }
                let _ = reply.send(result);
            }
            Request::BlurBounds { bounds, reply } => {
                let result = if layout.fullscreen || !self.appearance().blur || layout.mode != SurfaceMode::Transition {
                    // Settled/fullscreen state wins over any late animation IPC.
                    Ok(false)
                } else {
                    bounds.validate().and_then(|bounds| {
                        let current = self.sync_primary(layout)
                            .map_err(|error| format!("No se pudo actualizar el monitor: {error}"))?;
                        self.surface(current, layout.mode, self.appearance(), bounds, &mut layout.blur_on)?;
                        layout.bounds = bounds;
                        Ok(true)
                    })
                };
                if let Err(error) = &result { shared.report(app, error); }
                let _ = reply.send(result);
            }
            Request::Appearance { appearance, reply } => {
                let result = self.save_appearance(appearance, layout);
                if let Err(error) = &result { shared.report(app, error); }
                let _ = reply.send(result);
            }
            Request::Stop => {}
        }
    }

    fn save_appearance(&self, appearance: Appearance, layout: &mut Layout) -> Result<Appearance, String> {
        let previous = self.appearance();
        let current = self.sync_primary(layout)
            .map_err(|error| format!("No se pudo actualizar el monitor: {error}"))?;
        let result = self.surface(current, layout.mode, appearance, layout.bounds, &mut layout.blur_on)
            .and_then(|()| {
                let mut storage = self.profiles.lock().unwrap_or_else(|e| e.into_inner());
                let mut updated = storage.data.clone();
                updated.profiles.get_mut(&self.monitor_id)
                    .ok_or("No se encontró el perfil de la pantalla.")?.appearance = appearance;
                updated.save(&storage.path).map_err(|error| format!("No se pudo guardar la apariencia de la isla: {error}"))?;
                storage.data = updated;
                Ok(())
            });
        if let Err(mut message) = result {
            if let Err(restore) = self.surface(current, layout.mode, previous, layout.bounds, &mut layout.blur_on) {
                message.push_str(&format!(" No se pudo restaurar la apariencia anterior: {restore}"));
            }
            return Err(message);
        }
        *self.appearance.lock().unwrap_or_else(|e| e.into_inner()) = appearance;
        if layout.mode != SurfaceMode::Transition {
            layout.bounds = BlurBounds::settled(layout.mode, appearance);
        }
        Ok(appearance)
    }
}

impl From<&Monitor> for Primary {
    fn from(monitor: &Monitor) -> Self {
        Self { rect: RECT {
            left: monitor.x, top: monitor.y,
            right: monitor.x + monitor.width as i32, bottom: monitor.y + monitor.height as i32,
        }, dpi: monitor.dpi }
    }
}

fn fullscreen(app: &AppHandle, monitor: RECT) -> WinResult<bool> {
    unsafe {
        let foreground = GetForegroundWindow();
        let own = app.state::<crate::Services>().desktop.owns(foreground);
        if foreground.0.is_null() || own || foreground == GetDesktopWindow()
            || foreground == GetShellWindow() || !IsWindowVisible(foreground).as_bool()
            || IsIconic(foreground).as_bool() {
            return Ok(false);
        }
        let mut class = [0_u16; 128];
        let length = GetClassNameW(foreground, &mut class) as usize;
        let class = &class[..length];
        for shell in ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"] {
            if class.iter().copied().eq(shell.encode_utf16()) { return Ok(false); }
        }
        let mut bounds = RECT::default();
        if DwmGetWindowAttribute(foreground, DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut bounds as *mut RECT as *mut std::ffi::c_void, size_of::<RECT>() as u32).is_err() {
            GetWindowRect(foreground, &mut bounds)?;
        }
        // Compare this monitor, not its work area. Maximized windows above an
        // unchanged taskbar therefore do not count as fullscreen.
        Ok(bounds.left <= monitor.left + 1 && bounds.top <= monitor.top + 1
            && bounds.right >= monitor.right - 1 && bounds.bottom >= monitor.bottom - 1)
    }
}

fn battery() -> WinResult<Option<Battery>> {
    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut status)?; }
    if status.BatteryFlag == 255 || status.BatteryFlag & 128 != 0 || status.BatteryLifePercent > 100 {
        return Ok(None);
    }
    Ok(Some(Battery {
        percent: status.BatteryLifePercent,
        charging: status.BatteryFlag & 8 != 0,
    }))
}

fn start_island(app: AppHandle, shared: Arc<SharedState>, desktop: Arc<Island>,
    requests: mpsc::Receiver<Request>) -> std::io::Result<()> {
    std::thread::Builder::new().name(format!("wild-{}", desktop.label)).spawn(move || {
        if let Err(error) = unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            shared.report(&app, format!("No se pudo inicializar el desenfoque del escritorio: {error}"));
            return;
        }
        struct Apartment;
        impl Drop for Apartment {
            fn drop(&mut self) { unsafe { RoUninitialize(); } }
        }
        let _apartment = Apartment;
        let initial = if desktop.appearance().auto_hide { SurfaceMode::Hidden } else { SurfaceMode::Compact };
        let mut layout = Layout {
            mode: initial, fullscreen: false, strip: false, primary: None,
            bounds: BlurBounds::settled(initial, desktop.appearance()),
            blur_on: false,
        };
        let mut shown = false;
        let mut first = true;
        let mut was_strip = false;
        let mut last_window_error = false;
        let mut tick_at = Instant::now();
        loop {
            if desktop.stopped.load(Ordering::Acquire) { break; }
            if Instant::now() >= tick_at {
                let tick = (|| -> WinResult<(bool, bool)> {
                    let current = desktop.sync_primary(&mut layout)?;
                    let covered = fullscreen(&app, current.rect)?;
                    let strip = covered && desktop.appearance().fullscreen == FullscreenMode::Strip;
                    Ok((!covered || strip, strip))
                })();
                match tick {
                    Ok((visible, strip)) => {
                        last_window_error = false;
                        if first || shown != visible || layout.fullscreen == visible || layout.strip != strip {
                            let current = layout.primary.expect("El monitor se obtiene antes de cambiar la visibilidad");
                            let result = desktop.present(visible, strip, current, &mut layout);
                            if !visible {
                                if let Err(error) = app.emit_to(desktop.label.as_str(), "island-collapsed", ()) {
                                    eprintln!("No se pudo notificar el modo compacto: {error}");
                                }
                            }
                            match result {
                                Ok(()) => {
                                    shown = visible;
                                    first = false;
                                    if was_strip != layout.strip {
                                        was_strip = layout.strip;
                                        if let Err(error) = app.emit_to(desktop.label.as_str(), "island-strip", was_strip) {
                                            eprintln!("No se pudo notificar la tira de pantalla completa: {error}");
                                        }
                                    }
                                }
                                Err(error) => shared.report(&app, format!("No se pudo actualizar la visibilidad de la isla: {error}")),
                            }
                        }
                    }
                    Err(error) => {
                        if !last_window_error {
                            shared.report(&app, format!("No se pudo comprobar el monitor o la pantalla completa: {error}"));
                            last_window_error = true;
                        }
                    }
                }
                tick_at = Instant::now() + Duration::from_millis(750);
            }
            match requests.recv_timeout(tick_at.saturating_duration_since(Instant::now())) {
                Ok(Request::Stop) => break,
                Ok(request) => desktop.request(request, &mut layout, &app, &shared),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    })?;
    Ok(())
}

struct ProfileStorage {
    path: PathBuf,
    data: Profiles,
}

struct WindowRecord {
    monitor_id: String,
    island: Option<Arc<Island>>,
    ready: watch::Sender<bool>,
}

#[derive(Default)]
struct CoordinatorState {
    monitors: Vec<Monitor>,
    windows: BTreeMap<String, WindowRecord>,
    published: Vec<MonitorInfo>,
}

/// One global inventory/profile coordinator; each active screen owns its HWND,
/// backdrop, animation requests and fullscreen worker independently.
pub struct Desktop {
    profiles: Arc<Mutex<ProfileStorage>>,
    state: Mutex<CoordinatorState>,
    reconciliation: Mutex<()>,
    stopped: AtomicBool,
    next_window: AtomicU64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MonitorInfo {
    #[serde(flatten)]
    pub monitor: Monitor,
    pub enabled: bool,
    pub window_label: Option<String>,
}

#[derive(Serialize)]
pub struct WindowContext {
    pub monitor_id: String,
    pub monitor_name: String,
}

fn window_label(id: &str, generation: u64) -> String {
    // Hash only the device part into valid Tauri ASCII. Each activation gets a
    // unique suffix so queued IPC from an old window cannot reach its successor.
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in id.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("island-{hash:016x}-{generation}")
}

impl Desktop {
    pub fn new(directory: PathBuf) -> Result<Self, String> {
        let monitors = monitors::enumerate()?;
        if monitors.is_empty() { return Err("Windows no detectó ninguna pantalla conectada.".into()); }
        let path = directory.join("monitors.json");
        let data = Profiles::load(&path, &directory.join("appearance.json"), &monitors)
            .map_err(|error| format!("No se pudieron cargar los perfiles de pantalla: {error}"))?;
        Ok(Self {
            profiles: Arc::new(Mutex::new(ProfileStorage { path, data })),
            state: Mutex::new(CoordinatorState { monitors, ..CoordinatorState::default() }),
            reconciliation: Mutex::new(()), stopped: AtomicBool::new(false), next_window: AtomicU64::new(1),
        })
    }

    pub async fn island(&self, label: &str) -> Result<Arc<Island>, String> {
        let mut ready = self.state.lock().unwrap_or_else(|e| e.into_inner()).windows.get(label)
            .ok_or("La isla de esta pantalla no está disponible.")?.ready.subscribe();
        loop {
            {
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let record = state.windows.get(label).ok_or("La isla de esta pantalla se ha cerrado.")?;
                if let Some(island) = &record.island { return Ok(island.clone()); }
            }
            ready.changed().await.map_err(|_| "La isla de esta pantalla se ha cerrado.".to_string())?;
        }
    }

    fn settled(&self, monitors: &[Monitor]) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.monitors != monitors { return false; }
        let storage = self.profiles.lock().unwrap_or_else(|e| e.into_inner());
        monitors.iter().all(|monitor| {
            let enabled = storage.data.profiles.get(&monitor.id).is_some_and(|profile| profile.enabled);
            enabled == state.windows.values().any(|record| record.monitor_id == monitor.id && record.island.is_some())
        }) && state.windows.values().all(|record| monitors.iter().any(|monitor| monitor.id == record.monitor_id))
    }

    pub fn context(&self, label: &str) -> Result<WindowContext, String> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let record = state.windows.get(label).ok_or("No se encontró la pantalla de esta isla.")?;
        let monitor = state.monitors.iter().find(|monitor| monitor.id == record.monitor_id)
            .ok_or("La pantalla de esta isla ya no está conectada.")?;
        Ok(WindowContext { monitor_id: monitor.id.clone(), monitor_name: monitor.name.clone() })
    }

    pub fn monitors(&self) -> Vec<MonitorInfo> {
        let (monitors, windows) = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (state.monitors.clone(), state.windows.iter().map(|(label, record)|
                (record.monitor_id.clone(), label.clone())).collect::<BTreeMap<_, _>>())
        };
        let storage = self.profiles.lock().unwrap_or_else(|e| e.into_inner());
        monitors.into_iter().map(|monitor| MonitorInfo {
            enabled: storage.data.profiles.get(&monitor.id).is_some_and(|profile| profile.enabled),
            window_label: windows.get(&monitor.id).cloned(), monitor,
        }).collect()
    }

    fn owns(&self, hwnd: HWND) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).windows.values()
            .any(|record| record.island.as_ref().is_some_and(|island| island.handle() == hwnd))
    }

    pub fn release_window(&self, label: &str) {
        let record = self.state.lock().unwrap_or_else(|e| e.into_inner()).windows.remove(label);
        if let Some(island) = record.and_then(|record| record.island) { island.stop(); }
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        for record in self.state.lock().unwrap_or_else(|e| e.into_inner()).windows.values() {
            if let Some(island) = &record.island { island.stop(); }
        }
    }

    fn publish(&self, app: &AppHandle) {
        let inventory = self.monitors();
        let changed = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.published == inventory { false } else {
                state.published = inventory.clone();
                true
            }
        };
        if changed {
            if let Err(error) = app.emit("monitors-changed", inventory) {
                eprintln!("No se pudo notificar el inventario de pantallas: {error}");
            }
        }
    }

    /// Tauri marshals HWND creation onto its UI thread. Outside setup, build
    /// from a background thread to avoid WebView2's synchronous-event deadlock,
    /// then marshal subclass/backdrop creation and shared hooks onto that UI.
    fn create_window(&self, app: &AppHandle, shared: &Arc<SharedState>, monitor: &Monitor, on_ui_thread: bool) -> Result<(), String> {
        let label = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.windows.values().any(|record| record.monitor_id == monitor.id) { return Ok(()); }
            let label = window_label(&monitor.id, self.next_window.fetch_add(1, Ordering::Relaxed));
            let (ready, _) = watch::channel(false);
            state.windows.insert(label.clone(), WindowRecord { monitor_id: monitor.id.clone(), island: None, ready });
            label
        };
        let result = (|| {
            let window = WebviewWindowBuilder::new(app, &label, WebviewUrl::App("index.html".into()))
                .title(format!("Wild Island · {}", monitor.name))
                .inner_size(600.0, 320.0).visible(false).focused(false)
                .decorations(false).transparent(true).shadow(false).always_on_top(true)
                .skip_taskbar(true).resizable(false).maximizable(false).minimizable(false)
                .build().map_err(|error| format!("No se pudo crear la isla de {}: {error}", monitor.name))?;
            let initialize = {
                let window = window.clone();
                let monitor = monitor.clone();
                let profiles = self.profiles.clone();
                move || -> Result<_, String> {
                    let (island, requests) = Island::new(&window, &monitor, profiles)?;
                    crate::shelf::attach_window(&window)?;
                    crate::capture::attach_window(&window)?;
                    Ok((Arc::new(island), requests))
                }
            };
            let (island, requests) = if on_ui_thread { initialize()? } else {
                let (reply, result) = mpsc::sync_channel(1);
                app.run_on_main_thread(move || { let _ = reply.send(initialize()); })
                    .map_err(|error| format!("No se pudo inicializar la isla en el escritorio: {error}"))?;
                result.recv().map_err(|_| "El escritorio se cerró durante la creación de la isla.".to_string())??
            };
            {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let record = state.windows.get_mut(&label).ok_or("La ventana de la isla se cerró durante su creación.")?;
                record.island = Some(island.clone());
            }
            start_island(app.clone(), shared.clone(), island, requests)
                .map_err(|error| format!("No se pudo iniciar el escritorio de {}: {error}", monitor.name))?;
            if let Some(record) = self.state.lock().unwrap_or_else(|e| e.into_inner()).windows.get(&label) {
                record.ready.send_replace(true);
            }
            Ok(())
        })();
        if result.is_err() {
            self.release_window(&label);
            crate::sysstats::release_window(app, &label);
            crate::controls::release_window(app, &label);
            if let Some(window) = app.get_webview_window(&label) { let _ = window.destroy(); }
        }
        result
    }

    fn reconcile(&self, app: &AppHandle, shared: &Arc<SharedState>, monitors: Vec<Monitor>, on_ui_thread: bool) -> Result<(), String> {
        let _reconciliation = self.reconciliation.lock().unwrap_or_else(|e| e.into_inner());
        if self.stopped.load(Ordering::Acquire) || self.settled(&monitors) { return Ok(()); }
        let enabled = {
            let mut storage = self.profiles.lock().unwrap_or_else(|e| e.into_inner());
            let mut updated = storage.data.clone();
            if updated.connect(&monitors) {
                updated.save(&storage.path).map_err(|error| format!("No se pudieron guardar los perfiles de pantalla: {error}"))?;
                storage.data = updated;
            }
            monitors.iter().filter(|monitor| storage.data.profiles.get(&monitor.id)
                .is_some_and(|profile| profile.enabled)).map(|monitor| monitor.id.clone()).collect::<Vec<_>>()
        };
        let removed = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.monitors = monitors.clone();
            let removed = state.windows.iter().filter(|(_, record)| !enabled.contains(&record.monitor_id))
                .map(|(label, _)| label.clone()).collect::<Vec<_>>();
            for record in state.windows.values() {
                if let Some(island) = &record.island {
                    if let Some(monitor) = monitors.iter().find(|monitor| monitor.id == record.monitor_id) {
                        *island.monitor.lock().unwrap_or_else(|e| e.into_inner()) = Primary::from(monitor);
                    }
                }
            }
            removed
        };
        let mut failure = None;
        for label in removed {
            self.release_window(&label);
            crate::sysstats::release_window(app, &label);
            crate::controls::release_window(app, &label);
            // destroy(), unlike close(), does not send CloseRequested and cannot
            // turn a per-display disable into a global application exit.
            if let Some(window) = app.get_webview_window(&label) {
                if let Err(error) = window.destroy() {
                    failure = Some(format!("No se pudo cerrar la isla desactivada: {error}"));
                }
            }
        }
        for monitor in monitors.iter().filter(|monitor| enabled.contains(&monitor.id)) {
            if let Err(error) = self.create_window(app, shared, monitor, on_ui_thread) { failure = Some(error); }
        }
        self.publish(app);
        failure.map_or(Ok(()), Err)
    }

    pub async fn set_monitor_enabled(self: Arc<Self>, app: AppHandle, id: String, enabled: bool) -> Result<Vec<MonitorInfo>, String> {
        tauri::async_runtime::spawn_blocking(move || {
            let monitors = monitors::enumerate()?;
            let mut storage = self.profiles.lock().unwrap_or_else(|e| e.into_inner());
            let mut updated = storage.data.clone();
            updated.set_enabled(&id, enabled, &monitors)?;
            updated.save(&storage.path).map_err(|error| format!("No se pudo guardar la selección de pantallas: {error}"))?;
            storage.data = updated;
            drop(storage);
            let shared = app.state::<crate::Services>().shared.clone();
            self.reconcile(&app, &shared, monitors, false)?;
            Ok(self.monitors())
        }).await.map_err(|error| format!("No se pudo actualizar la ventana de pantalla: {error}"))?
    }
}

pub fn monitor_id_for_window(app: &AppHandle, label: &str) -> Result<String, String> {
    app.try_state::<crate::Services>().ok_or("El escritorio no está disponible.")?
        .desktop.context(label).map(|context| context.monitor_id)
}

pub fn presentation_window(app: &AppHandle) -> Option<String> {
    let services = app.try_state::<crate::Services>()?;
    let state = services.desktop.state.lock().unwrap_or_else(|e| e.into_inner());
    state.windows.iter().filter(|(_, record)| record.island.is_some())
        .find(|(_, record)| state.monitors.iter().any(|monitor| monitor.id == record.monitor_id && monitor.primary))
        .or_else(|| state.windows.iter().find(|(_, record)| record.island.is_some()))
        .map(|(label, _)| label.clone())
}

pub fn start(app: AppHandle, shared: Arc<SharedState>, desktop: Arc<Desktop>) -> std::io::Result<()> {
    let initial = desktop.state.lock().unwrap_or_else(|e| e.into_inner()).monitors.clone();
    desktop.reconcile(&app, &shared, initial, true).map_err(std::io::Error::other)?;
    std::thread::Builder::new().name("wild-island-monitors".into()).spawn(move || {
        let mut battery_at = Instant::now();
        let mut last_error = None;
        while !desktop.stopped.load(Ordering::Acquire) {
            match monitors::enumerate() {
                Ok(monitors) => {
                    last_error = None;
                    if let Err(error) = desktop.reconcile(&app, &shared, monitors, false) {
                        shared.report(&app, error);
                    }
                }
                Err(error) => {
                    if last_error.as_ref() != Some(&error) { shared.report(&app, &error); }
                    last_error = Some(error);
                }
            }
            if Instant::now() >= battery_at {
                match battery() {
                    Ok(battery) => shared.update(&app, |snapshot| {
                        if snapshot.battery == battery { return false; }
                        snapshot.battery = battery;
                        true
                    }),
                    Err(error) => shared.report(&app, format!("No se pudo consultar la batería: {error}")),
                }
                battery_at = Instant::now() + Duration::from_secs(30);
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{window_label, Primary};
    use crate::monitors::Monitor;

    #[test]
    fn monitor_geometry_keeps_negative_coordinates_and_its_own_dpi() {
        let monitor = Monitor {
            id: "physical-left".into(), name: "Left".into(), device_name: r"\\.\DISPLAY2".into(),
            primary: false, x: -2560, y: -120, width: 2560, height: 1440, dpi: 144,
        };
        let placement = Primary::from(&monitor);
        assert_eq!(placement.rect.left, -2560);
        assert_eq!(placement.rect.right, 0);
        assert_eq!(placement.rect.top, -120);
        assert_eq!(placement.rect.bottom, 1320);
        assert_eq!(placement.dpi, 144);
        let mut moved = monitor.clone();
        moved.x = 1920;
        moved.dpi = 96;
        assert_ne!(Primary::from(&moved).rect, placement.rect);
        assert_eq!(placement.dpi, 144);
    }

    #[test]
    fn replacement_windows_cannot_receive_old_window_ipc() {
        let old = window_label(r"\\?\DISPLAY#device#a", 1);
        let new = window_label(r"\\?\DISPLAY#device#a", 2);
        let other = window_label(r"\\?\DISPLAY#device#b", 3);
        assert_ne!(old, new);
        assert_ne!(old, other);
        assert!(old.starts_with("island-"));
        assert!(old.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'));
    }
}
