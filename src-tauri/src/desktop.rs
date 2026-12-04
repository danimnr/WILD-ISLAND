use std::{mem::size_of, path::PathBuf, sync::{mpsc, Arc, Mutex}, time::{Duration, Instant}};
use serde::Deserialize;
use tauri::{AppHandle, Emitter};
use tokio::sync::oneshot;
use windows::{
    core::{Error as WinError, Result as WinResult},
    Win32::{
        Foundation::{GetLastError, SetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM, ERROR_SUCCESS},
        Graphics::{
            Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
            Gdi::{CreateRectRgn, DeleteObject, GetMonitorInfoW, MonitorFromPoint, SetWindowRgn,
                MONITORINFO, MONITOR_DEFAULTTOPRIMARY},
        },
        System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
        UI::{
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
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
use crate::{appearance::Appearance, state::{Battery, SharedState}};

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum SurfaceMode { Compact, Transition, Expanded }

pub enum Request {
    Mode { mode: SurfaceMode, reply: oneshot::Sender<Result<bool, String>> },
    Appearance { appearance: Appearance, reply: oneshot::Sender<Result<Appearance, String>> },
}

pub struct Desktop {
    hwnd: usize,
    requests: mpsc::Sender<Request>,
    appearance: Mutex<Appearance>,
    appearance_path: PathBuf,
}

struct Layout {
    mode: SurfaceMode,
    fullscreen: bool,
    primary: Option<Primary>,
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
        let (requests, receiver) = mpsc::channel();
        Ok((Self { hwnd, requests, appearance: Mutex::new(appearance), appearance_path }, receiver))
    }

    fn handle(&self) -> HWND { HWND(self.hwnd as *mut std::ffi::c_void) }

    pub fn appearance(&self) -> Appearance {
        *self.appearance.lock().unwrap_or_else(|e| e.into_inner())
    }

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

    // All HWND mutations run on the desktop worker. No shared lock is held while
    // Windows synchronously delivers messages to the window's owning UI thread.
    fn place(&self, primary: Primary, layout: &Layout) -> WinResult<()> {
        let width = ((600 * primary.dpi + 48) / 96) as i32;
        let height = ((260 * primary.dpi + 48) / 96) as i32;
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
        self.clip(primary, layout.mode, self.appearance())
    }

    fn sync_primary(&self, layout: &mut Layout) -> WinResult<Primary> {
        let current = primary()?;
        if layout.primary != Some(current) {
            self.place(current, layout)?;
            layout.primary = Some(current);
        }
        Ok(current)
    }

    fn clip(&self, primary: Primary, mode: SurfaceMode, appearance: Appearance) -> WinResult<()> {
        let (width, height) = match mode {
            SurfaceMode::Compact => (appearance.width, appearance.height + 12),
            SurfaceMode::Transition => (appearance.width.max(420), 250),
            SurfaceMode::Expanded => (420, 250),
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

    fn visible(&self, visible: bool, primary: Primary, layout: &mut Layout) -> WinResult<()> {
        if !visible {
            layout.fullscreen = true;
            layout.mode = SurfaceMode::Compact;
            unsafe { let _ = ShowWindow(self.handle(), SW_HIDE); }
            self.clip(primary, SurfaceMode::Compact, self.appearance())?;
        } else {
            // Fullscreen restoration always starts compact, never at a stale
            // hover size queued before the island was hidden.
            self.clip(primary, layout.mode, self.appearance())?;
            unsafe {
                SetWindowPos(self.handle(), HWND_TOPMOST, 0, 0, 0, 0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
            }
            layout.fullscreen = false;
        }
        Ok(())
    }

    fn request(&self, request: Request, layout: &mut Layout, app: &AppHandle, shared: &SharedState) {
        match request {
            Request::Mode { mode, reply } => {
                let result = if layout.fullscreen && mode != SurfaceMode::Compact {
                    Ok(false)
                } else {
                    self.sync_primary(layout).and_then(|current| self.clip(current, mode, self.appearance()))
                        .map(|()| { layout.mode = mode; true })
                        .map_err(|error| format!("No se pudo cambiar la región de la isla: {error}"))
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
        if layout.mode != SurfaceMode::Expanded {
            self.clip(current, layout.mode, appearance)
                .map_err(|error| format!("No se pudo ajustar la región de la isla: {error}"))?;
        }
        if let Err(error) = appearance.save(&self.appearance_path) {
            let mut message = format!("No se pudo guardar el tamaño de la isla: {error}");
            if layout.mode != SurfaceMode::Expanded {
                if let Err(restore) = self.clip(current, layout.mode, previous) {
                    message.push_str(&format!(" No se pudo restaurar la región anterior: {restore}"));
                }
            }
            return Err(message);
        }
        *self.appearance.lock().unwrap_or_else(|e| e.into_inner()) = appearance;
        Ok(appearance)
    }
}

fn primary() -> WinResult<Primary> {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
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
        let mut layout = Layout { mode: SurfaceMode::Compact, fullscreen: false, primary: None };
        let mut shown = false;
        let mut first = true;
        let mut battery_at = Instant::now();
        let mut last_window_error = false;
        let mut tick_at = Instant::now();
        loop {
            if Instant::now() >= tick_at {
                let tick = (|| -> WinResult<bool> {
                    let current = desktop.sync_primary(&mut layout)?;
                    Ok(!fullscreen(desktop.handle(), current.rect)?)
                })();
                match tick {
                    Ok(visible) => {
                        last_window_error = false;
                        if first || shown != visible || layout.fullscreen == visible {
                            let current = layout.primary.expect("El monitor se obtiene antes de cambiar la visibilidad");
                            let result = desktop.visible(visible, current, &mut layout);
                            if !visible {
                                if let Err(error) = app.emit("island-collapsed", ()) {
                                    eprintln!("No se pudo notificar el modo compacto: {error}");
                                }
                            }
                            match result {
                                Ok(()) => {
                                    shown = visible;
                                    first = false;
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
