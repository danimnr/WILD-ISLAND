use std::{mem::size_of, path::PathBuf, sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc, Mutex}, time::{Duration, Instant}};
use serde::Deserialize;
use tauri::{AppHandle, Emitter};
use tokio::sync::oneshot;
use windows::{
    core::{Error as WinError, Result as WinResult, HRESULT},
    Win32::{
        Foundation::{GetLastError, SetLastError, BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM, ERROR_SUCCESS},
        Graphics::{
            Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
            Gdi::{CreateRectRgn, DeleteObject, EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, SetWindowRgn,
                HDC, HMONITOR, MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTOPRIMARY},
        },
        System::{
            Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
            WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
        },
        UI::{
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                GetClassNameW, GetDesktopWindow, GetForegroundWindow, GetShellWindow,
                GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindowVisible, SetWindowLongPtrW,
                SetWindowPos, ShowWindow, GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST, SW_HIDE,
                SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
                SWP_NOSIZE, SWP_SHOWWINDOW, WS_CAPTION, WS_THICKFRAME, WS_EX_CLIENTEDGE,
                WS_EX_WINDOWEDGE, WM_NCACTIVATE, WM_NCDESTROY, WM_NCPAINT, MONITORINFOF_PRIMARY,
            },
        },
    },
};
use crate::{appearance::{Appearance, FullscreenMode}, blur, state::{Battery, SharedState}};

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
}

pub struct Desktop {
    hwnd: usize,
    backdrop: blur::Backdrop,
    requests: mpsc::Sender<Request>,
    appearance: Mutex<Appearance>,
    appearance_path: PathBuf,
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

impl Desktop {
    pub fn new(hwnd: usize, appearance_path: PathBuf) -> std::io::Result<(Self, mpsc::Receiver<Request>)> {
        let appearance = Appearance::load(&appearance_path).map_err(|error| {
            std::io::Error::new(error.kind(), format!("No se pudo cargar {}: {error}", appearance_path.display()))
        })?;
        // Desktop::new runs in Tauri setup on the HWND-owning UI thread, as
        // required by SetWindowSubclass. No worker may install this callback.
        let window = HWND(hwnd as *mut std::ffi::c_void);
        if !unsafe { SetWindowSubclass(window, Some(borderless_proc), BORDERLESS_SUBCLASS_ID, 0) }.as_bool() {
            return Err(std::io::Error::other("No se pudo configurar la ventana sin marco nativo."));
        }
        // Composition must be created on the HWND-owning UI thread. Keep it
        // disabled until the worker installs both the visual and input silhouettes.
        let backdrop = blur::Backdrop::new(window).map_err(std::io::Error::other)?;
        let (requests, receiver) = mpsc::channel();
        Ok((Self { hwnd, backdrop, requests, appearance: Mutex::new(appearance), appearance_path, strip: AtomicBool::new(false) }, receiver))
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
        let current = target(self.appearance().monitor)?;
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
        }
    }

    fn save_appearance(&self, appearance: Appearance, layout: &mut Layout) -> Result<Appearance, String> {
        let previous = self.appearance();
        let current = self.sync_primary(layout)
            .map_err(|error| format!("No se pudo actualizar el monitor: {error}"))?;
        let result = self.surface(current, layout.mode, appearance, layout.bounds, &mut layout.blur_on)
            .and_then(|()| appearance.save(&self.appearance_path)
                .map_err(|error| format!("No se pudo guardar la apariencia de la isla: {error}")));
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
        if previous.monitor != appearance.monitor {
            self.sync_primary(layout).map_err(|error| format!("No se pudo mover la isla al monitor elegido: {error}"))?;
        }
        Ok(appearance)
    }
}

/// A connected display as offered to the user. `id` is the Windows display number
/// (`\\.\DISPLAYn`); 0 in settings means "the primary monitor, whichever it is".
#[derive(Clone, serde::Serialize)]
pub struct MonitorEntry {
    pub id: u32,
    pub label: String,
    pub primary: bool,
}

struct Display {
    handle: HMONITOR,
    number: u32,
    rect: RECT,
    primary: bool,
}

unsafe extern "system" fn collect_monitor(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    (*(data.0 as *mut Vec<HMONITOR>)).push(monitor);
    BOOL(1)
}

fn displays() -> Vec<Display> {
    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect_monitor), LPARAM(&mut handles as *mut Vec<HMONITOR> as isize));
    }
    let mut found = Vec::new();
    for handle in handles {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if !unsafe { GetMonitorInfoW(handle, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) }.as_bool() { continue; }
        let device = String::from_utf16_lossy(&info.szDevice);
        let number = device.trim_end_matches('\0').chars().rev().take_while(char::is_ascii_digit)
            .collect::<String>().chars().rev().collect::<String>().parse().unwrap_or(0);
        found.push(Display {
            handle, number, rect: info.monitorInfo.rcMonitor,
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        });
    }
    found.sort_by_key(|display| display.number);
    found
}

pub fn list_monitors() -> Vec<MonitorEntry> {
    displays().into_iter().map(|display| MonitorEntry {
        id: display.number,
        label: format!("Monitor {} · {}×{}", display.number, display.rect.right - display.rect.left, display.rect.bottom - display.rect.top),
        primary: display.primary,
    }).collect()
}

/// The selected monitor, or the primary one when none is selected or it is unplugged.
fn target(selected: u32) -> WinResult<Primary> {
    unsafe {
        let chosen = if selected == 0 { None } else { displays().into_iter().find(|display| display.number == selected) };
        let monitor = chosen.map(|display| display.handle)
            .unwrap_or_else(|| MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY));
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetMonitorInfoW(monitor, &mut info).ok()?;
        let (mut dpi_x, mut dpi_y) = (96, 96);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y)?;
        Ok(Primary { rect: info.rcMonitor, dpi: dpi_x })
    }
}

fn fullscreen(own: HWND, monitor: RECT) -> WinResult<bool> {
    unsafe {
        let foreground = GetForegroundWindow();
        if foreground.0.is_null() || foreground == own || foreground == GetDesktopWindow()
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
        // Compare the entire primary monitor, not its work area. Maximized windows
        // above the unchanged taskbar therefore do not count as fullscreen.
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

pub fn start(app: AppHandle, shared: Arc<SharedState>, desktop: Arc<Desktop>,
    requests: mpsc::Receiver<Request>) -> std::io::Result<()> {
    std::thread::Builder::new().name("wild-island-desktop".into()).spawn(move || {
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
        let mut battery_at = Instant::now();
        let mut last_window_error = false;
        let mut tick_at = Instant::now();
        loop {
            if Instant::now() >= tick_at {
                let tick = (|| -> WinResult<(bool, bool)> {
                    let current = desktop.sync_primary(&mut layout)?;
                    let covered = fullscreen(desktop.handle(), current.rect)?;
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
                                if let Err(error) = app.emit("island-collapsed", ()) {
                                    eprintln!("No se pudo notificar el modo compacto: {error}");
                                }
                            }
                            match result {
                                Ok(()) => {
                                    shown = visible;
                                    first = false;
                                    if was_strip != layout.strip {
                                        was_strip = layout.strip;
                                        if let Err(error) = app.emit("island-strip", was_strip) {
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
            match requests.recv_timeout(tick_at.saturating_duration_since(Instant::now())) {
                Ok(request) => desktop.request(request, &mut layout, &app, &shared),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    })?;
    Ok(())
}
