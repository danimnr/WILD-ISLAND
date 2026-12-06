//! Herramientas de captura: pantalla (GDI → PNG + portapapeles), recorte de Windows,
//! grabación con Xbox Game Bar, ocultar la isla en capturas y selector de color nativo
//! (alternativa cuando `EyeDropper` de WebView2 no funciona).
use std::{
    error::Error,
    ffi::c_void,
    fs,
    io::Write,
    mem::size_of,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    sync::{mpsc, Mutex},
    thread,
    time::{Duration, Instant},
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow, WindowEvent};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{GlobalFree, COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM},
        Graphics::{
            Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED},
            Gdi::{
                BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC,
                GetMonitorInfoW, MonitorFromPoint, ReleaseDC, SelectObject, BITMAPINFO,
                BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HDC, HGDIOBJ,
                MONITORINFO, MONITOR_DEFAULTTOPRIMARY, SRCCOPY,
            },
        },
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData},
            LibraryLoader::GetModuleHandleW,
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
            SystemInformation::GetLocalTime,
        },
        UI::{
            HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2},
            Input::KeyboardAndMouse::{
                SendInput, SetFocus, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
                VIRTUAL_KEY, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RETURN,
            },
            Shell::ShellExecuteW,
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClassNameW,
                GetCursorPos, GetForegroundWindow, GetMessageW, GetWindow, GetWindowLongPtrW,
                GetWindowLongW, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
                IsIconic, IsWindowVisible, KillTimer, LoadCursorW, PostMessageW,
                PostQuitMessage, RegisterClassW, SetCursor, SetForegroundWindow, SetLayeredWindowAttributes,
                SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW, TranslateMessage, CREATESTRUCTW,
                GWLP_USERDATA, GWL_EXSTYLE, GW_HWNDNEXT, HMENU, IDC_CROSS, LWA_ALPHA, MSG,
                SW_SHOWNORMAL, WA_INACTIVE, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_ACTIVATE,
                WM_CLOSE, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_NCCREATE, WM_NCDESTROY,
                WM_RBUTTONDOWN, WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
                WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
            },
        },
    },
};
use crate::{state::SharedState, store};

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const THUMB_MAX_WIDTH: u32 = 256;
const THUMB_MAX_HEIGHT: u32 = 144;
/// Ventana del selector: lado de la cuadrícula ampliada (impar, con el píxel central).
const GRID: i32 = 11;
/// 30 Hz, solo mientras el selector está abierto.
const PICK_INTERVAL_MS: u32 = 33;
/// Seguridad: el selector se cierra solo si nadie lo confirma ni lo cancela.
const PICK_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Default, Deserialize, Serialize)]
pub struct CaptureSettings {
    hidden: bool,
}

struct PickerSession {
    owner: String,
    hwnd: Option<isize>,
    cancelled: bool,
}

pub struct CaptureState {
    /// Última captura guardada (para «Abrir carpeta»).
    last: Mutex<Option<PathBuf>>,
    /// Reserva global del selector, incluida su preparación antes de crear el HWND.
    picker: Mutex<Option<PickerSession>>,
    settings: Mutex<CaptureSettings>,
    settings_path: PathBuf,
}

pub fn init(app: &AppHandle, _shared: &std::sync::Arc<SharedState>) -> Result<(), Box<dyn Error>> {
    let settings_path = store::path(app, "capture.json")?;
    let settings = if settings_path.exists() {
        store::load::<CaptureSettings>(&settings_path)?
    } else {
        let legacy: serde_json::Value = store::load(&store::path(app, "prefs.json")?)?;
        let settings = CaptureSettings {
            hidden: legacy.get("tools").and_then(|tools| tools.get("hideIsland")).and_then(|value| value.as_bool()).unwrap_or(false),
        };
        store::save(&settings_path, &settings)?;
        settings
    };
    app.manage(CaptureState { last: Mutex::new(None), picker: Mutex::new(None), settings: Mutex::new(settings), settings_path });
    Ok(())
}

/// Las islas nuevas heredan la exclusión global, incluso antes de cargar su frontend.
pub fn attach_window(window: &WebviewWindow) -> Result<(), String> {
    let app = window.app_handle().clone();
    let state = app.try_state::<CaptureState>().ok_or("El servicio de captura no está disponible.")?;
    apply_capture_hidden(window, lock(&state.settings).hidden)?;
    let owner = window.label().to_string();
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Destroyed) {
            let state = app.state::<CaptureState>();
            let mut picker = lock(&state.picker);
            if let Some(session) = picker.as_mut().filter(|session| session.owner == owner) {
                session.cancelled = true;
                if let Some(hwnd) = session.hwnd {
                    unsafe { let _ = PostMessageW(HWND(hwnd as *mut c_void), WM_CLOSE, WPARAM(0), LPARAM(0)); }
                }
            }
        }
    });
    Ok(())
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn win_error(context: &str, error: windows::core::Error) -> String {
    format!("{context}: {}", error.message().trim())
}

// ───────────────────────────── Captura de pantalla ─────────────────────────────

/// Imagen BGRA de arriba abajo del monitor principal, en píxeles físicos.
pub struct Frame {
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

impl Frame {
    /// RGB del píxel en coordenadas de pantalla; `None` fuera del monitor capturado.
    fn pixel(&self, x: i32, y: i32) -> Option<[u8; 3]> {
        let px = x - self.left;
        let py = y - self.top;
        if px < 0 || py < 0 || px >= self.width as i32 || py >= self.height as i32 {
            return None;
        }
        let i = (py as usize * self.width as usize + px as usize) * 4;
        Some([self.bgra[i + 2], self.bgra[i + 1], self.bgra[i]])
    }
}

struct ScreenDc(HDC);
impl Drop for ScreenDc {
    fn drop(&mut self) { unsafe { ReleaseDC(None, self.0); } }
}
struct MemoryDc(HDC);
impl Drop for MemoryDc {
    fn drop(&mut self) { unsafe { let _ = DeleteDC(self.0); } }
}
struct Bitmap(windows::Win32::Graphics::Gdi::HBITMAP);
impl Drop for Bitmap {
    fn drop(&mut self) { unsafe { let _ = DeleteObject(HGDIOBJ(self.0 .0)); } }
}

/// Captura el monitor principal con GDI. El hilo trabaja con DPI por monitor para recibir
/// píxeles físicos aunque el proceso no lo fuera; se restaura al terminar.
pub fn grab_primary() -> Result<Frame, String> {
    unsafe {
        let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let result = grab_primary_inner();
        if !previous.0.is_null() { SetThreadDpiAwarenessContext(previous); }
        result
    }
}

unsafe fn grab_primary_inner() -> Result<Frame, String> {
    let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !GetMonitorInfoW(monitor, &mut info).as_bool() {
        return Err("Windows no devolvió las dimensiones del monitor principal.".into());
    }
    let area = info.rcMonitor;
    let (width, height) = (area.right - area.left, area.bottom - area.top);
    if width <= 0 || height <= 0 {
        return Err("El monitor principal informa de un tamaño no válido.".into());
    }

    let screen = ScreenDc(GetDC(None));
    if screen.0.is_invalid() {
        return Err("No se pudo acceder a la pantalla para capturarla.".into());
    }
    let memory = MemoryDc(CreateCompatibleDC(screen.0));
    if memory.0.is_invalid() {
        return Err("No se pudo preparar el búfer de captura.".into());
    }
    let header = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width,
        biHeight: -height, // de arriba abajo
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    let info = BITMAPINFO { bmiHeader: header, ..Default::default() };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let bitmap = Bitmap(
        CreateDIBSection(screen.0, &info, DIB_RGB_COLORS, &mut bits, None, 0)
            .map_err(|e| win_error("No se pudo reservar memoria para la captura", e))?,
    );
    if bits.is_null() {
        return Err("No se pudo reservar memoria para la captura.".into());
    }
    let previous = SelectObject(memory.0, HGDIOBJ(bitmap.0 .0));
    // CAPTUREBLT incluye ventanas en capas (la isla es una).
    let blit = BitBlt(memory.0, 0, 0, width, height, screen.0, area.left, area.top, SRCCOPY | CAPTUREBLT);
    let len = width as usize * height as usize * 4;
    let bgra = if blit.is_ok() { std::slice::from_raw_parts(bits as *const u8, len).to_vec() } else { Vec::new() };
    SelectObject(memory.0, previous);
    blit.map_err(|e| win_error("Windows rechazó la copia de pantalla", e))?;
    Ok(Frame { left: area.left, top: area.top, width: width as u32, height: height as u32, bgra })
}

fn bgra_to_rgb(frame: &Frame) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(frame.bgra.len() / 4 * 3);
    for px in frame.bgra.chunks_exact(4) {
        rgb.extend_from_slice(&[px[2], px[1], px[0]]);
    }
    rgb
}

fn encode_png(rgb: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(rgb.len() / 3);
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().map_err(|e| format!("No se pudo codificar la imagen PNG: {e}"))?;
    writer.write_image_data(rgb).map_err(|e| format!("No se pudo codificar la imagen PNG: {e}"))?;
    writer.finish().map_err(|e| format!("No se pudo terminar la imagen PNG: {e}"))?;
    Ok(out)
}

/// Reducción por promedio de área, sin dependencias.
fn thumbnail_rgb(rgb: &[u8], width: u32, height: u32) -> (Vec<u8>, u32, u32) {
    let scale = (THUMB_MAX_WIDTH as f32 / width as f32).min(THUMB_MAX_HEIGHT as f32 / height as f32).min(1.0);
    let tw = ((width as f32 * scale).round() as u32).max(1);
    let th = ((height as f32 * scale).round() as u32).max(1);
    let mut out = Vec::with_capacity((tw * th * 3) as usize);
    for ty in 0..th {
        let y0 = (ty as u64 * height as u64 / th as u64) as u32;
        let y1 = (((ty as u64 + 1) * height as u64 / th as u64) as u32).max(y0 + 1).min(height);
        for tx in 0..tw {
            let x0 = (tx as u64 * width as u64 / tw as u64) as u32;
            let x1 = (((tx as u64 + 1) * width as u64 / tw as u64) as u32).max(x0 + 1).min(width);
            let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
            for y in y0..y1 {
                let row = (y * width) as usize * 3;
                for x in x0..x1 {
                    let i = row + x as usize * 3;
                    r += rgb[i] as u32;
                    g += rgb[i + 1] as u32;
                    b += rgb[i + 2] as u32;
                }
            }
            let n = (y1 - y0) * (x1 - x0);
            out.extend_from_slice(&[(r / n) as u8, (g / n) as u8, (b / n) as u8]);
        }
    }
    (out, tw, th)
}

/// Bloque CF_DIB: BITMAPINFOHEADER + filas de abajo a arriba, 24 bpp (lo aceptan todas las aplicaciones).
fn dib_bytes(frame: &Frame) -> Vec<u8> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let stride = (w * 3 + 3) & !3;
    let header = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        biHeight: h as i32,
        biPlanes: 1,
        biBitCount: 24,
        biCompression: BI_RGB.0,
        biSizeImage: (stride * h) as u32,
        ..Default::default()
    };
    let mut out = Vec::with_capacity(size_of::<BITMAPINFOHEADER>() + stride * h);
    out.extend_from_slice(&header.biSize.to_le_bytes());
    out.extend_from_slice(&header.biWidth.to_le_bytes());
    out.extend_from_slice(&header.biHeight.to_le_bytes());
    out.extend_from_slice(&header.biPlanes.to_le_bytes());
    out.extend_from_slice(&header.biBitCount.to_le_bytes());
    out.extend_from_slice(&header.biCompression.to_le_bytes());
    out.extend_from_slice(&header.biSizeImage.to_le_bytes());
    out.extend_from_slice(&[0u8; 16]); // resoluciones y paletas: 0
    for y in (0..h).rev() {
        let start = out.len();
        for px in frame.bgra[y * w * 4..(y + 1) * w * 4].chunks_exact(4) {
            out.extend_from_slice(&px[..3]);
        }
        out.resize(start + stride, 0);
    }
    out
}

/// Guarda el PNG con marca de tiempo local sin pisar archivos existentes.
fn save_png(directory: &Path, png: &[u8]) -> Result<PathBuf, String> {
    fs::create_dir_all(directory)
        .map_err(|e| format!("No se pudo crear la carpeta «{}»: {e}", directory.display()))?;
    let t = unsafe { GetLocalTime() };
    let stem = format!(
        "Captura {:04}-{:02}-{:02} {:02}-{:02}-{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    );
    for n in 1..=99u32 {
        let name = if n == 1 { format!("{stem}.png") } else { format!("{stem} ({n}).png") };
        let path = directory.join(name);
        match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                if let Err(e) = file.write_all(png).and_then(|_| file.flush()) {
                    drop(file);
                    let _ = fs::remove_file(&path);
                    return Err(format!("No se pudo escribir la captura en «{}»: {e}", path.display()));
                }
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("No se pudo crear «{}»: {e}", path.display())),
        }
    }
    Err("Ya existen demasiadas capturas con la misma hora.".into())
}

fn clipboard_png_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("PNG")) }
}

/// Sustituye el contenido del portapapeles por los formatos dados.
fn set_clipboard(items: Vec<(u32, Vec<u8>)>) -> Result<(), String> {
    unsafe {
        let mut opened = false;
        for _ in 0..20 {
            if OpenClipboard(None).is_ok() { opened = true; break; }
            thread::sleep(Duration::from_millis(15));
        }
        if !opened {
            return Err("El portapapeles está en uso por otra aplicación. Inténtalo de nuevo.".into());
        }
        let result = (|| -> Result<(), String> {
            EmptyClipboard().map_err(|e| win_error("No se pudo vaciar el portapapeles", e))?;
            for (format, bytes) in &items {
                let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len())
                    .map_err(|e| win_error("Sin memoria para el portapapeles", e))?;
                let target = GlobalLock(memory);
                if target.is_null() {
                    let _ = GlobalFree(memory);
                    return Err("No se pudo reservar memoria para el portapapeles.".into());
                }
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), target as *mut u8, bytes.len());
                let _ = GlobalUnlock(memory);
                if let Err(e) = SetClipboardData(*format, windows::Win32::Foundation::HANDLE(memory.0)) {
                    let _ = GlobalFree(memory);
                    return Err(win_error("Windows rechazó el contenido del portapapeles", e));
                }
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}

#[derive(Serialize)]
pub struct CaptureResult {
    path: String,
    folder: String,
    file_name: String,
    width: u32,
    height: u32,
    bytes: u64,
    /// Miniatura PNG como data: URL.
    thumbnail: String,
    clipboard: bool,
    clipboard_error: Option<String>,
}

fn capture_to(directory: &Path, copy_to_clipboard: bool) -> Result<(CaptureResult, PathBuf), String> {
    let frame = grab_primary()?;
    let rgb = bgra_to_rgb(&frame);
    let png = encode_png(&rgb, frame.width, frame.height)?;
    let path = save_png(directory, &png)?;

    let (thumb, tw, th) = thumbnail_rgb(&rgb, frame.width, frame.height);
    drop(rgb);
    let thumbnail = format!("data:image/png;base64,{}", STANDARD.encode(encode_png(&thumb, tw, th)?));

    let (clipboard, clipboard_error) = if copy_to_clipboard {
        match set_clipboard(vec![(CF_DIB, dib_bytes(&frame)), (clipboard_png_format(), png.clone())]) {
            Ok(()) => (true, None),
            Err(e) => (false, Some(e)),
        }
    } else {
        (false, None)
    };

    let result = CaptureResult {
        path: path.display().to_string(),
        folder: directory.display().to_string(),
        file_name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        width: frame.width,
        height: frame.height,
        bytes: png.len() as u64,
        thumbnail,
        clipboard,
        clipboard_error,
    };
    Ok((result, path))
}

/// Captura el monitor principal, la guarda en Imágenes\Wild Island y la copia al portapapeles.
#[tauri::command]
pub async fn capture_screen(app: AppHandle, state: State<'_, CaptureState>) -> Result<CaptureResult, String> {
    let directory = app
        .path()
        .picture_dir()
        .map_err(|_| "No se encontró la carpeta Imágenes de Windows.".to_string())?
        .join("Wild Island");
    let (result, path) = tauri::async_runtime::spawn_blocking(move || capture_to(&directory, true))
        .await
        .map_err(|e| format!("La captura se interrumpió: {e}"))??;
    *lock(&state.last) = Some(path);
    Ok(result)
}

/// Abre el Explorador seleccionando la última captura (o la carpeta si no hay).
#[tauri::command]
pub fn capture_open_folder(app: AppHandle, state: State<'_, CaptureState>) -> Result<(), String> {
    let last = lock(&state.last).clone().filter(|p| p.is_file());
    let mut command = std::process::Command::new("explorer.exe");
    if let Some(path) = last {
        command.raw_arg(format!("/select,\"{}\"", path.display()));
    } else {
        let directory = app
            .path()
            .picture_dir()
            .map_err(|_| "No se encontró la carpeta Imágenes de Windows.".to_string())?
            .join("Wild Island");
        fs::create_dir_all(&directory)
            .map_err(|e| format!("No se pudo crear la carpeta «{}»: {e}", directory.display()))?;
        command.arg(directory);
    }
    command.spawn().map(|_| ()).map_err(|e| format!("No se pudo abrir el Explorador de archivos: {e}"))
}

fn window_hwnd(window: &WebviewWindow) -> Result<HWND, String> {
    let raw = window.hwnd().map_err(|e| format!("No se pudo obtener la ventana de Wild Island: {e}"))?;
    Ok(HWND(raw.0 as usize as *mut c_void))
}

fn apply_capture_hidden(window: &WebviewWindow, hidden: bool) -> Result<(), String> {
    let hwnd = window_hwnd(window)?;
    unsafe { SetWindowDisplayAffinity(hwnd, if hidden { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE }) }.map_err(|e| {
        if hidden {
            format!("No se pudo ocultar la isla en las capturas (requiere Windows 10 versión 2004 o posterior): {}", e.message().trim())
        } else {
            win_error("No se pudo volver a mostrar la isla en las capturas", e)
        }
    })
}

#[tauri::command]
pub fn capture_get_settings(state: State<'_, CaptureState>) -> CaptureSettings {
    CaptureSettings { hidden: lock(&state.settings).hidden }
}

/// Excluye todas las islas actuales y futuras, sin depender de las preferencias de una pantalla.
#[tauri::command]
pub fn capture_hide_island(app: AppHandle, state: State<'_, CaptureState>, hidden: bool) -> Result<(), String> {
    let mut settings = lock(&state.settings);
    let previous = settings.hidden;
    let windows: Vec<_> = app.webview_windows().into_values().filter(|window| window.label().starts_with("island-")).collect();
    let mut applied = Vec::new();
    for window in &windows {
        if let Err(message) = apply_capture_hidden(window, hidden) {
            for window in applied { let _ = apply_capture_hidden(window, previous); }
            return Err(message);
        }
        applied.push(window);
    }
    let next = CaptureSettings { hidden };
    if let Err(error) = store::save(&state.settings_path, &next) {
        for window in applied { let _ = apply_capture_hidden(window, previous); }
        return Err(format!("No se pudo guardar la exclusión de capturas: {error}"));
    }
    *settings = next;
    let _ = app.emit("capture-settings", &*settings);
    Ok(())
}

// ───────────────────────────── Recorte y grabación ─────────────────────────────

/// Lanza el recorte nativo de Windows (URI documentado `ms-screenclip:`).
#[tauri::command]
pub fn snip_start() -> Result<(), String> {
    let result = unsafe { ShellExecuteW(None, w!("open"), w!("ms-screenclip:"), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err("Windows no pudo abrir la herramienta de recorte (ms-screenclip:). Comprueba que «Herramienta Recortes» está instalada.".into())
    }
}

#[derive(Serialize)]
pub struct GameBarOutcome {
    /// Ventana a la que se dio el foco antes de enviar el atajo (Game Bar graba la ventana activa).
    target: Option<String>,
}

unsafe fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    pid
}

unsafe fn window_title(hwnd: HWND) -> String {
    let mut buffer = [0u16; 256];
    let len = GetWindowTextW(hwnd, &mut buffer).max(0) as usize;
    String::from_utf16_lossy(&buffer[..len.min(buffer.len())])
}

/// Primera ventana de aplicación visible por debajo de `own` en el orden Z.
unsafe fn window_below(own: HWND) -> Option<HWND> {
    let own_pid = std::process::id();
    let mut current = own;
    for _ in 0..300 {
        current = GetWindow(current, GW_HWNDNEXT).ok()?;
        if !IsWindowVisible(current).as_bool() || IsIconic(current).as_bool() { continue; }
        if window_pid(current) == own_pid { continue; }
        let ex = GetWindowLongW(current, GWL_EXSTYLE) as u32;
        if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 { continue; }
        if GetWindowTextLengthW(current) == 0 { continue; }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(current, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, size_of::<u32>() as u32).is_ok()
            && cloaked != 0
        {
            continue;
        }
        let mut class = [0u16; 64];
        let len = GetClassNameW(current, &mut class).max(0) as usize;
        let class = String::from_utf16_lossy(&class[..len.min(class.len())]);
        if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") { continue; }
        return Some(current);
    }
    None
}

fn key(code: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: code,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn game_bar_toggle(own: HWND) -> Result<GameBarOutcome, String> {
    unsafe {
        let mut target = None;
        let foreground = GetForegroundWindow();
        if foreground.0.is_null() || window_pid(foreground) == std::process::id() {
            // Game Bar graba la ventana activa: no puede ser la propia isla.
            let below = window_below(own).ok_or(
                "No hay ninguna ventana de aplicación que grabar: Game Bar graba la ventana activa, no el escritorio.",
            )?;
            let title = window_title(below);
            let _ = SetForegroundWindow(below);
            let deadline = Instant::now() + Duration::from_millis(600);
            while GetForegroundWindow() != below {
                if Instant::now() >= deadline {
                    return Err(format!("Windows no permitió pasar el foco a «{title}». Haz clic en la ventana que quieres grabar y vuelve a intentarlo."));
                }
                thread::sleep(Duration::from_millis(20));
            }
            thread::sleep(Duration::from_millis(80));
            target = Some(title);
        }
        let inputs = [
            key(VK_LWIN, false),
            key(VK_MENU, false),
            key(VIRTUAL_KEY(0x52), false), // R
            key(VIRTUAL_KEY(0x52), true),
            key(VK_MENU, true),
            key(VK_LWIN, true),
        ];
        let sent = SendInput(&inputs, size_of::<INPUT>() as i32);
        if sent as usize != inputs.len() {
            return Err("Windows bloqueó el envío del atajo Win+Alt+R (la ventana activa se ejecuta con más privilegios).".into());
        }
        Ok(GameBarOutcome { target })
    }
}

/// Envía Win+Alt+R (iniciar/detener grabación de Xbox Game Bar). No se puede leer su estado.
#[tauri::command]
pub async fn gamebar_toggle_record(window: WebviewWindow) -> Result<GameBarOutcome, String> {
    let own = window_hwnd(&window)?.0 as usize;
    tauri::async_runtime::spawn_blocking(move || game_bar_toggle(HWND(own as *mut c_void)))
        .await
        .map_err(|e| format!("El envío del atajo se interrumpió: {e}"))?
}

// ───────────────────────────── Portapapeles de texto ─────────────────────────────

#[tauri::command]
pub async fn copy_text(text: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let bytes: Vec<u8> = text.encode_utf16().chain(Some(0)).flat_map(|unit| unit.to_le_bytes()).collect();
        set_clipboard(vec![(CF_UNICODETEXT, bytes)])
    })
    .await
    .map_err(|e| format!("La copia se interrumpió: {e}"))?
}

// ───────────────────────────── Selector de color nativo ─────────────────────────────

#[derive(Serialize, Clone)]
struct PickSample {
    x: i32,
    y: i32,
    hex: Option<String>,
    /// 11×11 píxeles alrededor del cursor, `rrggbb` consecutivos por filas.
    grid: String,
}

#[derive(Serialize, Clone)]
struct PickEnd {
    /// `None` si se canceló.
    hex: Option<String>,
}

fn hex(rgb: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2])
}

fn sample(frame: &Frame, x: i32, y: i32) -> PickSample {
    let half = GRID / 2;
    let mut grid = String::with_capacity((GRID * GRID * 6) as usize);
    for dy in -half..=half {
        for dx in -half..=half {
            let rgb = frame.pixel(x + dx, y + dy).unwrap_or([0, 0, 0]);
            grid.push_str(&format!("{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]));
        }
    }
    PickSample { x, y, hex: frame.pixel(x, y).map(hex), grid }
}

struct PickerCtx {
    app: AppHandle,
    owner: String,
    frame: Frame,
    deadline: Instant,
    last: Option<(i32, i32)>,
    finished: bool,
}

impl PickerCtx {
    fn finish(&mut self, hwnd: HWND, color: Option<String>) {
        if self.finished { return; }
        self.finished = true;
        let _ = self.app.emit_to(&self.owner, "color-pick-end", PickEnd { hex: color });
        unsafe { let _ = DestroyWindow(hwnd); }
    }
}

unsafe fn cursor() -> Option<(i32, i32)> {
    let mut point = POINT::default();
    GetCursorPos(&mut point).ok()?;
    Some((point.x, point.y))
}

unsafe extern "system" fn picker_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    let ctx = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PickerCtx;
    if ctx.is_null() {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    let picker = &mut *ctx;
    match message {
        WM_TIMER => {
            if Instant::now() >= picker.deadline {
                picker.finish(hwnd, None);
            } else if let Some(position) = cursor() {
                if picker.last != Some(position) {
                    picker.last = Some(position);
                    let _ = picker.app.emit_to(&picker.owner, "color-pick-sample", sample(&picker.frame, position.0, position.1));
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if let Some((x, y)) = cursor() {
                if let Some(rgb) = picker.frame.pixel(x, y) {
                    picker.finish(hwnd, Some(hex(rgb)));
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN | WM_CLOSE => {
            picker.finish(hwnd, None);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let code = wparam.0 as u16;
            if code == VK_ESCAPE.0 {
                picker.finish(hwnd, None);
            } else if code == VK_RETURN.0 {
                let color = cursor().and_then(|(x, y)| picker.frame.pixel(x, y)).map(hex);
                picker.finish(hwnd, color);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            // Si otra ventana toma el foco, el selector no puede quedarse tapando la pantalla.
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                picker.finish(hwnd, None);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if let Ok(cross) = LoadCursorW(None, IDC_CROSS) { SetCursor(cross); }
            LRESULT(1)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, 1);
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ctx));
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

fn run_picker(app: &AppHandle, owner: String, frame: Frame, ready: mpsc::Sender<Result<(), String>>) {
    if lock(&app.state::<CaptureState>().picker).as_ref().is_none_or(|session| session.cancelled) {
        let _ = ready.send(Err("El selector de color se canceló.".into()));
        return;
    }
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let (left, top, width, height) = (frame.left, frame.top, frame.width as i32, frame.height as i32);
        let instance = match GetModuleHandleW(None) {
            Ok(module) => windows::Win32::Foundation::HINSTANCE(module.0),
            Err(e) => { let _ = ready.send(Err(win_error("No se pudo preparar el selector de color", e))); return; }
        };
        let class = WNDCLASSW {
            lpfnWndProc: Some(picker_proc),
            hInstance: instance,
            lpszClassName: w!("WildIslandColorPicker"),
            ..Default::default()
        };
        RegisterClassW(&class); // 0 si ya estaba registrada: CreateWindowExW lo confirma

        let ctx = Box::into_raw(Box::new(PickerCtx {
            app: app.clone(),
            owner,
            frame,
            deadline: Instant::now() + PICK_TIMEOUT,
            last: None,
            finished: false,
        }));
        // Capa casi transparente: absorbe el clic para que no llegue a la aplicación de debajo.
        let created = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            w!("WildIslandColorPicker"),
            w!("Selector de color"),
            WS_POPUP | WS_VISIBLE,
            left, top, width, height,
            None,
            HMENU::default(),
            instance,
            Some(ctx as *const c_void),
        );
        let hwnd = match created {
            Ok(hwnd) => hwnd,
            Err(e) => {
                drop(Box::from_raw(ctx));
                let _ = ready.send(Err(win_error("No se pudo abrir el selector de color", e)));
                return;
            }
        };
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(hwnd);
        SetTimer(hwnd, 1, PICK_INTERVAL_MS, None);
        {
            let state = app.state::<CaptureState>();
            let mut picker = lock(&state.picker);
            if let Some(session) = picker.as_mut() {
                session.hwnd = Some(hwnd.0 as isize);
                if session.cancelled { let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)); }
            }
        }
        let _ = ready.send(Ok(()));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Congela el monitor principal y abre una capa que sigue el cursor a 30 Hz hasta confirmar
/// (clic o Intro) o cancelar (Esc o clic derecho). Eventos: `color-pick-sample` y `color-pick-end`.
#[tauri::command]
pub async fn color_pick_start(app: AppHandle, window: WebviewWindow, state: State<'_, CaptureState>) -> Result<(), String> {
    let owner = window.label().to_string();
    {
        let mut picker = lock(&state.picker);
        if picker.is_some() {
            return Err("Ya hay un selector de color activo.".into());
        }
        *picker = Some(PickerSession { owner: owner.clone(), hwnd: None, cancelled: false });
    }
    let frame = match tauri::async_runtime::spawn_blocking(grab_primary).await {
        Ok(Ok(frame)) => frame,
        outcome => {
            lock(&state.picker).take();
            return Err(match outcome {
                Ok(Err(message)) => message,
                Err(error) => format!("La captura se interrumpió: {error}"),
                Ok(Ok(_)) => unreachable!(),
            });
        }
    };
    let (tx, rx) = mpsc::channel();
    if let Err(error) = thread::Builder::new().name("color-picker".into()).spawn(move || {
        run_picker(&app, owner, frame, tx);
        lock(&app.state::<CaptureState>().picker).take();
    }) {
        lock(&state.picker).take();
        return Err(format!("No se pudo iniciar el selector de color: {error}"));
    }
    let result = tauri::async_runtime::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(3)))
        .await
        .map_err(|e| format!("El selector de color se interrumpió: {e}"))
        .and_then(|result| result.map_err(|_| "El selector de color no respondió.".to_string()))
        .and_then(|result| result);
    if result.is_err() { cancel_picker(&state, window.label()); }
    result
}

#[tauri::command]
pub fn color_pick_cancel(window: WebviewWindow, state: State<'_, CaptureState>) {
    cancel_picker(&state, window.label());
}

fn cancel_picker(state: &CaptureState, owner: &str) {
    let mut picker = lock(&state.picker);
    if let Some(session) = picker.as_mut().filter(|session| session.owner == owner) {
        session.cancelled = true;
        if let Some(hwnd) = session.hwnd {
            unsafe { let _ = PostMessageW(HWND(hwnd as *mut c_void), WM_CLOSE, WPARAM(0), LPARAM(0)); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: u32, height: u32, fill: impl Fn(u32, u32) -> [u8; 3]) -> Frame {
        let mut bgra = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let [r, g, b] = fill(x, y);
                bgra.extend_from_slice(&[b, g, r, 0]);
            }
        }
        Frame { left: 0, top: 0, width, height, bgra }
    }

    #[test]
    fn dib_is_bottom_up_bgr_padded() {
        let f = frame(3, 2, |x, y| [x as u8 + 1, y as u8 * 10, 99]);
        let dib = dib_bytes(&f);
        let stride = 12; // 3 * 3 = 9 → 12
        assert_eq!(dib.len(), 40 + stride * 2);
        assert_eq!(i32::from_le_bytes(dib[8..12].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(dib[14..16].try_into().unwrap()), 24);
        // La primera fila almacenada es la última de la imagen (y = 1): B, G, R del píxel (0, 1).
        assert_eq!(&dib[40..43], &[99, 10, 1]);
        assert_eq!(&dib[49..52], &[0, 0, 0]);
        // Segunda fila almacenada: y = 0.
        assert_eq!(&dib[52..55], &[99, 0, 1]);
    }

    #[test]
    fn thumbnail_keeps_aspect_and_never_upscales() {
        let rgb = vec![200u8; 1920 * 1080 * 3];
        let (data, w, h) = thumbnail_rgb(&rgb, 1920, 1080);
        assert_eq!((w, h), (256, 144));
        assert_eq!(data.len(), 256 * 144 * 3);
        assert!(data.iter().all(|&v| v == 200));
        let (_, w, h) = thumbnail_rgb(&vec![0u8; 40 * 30 * 3], 40, 30);
        assert_eq!((w, h), (40, 30));
    }

    #[test]
    fn sample_grid_marks_outside_pixels_black_and_centre_exact() {
        let f = frame(20, 20, |x, y| [x as u8, y as u8, 7]);
        let s = sample(&f, 0, 0);
        assert_eq!(s.hex.as_deref(), Some("#000007"));
        assert_eq!(s.grid.len(), (GRID * GRID * 6) as usize);
        assert_eq!(&s.grid[..6], "000000"); // (-5, -5) fuera
        let centre = (GRID * GRID / 2) as usize * 6;
        assert_eq!(&s.grid[centre..centre + 6], "000007");
        assert_eq!(sample(&f, 25, 3).hex, None);
    }

    #[test]
    fn saved_files_never_overwrite() {
        let dir = std::env::temp_dir().join(format!("wi-capture-test-{}", std::process::id()));
        let a = save_png(&dir, b"a").unwrap();
        let b = save_png(&dir, b"b").unwrap();
        assert_ne!(a, b);
        assert_eq!(fs::read(&a).unwrap(), b"a");
        let _ = fs::remove_dir_all(&dir);
    }
}
