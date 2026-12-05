//! Clipboard history. Capture is event driven (AddClipboardFormatListener on a hidden
//! message-only window); there is no polling. Text, links, file lists (CF_HDROP) and image
//! thumbnails are kept. Content flagged by the source application as excluded from history
//! (password managers) is never read or stored.
//!
//! Persistence: `clipboard.json` (metadata + text, local only) and `clipboard/<hash>.png`
//! (thumbnails <= 320 px; the full image is never kept).
use std::{
    fs,
    path::PathBuf,
    sync::{atomic::{AtomicIsize, Ordering}, mpsc, Arc, Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        System::{
            DataExchange::{
                AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardOwner,
                IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
            },
            LibraryLoader::GetModuleHandleW,
            Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE},
        },
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW, TranslateMessage, HMENU,
            HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLIPBOARDUPDATE, WNDCLASSW,
        },
    },
};
use crate::{state::SharedState, store};

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;

const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_FILES: usize = 500;
const MAX_DIB_BYTES: usize = 192 * 1024 * 1024;
const THUMB_MAX: u32 = 320;
const PREVIEW_CHARS: usize = 400;
const DEFAULT_LIMIT: usize = 50;
const MIN_LIMIT: usize = 5;
const MAX_LIMIT: usize = 500;
const OPEN_ATTEMPTS: u32 = 12;
const OPEN_RETRY: Duration = Duration::from_millis(15);

// ---------------------------------------------------------------------------------------------
// Pure history model (no Windows APIs): dedupe, cap, pin ordering, search, link detection.
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind { Text, Link, Image, Files }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Filter { All, Text, Link, Image, Files }

impl Filter {
    fn accepts(self, kind: Kind) -> bool {
        matches!((self, kind),
            (Filter::All, _) | (Filter::Text, Kind::Text) | (Filter::Link, Kind::Link)
            | (Filter::Image, Kind::Image) | (Filter::Files, Kind::Files))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ImageInfo {
    width: u32,
    height: u32,
    source_width: u32,
    source_height: u32,
    file: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Entry {
    id: u64,
    kind: Kind,
    hash: u64,
    /// Unix ms of the last capture / copy-back.
    time: u64,
    #[serde(default)]
    pinned: bool,
    /// Unix ms when pinned (pinned entries show the most recently pinned first).
    #[serde(default)]
    pinned_at: u64,
    #[serde(default)]
    text: String,
    /// Text or file list was cut to the size limit.
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    image: Option<ImageInfo>,
}

#[derive(Debug, Serialize, Deserialize)]
struct History {
    limit: usize,
    paused: bool,
    next_id: u64,
    /// Most recently captured / bumped first. Pinned order is derived (see `view`).
    entries: Vec<Entry>,
}

impl Default for History {
    fn default() -> Self { Self { limit: DEFAULT_LIMIT, paused: false, next_id: 1, entries: Vec::new() } }
}

impl History {
    /// Repair a loaded file: sane limit, ids, cap.
    fn sanitize(&mut self) -> Vec<Entry> {
        self.limit = self.limit.clamp(MIN_LIMIT, MAX_LIMIT);
        let highest = self.entries.iter().map(|e| e.id).max().unwrap_or(0);
        self.next_id = self.next_id.max(highest + 1);
        self.enforce_limit()
    }

    fn position(&self, id: u64) -> Option<usize> { self.entries.iter().position(|e| e.id == id) }

    fn get(&self, id: u64) -> Option<&Entry> { self.entries.iter().find(|e| e.id == id) }

    /// Same content already stored: move it to the front (also when pinned) and refresh its time.
    fn bump_hash(&mut self, hash: u64, now: u64) -> bool {
        let Some(index) = self.entries.iter().position(|e| e.hash == hash) else { return false };
        let mut entry = self.entries.remove(index);
        entry.time = now;
        self.entries.insert(0, entry);
        true
    }

    fn bump_id(&mut self, id: u64, now: u64) -> bool {
        let Some(index) = self.position(id) else { return false };
        let mut entry = self.entries.remove(index);
        entry.time = now;
        self.entries.insert(0, entry);
        true
    }

    /// Insert a new entry at the front; returns the entries evicted by the cap.
    fn add(&mut self, mut entry: Entry, now: u64) -> Vec<Entry> {
        entry.id = self.next_id;
        entry.time = now;
        self.next_id += 1;
        self.entries.insert(0, entry);
        self.enforce_limit()
    }

    /// Only non-pinned entries count against the limit; the oldest are evicted.
    fn enforce_limit(&mut self) -> Vec<Entry> {
        let mut removed = Vec::new();
        while self.entries.iter().filter(|e| !e.pinned).count() > self.limit {
            let Some(index) = self.entries.iter().rposition(|e| !e.pinned) else { break };
            removed.push(self.entries.remove(index));
        }
        removed
    }

    fn set_pinned(&mut self, id: u64, pinned: bool, now: u64) -> bool {
        let Some(index) = self.position(id) else { return false };
        let entry = &mut self.entries[index];
        if entry.pinned == pinned { return false; }
        entry.pinned = pinned;
        entry.pinned_at = if pinned { now } else { 0 };
        true
    }

    fn remove(&mut self, id: u64) -> Option<Entry> {
        let index = self.position(id)?;
        Some(self.entries.remove(index))
    }

    /// Removes everything that is not pinned.
    fn clear(&mut self) -> Vec<Entry> {
        let (pinned, removed): (Vec<Entry>, Vec<Entry>) = std::mem::take(&mut self.entries).into_iter().partition(|e| e.pinned);
        self.entries = pinned;
        removed
    }

    fn set_limit(&mut self, limit: usize) -> Vec<Entry> {
        self.limit = limit.clamp(MIN_LIMIT, MAX_LIMIT);
        self.enforce_limit()
    }

    /// Display order: pinned first (latest pinned on top), then by recency; filtered and searched.
    fn view(&self, filter: Filter, query: &str) -> Vec<&Entry> {
        let needle = query.trim().to_lowercase();
        let mut shown: Vec<&Entry> = self.entries.iter()
            .filter(|e| filter.accepts(e.kind) && (needle.is_empty() || matches_query(e, &needle)))
            .collect();
        // Stable: unpinned keep recency order; ties among pins keep recency order.
        shown.sort_by(|a, b| b.pinned.cmp(&a.pinned).then_with(|| if a.pinned && b.pinned { b.pinned_at.cmp(&a.pinned_at) } else { std::cmp::Ordering::Equal }));
        shown
    }
}

fn matches_query(entry: &Entry, needle: &str) -> bool {
    match entry.kind {
        Kind::Text | Kind::Link => entry.text.to_lowercase().contains(needle),
        Kind::Files => entry.files.iter().any(|f| f.to_lowercase().contains(needle)),
        Kind::Image => false,
    }
}

/// Whole text is a single http/https URL (no whitespace, valid-looking host).
pub fn is_link(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || t.len() > 2048 || t.chars().any(|c| c.is_whitespace() || c.is_control()) { return false; }
    let rest = strip_prefix_ci(t, "https://").or_else(|| strip_prefix_ci(t, "http://"));
    let Some(rest) = rest else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    if let Some(v6) = host.strip_prefix('[') { return v6.contains(']'); }
    let name = host.split(':').next().unwrap_or("");
    let mut chars = name.chars();
    chars.next().is_some_and(char::is_alphanumeric)
        && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &text[prefix.len()..])
}

/// Cut at `max` bytes on a char boundary. Returns whether something was removed.
fn truncate_text(text: &mut String, max: usize) -> bool {
    if text.len() <= max { return false; }
    let mut end = max;
    while !text.is_char_boundary(end) { end -= 1; }
    text.truncate(end);
    true
}

struct Fnv(u64);
impl Fnv {
    fn new(tag: u8) -> Self { let mut h = Self(0xcbf2_9ce4_8422_2325); h.write(&[tag]); h }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes { self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3); }
    }
}

fn hash_text(kind: Kind, text: &str) -> u64 {
    let mut h = Fnv::new(kind as u8);
    h.write(text.as_bytes());
    h.0
}

fn hash_files(paths: &[String]) -> u64 {
    let mut h = Fnv::new(Kind::Files as u8);
    for path in paths { h.write(path.as_bytes()); h.write(&[0]); }
    h.0
}

fn hash_image(dib: &[u8]) -> u64 {
    let mut h = Fnv::new(Kind::Image as u8);
    h.write(dib);
    h.0
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

// ---------------------------------------------------------------------------------------------
// DTOs
// ---------------------------------------------------------------------------------------------

#[derive(Serialize)]
pub struct FileInfo { name: String, dir: String }

#[derive(Serialize)]
pub struct ImageSize { width: u32, height: u32 }

#[derive(Serialize)]
pub struct Item {
    id: u64,
    kind: Kind,
    pinned: bool,
    time: u64,
    preview: String,
    lines: usize,
    truncated: bool,
    files: Vec<FileInfo>,
    file_count: usize,
    image: Option<ImageSize>,
}

#[derive(Serialize)]
pub struct Listing { items: Vec<Item>, total: usize, pinned: usize, limit: usize, paused: bool }

#[derive(Serialize)]
pub struct Settings { limit: usize, paused: bool, max_text_kb: usize }

#[derive(Clone, Serialize)]
struct Changed { total: usize, paused: bool, limit: usize }

fn split_path(path: &str) -> FileInfo {
    let trimmed = path.trim_end_matches(['\\', '/']);
    match trimmed.rfind(['\\', '/']) {
        Some(index) => FileInfo { name: trimmed[index + 1..].to_string(), dir: trimmed[..index].to_string() },
        None => FileInfo { name: trimmed.to_string(), dir: String::new() },
    }
}

fn to_item(entry: &Entry) -> Item {
    let text_based = matches!(entry.kind, Kind::Text | Kind::Link);
    Item {
        id: entry.id,
        kind: entry.kind,
        pinned: entry.pinned,
        time: entry.time,
        preview: if text_based { entry.text.chars().take(PREVIEW_CHARS).collect() } else { String::new() },
        lines: if text_based { entry.text.lines().count().max(1) } else { 0 },
        truncated: entry.truncated,
        files: entry.files.iter().take(3).map(|p| split_path(p)).collect(),
        file_count: entry.files.len(),
        image: entry.image.as_ref().map(|i| ImageSize { width: i.source_width, height: i.source_height }),
    }
}

// ---------------------------------------------------------------------------------------------
// Image helpers: DIB -> PNG thumbnail, PNG -> DIBV5, CF_HDROP parsing/building.
// ---------------------------------------------------------------------------------------------

struct Dib {
    width: usize,
    rows: usize,
    top_down: bool,
    bpp: usize,
    offset: usize,
    stride: usize,
    has_alpha: bool,
}

fn le32(d: &[u8], at: usize) -> Option<u32> { Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?)) }
fn le16(d: &[u8], at: usize) -> Option<u16> { Some(u16::from_le_bytes(d.get(at..at + 2)?.try_into().ok()?)) }

fn parse_dib(d: &[u8]) -> Result<Dib, String> {
    const UNSUPPORTED: &str = "Formato de imagen del portapapeles no compatible.";
    let bad = || "Imagen del portapapeles dañada.".to_string();
    let size = le32(d, 0).ok_or_else(bad)? as usize;
    if size < 40 { return Err(UNSUPPORTED.into()); }
    let width = le32(d, 4).ok_or_else(bad)? as i32;
    let height = le32(d, 8).ok_or_else(bad)? as i32;
    let bpp = le16(d, 14).ok_or_else(bad)? as usize;
    let compression = le32(d, 16).ok_or_else(bad)?;
    let clr_used = le32(d, 32).ok_or_else(bad)? as usize;
    if width <= 0 || height == 0 || width > 65_536 || height.unsigned_abs() > 65_536 { return Err(bad()); }
    if bpp != 24 && bpp != 32 { return Err(UNSUPPORTED.into()); }
    let mut offset = size + clr_used.min(256) * 4;
    match compression {
        0 => {}
        3 if bpp == 32 => {
            let (r, g, b) = (le32(d, 40).ok_or_else(bad)?, le32(d, 44).ok_or_else(bad)?, le32(d, 48).ok_or_else(bad)?);
            if (r, g, b) != (0x00FF_0000, 0x0000_FF00, 0x0000_00FF) { return Err(UNSUPPORTED.into()); }
            if size == 40 { offset += 12; }
        }
        _ => return Err(UNSUPPORTED.into()),
    }
    let width = width as usize;
    let rows = height.unsigned_abs() as usize;
    let stride = (width * bpp).div_ceil(32) * 4;
    if d.len() < offset + stride * rows { return Err(bad()); }
    let alpha_mask = if size >= 108 && bpp == 32 { le32(d, 52).unwrap_or(0) } else { 0 };
    let has_alpha = alpha_mask == 0xFF00_0000
        && (0..rows).any(|y| (0..width).any(|x| d[offset + y * stride + x * 4 + 3] != 0));
    Ok(Dib { width, rows, top_down: height < 0, bpp, offset, stride, has_alpha })
}

struct Thumbnail { png: Vec<u8>, width: u32, height: u32, source_width: u32, source_height: u32 }

/// Box-filter downscale of a 24/32-bit DIB to at most 320x320, encoded as PNG.
fn make_thumbnail(dib: &[u8]) -> Result<Thumbnail, String> {
    let info = parse_dib(dib)?;
    let (w, h) = (info.width, info.rows);
    let scale = (f64::from(THUMB_MAX) / w as f64).min(f64::from(THUMB_MAX) / h as f64).min(1.0);
    let dw = ((w as f64 * scale).round() as usize).max(1);
    let dh = ((h as f64 * scale).round() as usize).max(1);
    let step = info.bpp / 8;
    let mut rgba = vec![0u8; dw * dh * 4];
    let mut translucent = false;
    for dy in 0..dh {
        let sy0 = dy * h / dh;
        let sy1 = ((dy + 1) * h / dh).max(sy0 + 1).min(h);
        for dx in 0..dw {
            let sx0 = dx * w / dw;
            let sx1 = ((dx + 1) * w / dw).max(sx0 + 1).min(w);
            let (mut r, mut g, mut b, mut a, mut n) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for sy in sy0..sy1 {
                let row = if info.top_down { sy } else { h - 1 - sy };
                let base = info.offset + row * info.stride;
                for sx in sx0..sx1 {
                    let p = base + sx * step;
                    let alpha = if info.has_alpha { u64::from(dib[p + 3]) } else { 255 };
                    b += u64::from(dib[p]) * alpha;
                    g += u64::from(dib[p + 1]) * alpha;
                    r += u64::from(dib[p + 2]) * alpha;
                    a += alpha;
                    n += 1;
                }
            }
            let out = (dy * dw + dx) * 4;
            if a > 0 {
                rgba[out] = (r / a) as u8;
                rgba[out + 1] = (g / a) as u8;
                rgba[out + 2] = (b / a) as u8;
            }
            let alpha = (a / n) as u8;
            rgba[out + 3] = alpha;
            translucent |= alpha != 255;
        }
    }
    let png = encode_png(&rgba, dw as u32, dh as u32, translucent)?;
    Ok(Thumbnail { png, width: dw as u32, height: dh as u32, source_width: w as u32, source_height: h as u32 })
}

fn encode_png(rgba: &[u8], width: u32, height: u32, with_alpha: bool) -> Result<Vec<u8>, String> {
    let failed = |e: png::EncodingError| format!("No se pudo crear la miniatura de la imagen: {e}");
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer;
        if with_alpha {
            encoder.set_color(png::ColorType::Rgba);
            writer = encoder.write_header().map_err(failed)?;
            writer.write_image_data(rgba).map_err(failed)?;
        } else {
            encoder.set_color(png::ColorType::Rgb);
            let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
            writer = encoder.write_header().map_err(failed)?;
            writer.write_image_data(&rgb).map_err(failed)?;
        }
        writer.finish().map_err(failed)?;
    }
    Ok(out)
}

/// PNG written by `encode_png` -> BITMAPV5HEADER + bottom-up BGRA pixels.
fn png_to_dibv5(png_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let failed = |e: png::DecodingError| format!("No se pudo leer la miniatura guardada: {e}");
    let mut reader = png::Decoder::new(std::io::Cursor::new(png_bytes)).read_info().map_err(failed)?;
    let (color, depth, width, height) = {
        let info = reader.info();
        (info.color_type, info.bit_depth, info.width as usize, info.height as usize)
    };
    let channels = match (color, depth) {
        (png::ColorType::Rgb, png::BitDepth::Eight) => 3,
        (png::ColorType::Rgba, png::BitDepth::Eight) => 4,
        _ => return Err("La miniatura guardada tiene un formato inesperado.".into()),
    };
    let mut pixels = vec![0u8; width * height * channels];
    reader.next_frame(&mut pixels).map_err(failed)?;
    let image_size = width * height * 4;
    let mut out = vec![0u8; 124 + image_size];
    let put32 = |out: &mut Vec<u8>, at: usize, v: u32| out[at..at + 4].copy_from_slice(&v.to_le_bytes());
    put32(&mut out, 0, 124);
    put32(&mut out, 4, width as u32);
    put32(&mut out, 8, height as u32);
    out[12..14].copy_from_slice(&1u16.to_le_bytes());
    out[14..16].copy_from_slice(&32u16.to_le_bytes());
    put32(&mut out, 16, 3); // BI_BITFIELDS
    put32(&mut out, 20, image_size as u32);
    put32(&mut out, 40, 0x00FF_0000);
    put32(&mut out, 44, 0x0000_FF00);
    put32(&mut out, 48, 0x0000_00FF);
    put32(&mut out, 52, 0xFF00_0000);
    put32(&mut out, 56, 0x7352_4742); // LCS_sRGB
    put32(&mut out, 108, 4); // LCS_GM_IMAGES
    for y in 0..height {
        let target = 124 + (height - 1 - y) * width * 4;
        for x in 0..width {
            let s = (y * width + x) * channels;
            let t = target + x * 4;
            out[t] = pixels[s + 2];
            out[t + 1] = pixels[s + 1];
            out[t + 2] = pixels[s];
            out[t + 3] = if channels == 4 { pixels[s + 3] } else { 255 };
        }
    }
    Ok(out)
}

/// DROPFILES payload (wide) -> paths.
fn parse_hdrop(bytes: &[u8]) -> Vec<String> {
    let (Some(start), Some(wide)) = (le32(bytes, 0), le32(bytes, 16)) else { return Vec::new() };
    let start = start as usize;
    let Some(list) = bytes.get(start..) else { return Vec::new() };
    let mut paths = Vec::new();
    if wide != 0 {
        let units: Vec<u16> = list.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        for part in units.split(|&u| u == 0) {
            if part.is_empty() { break; }
            paths.push(String::from_utf16_lossy(part));
        }
    } else {
        for part in list.split(|&b| b == 0) {
            if part.is_empty() { break; }
            paths.push(String::from_utf8_lossy(part).into_owned());
        }
    }
    paths
}

fn build_hdrop(paths: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&20u32.to_le_bytes()); // pFiles
    out.extend_from_slice(&[0u8; 12]); // pt.x, pt.y, fNC
    out.extend_from_slice(&1u32.to_le_bytes()); // fWide
    for path in paths {
        for unit in path.encode_utf16() { out.extend_from_slice(&unit.to_le_bytes()); }
        out.extend_from_slice(&[0, 0]);
    }
    out.extend_from_slice(&[0, 0]);
    out
}

// ---------------------------------------------------------------------------------------------
// Service: state, persistence, Win32 capture and write-back.
// ---------------------------------------------------------------------------------------------

struct Formats {
    exclude_monitor: u32,
    viewer_ignore: u32,
    can_include: u32,
    png: u32,
}

struct Inner {
    app: AppHandle,
    shared: Arc<SharedState>,
    path: PathBuf,
    images: PathBuf,
    history: Mutex<History>,
    hwnd: AtomicIsize,
    formats: Formats,
}

pub struct ClipboardState(Arc<Inner>);

static LISTENER: OnceLock<Arc<Inner>> = OnceLock::new();

impl Inner {
    fn hwnd(&self) -> HWND { HWND(self.hwnd.load(Ordering::Acquire) as *mut std::ffi::c_void) }

    fn image_path(&self, file: &str) -> PathBuf { self.images.join(file) }

    fn delete_image(&self, entry: &Entry) {
        if let Some(image) = &entry.image {
            if let Err(error) = fs::remove_file(self.image_path(&image.file)) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    eprintln!("No se pudo borrar la miniatura {}: {error}", image.file);
                }
            }
        }
    }

    /// Run a mutation; when it changed something persist, delete evicted thumbnails and notify the UI.
    fn mutate<R>(&self, change: impl FnOnce(&mut History) -> (R, bool, Vec<Entry>)) -> Result<R, String> {
        let mut history = self.history.lock().unwrap_or_else(|e| e.into_inner());
        let (result, changed, removed) = change(&mut history);
        if !changed { return Ok(result); }
        for entry in &removed {
            // A thumbnail may be shared by a re-captured entry: only delete when no entry still uses it.
            let in_use = entry.image.as_ref().is_some_and(|i| history.entries.iter().any(|e| e.image.as_ref().is_some_and(|o| o.file == i.file)));
            if !in_use { self.delete_image(entry); }
        }
        let saved = store::save(&self.path, &*history)
            .map_err(|e| format!("No se pudo guardar el historial del portapapeles: {e}"));
        let payload = Changed { total: history.entries.len(), paused: history.paused, limit: history.limit };
        if let Err(error) = self.app.emit("clipboard-changed", payload) {
            eprintln!("No se pudo enviar el cambio del portapapeles: {error}");
        }
        saved.map(|_| result)
    }

    fn report(&self, message: String) { self.shared.report(&self.app, message); }

    fn paused(&self) -> bool { self.history.lock().unwrap_or_else(|e| e.into_inner()).paused }
}

struct OpenClipboardGuard;
impl Drop for OpenClipboardGuard {
    fn drop(&mut self) { unsafe { let _ = CloseClipboard(); } }
}

fn open_clipboard(hwnd: HWND) -> Option<OpenClipboardGuard> {
    for attempt in 0..OPEN_ATTEMPTS {
        if unsafe { OpenClipboard(hwnd) }.is_ok() { return Some(OpenClipboardGuard); }
        if attempt + 1 < OPEN_ATTEMPTS { std::thread::sleep(OPEN_RETRY); }
    }
    None
}

/// Run `read` over the locked global memory of a clipboard format (clipboard must be open).
fn with_global<R>(format: u32, read: impl FnOnce(&[u8]) -> R) -> Option<R> {
    unsafe {
        let handle = GetClipboardData(format).ok()?;
        let global = HGLOBAL(handle.0);
        let size = GlobalSize(global);
        let pointer = GlobalLock(global) as *const u8;
        if pointer.is_null() { return None; }
        let result = read(std::slice::from_raw_parts(pointer, size));
        let _ = GlobalUnlock(global);
        Some(result)
    }
}

fn available(format: u32) -> bool { unsafe { IsClipboardFormatAvailable(format) }.is_ok() }

enum Raw {
    Text { text: String, truncated: bool },
    Files { paths: Vec<String>, truncated: bool },
    Dib(Vec<u8>),
}

/// Content that the source flagged as private. Checked before any data is read.
fn excluded(formats: &Formats) -> bool {
    if available(formats.exclude_monitor) || available(formats.viewer_ignore) { return true; }
    available(formats.can_include)
        && with_global(formats.can_include, |b| le32(b, 0) == Some(0)).unwrap_or(false)
}

fn read_text(bytes: &[u8]) -> Option<(String, bool)> {
    let mut units: Vec<u16> = Vec::new();
    let mut cut = false;
    for chunk in bytes.chunks_exact(2) {
        let unit = u16::from_le_bytes([chunk[0], chunk[1]]);
        if unit == 0 { break; }
        if units.len() >= MAX_TEXT_BYTES { cut = true; break; }
        units.push(unit);
    }
    if cut && units.last().is_some_and(|u| (0xD800..0xDC00).contains(u)) { units.pop(); }
    let mut text = String::from_utf16_lossy(&units);
    cut |= truncate_text(&mut text, MAX_TEXT_BYTES);
    Some((text, cut))
}

/// Read the current clipboard. `Ok(None)`: excluded or nothing we keep.
fn read_clipboard(inner: &Inner) -> Result<Option<Raw>, String> {
    let Some(_guard) = open_clipboard(inner.hwnd()) else {
        return Err("otra aplicación mantiene abierto el portapapeles".into());
    };
    if excluded(&inner.formats) { return Ok(None); }
    if available(CF_HDROP) {
        if let Some(mut paths) = with_global(CF_HDROP, parse_hdrop) {
            if !paths.is_empty() {
                let truncated = paths.len() > MAX_FILES;
                paths.truncate(MAX_FILES);
                return Ok(Some(Raw::Files { paths, truncated }));
            }
        }
    }
    if available(CF_UNICODETEXT) {
        if let Some((text, truncated)) = with_global(CF_UNICODETEXT, read_text).flatten() {
            return Ok(Some(Raw::Text { text, truncated }));
        }
    }
    for format in [CF_DIBV5, CF_DIB] {
        if available(format) {
            let dib = with_global(format, |b| (b.len() <= MAX_DIB_BYTES).then(|| b.to_vec())).flatten();
            if let Some(dib) = dib { return Ok(Some(Raw::Dib(dib))); }
        }
    }
    Ok(None)
}

fn blank_entry(kind: Kind, hash: u64) -> Entry {
    Entry { id: 0, kind, hash, time: 0, pinned: false, pinned_at: 0, text: String::new(), truncated: false, files: Vec::new(), image: None }
}

fn store_capture(inner: &Inner, raw: Raw) -> Result<(), String> {
    let now = now_ms();
    let entry = match raw {
        Raw::Text { text, truncated } => {
            if text.trim().is_empty() { return Ok(()); }
            let kind = if is_link(&text) { Kind::Link } else { Kind::Text };
            let mut entry = blank_entry(kind, hash_text(kind, &text));
            entry.text = text;
            entry.truncated = truncated;
            entry
        }
        Raw::Files { paths, truncated } => {
            let mut entry = blank_entry(Kind::Files, hash_files(&paths));
            entry.files = paths;
            entry.truncated = truncated;
            entry
        }
        Raw::Dib(dib) => {
            let hash = hash_image(&dib);
            let known = inner.mutate(|h| { let hit = h.bump_hash(hash, now); (hit, hit, Vec::new()) })?;
            if known { return Ok(()); }
            let thumbnail = make_thumbnail(&dib)?;
            drop(dib);
            let file = format!("{hash:016x}.png");
            fs::create_dir_all(&inner.images).map_err(|e| format!("No se pudo crear la carpeta de miniaturas: {e}"))?;
            fs::write(inner.image_path(&file), &thumbnail.png).map_err(|e| format!("No se pudo guardar la miniatura: {e}"))?;
            let mut entry = blank_entry(Kind::Image, hash);
            entry.image = Some(ImageInfo { width: thumbnail.width, height: thumbnail.height, source_width: thumbnail.source_width, source_height: thumbnail.source_height, file });
            entry
        }
    };
    inner.mutate(|history| {
        if history.bump_hash(entry.hash, now) { return ((), true, Vec::new()); }
        let removed = history.add(entry, now);
        ((), true, removed)
    })
}

fn on_clipboard_update(inner: &Inner) {
    if inner.paused() { return; }
    // Our own write-back (copy from the history) must not be captured again.
    if unsafe { GetClipboardOwner() }.is_ok_and(|owner| owner == inner.hwnd()) { return; }
    match read_clipboard(inner) {
        Ok(Some(raw)) => {
            if let Err(message) = store_capture(inner, raw) { inner.report(message); }
        }
        Ok(None) => {}
        Err(reason) => eprintln!("Portapapeles no leído: {reason}"),
    }
}

unsafe extern "system" fn listener_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_CLIPBOARDUPDATE {
        if let Some(inner) = LISTENER.get() { on_clipboard_update(inner); }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, message, wparam, lparam)
}

/// Create the hidden message-only window and register for clipboard notifications.
unsafe fn create_listener_window() -> Result<HWND, String> {
    let instance = GetModuleHandleW(None).map_err(|e| format!("No se pudo preparar el portapapeles: {e}"))?;
    let class = WNDCLASSW {
        lpfnWndProc: Some(listener_proc),
        hInstance: HINSTANCE(instance.0),
        lpszClassName: w!("WildIslandClipboardListener"),
        ..Default::default()
    };
    RegisterClassW(&class);
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE(0), w!("WildIslandClipboardListener"), w!(""), WINDOW_STYLE(0),
        0, 0, 0, 0, HWND_MESSAGE, HMENU::default(), HINSTANCE(instance.0), None,
    ).map_err(|e| format!("No se pudo crear la ventana del portapapeles: {e}"))?;
    AddClipboardFormatListener(hwnd).map_err(|e| format!("No se pudo escuchar el portapapeles: {e}"))?;
    Ok(hwnd)
}

fn register_format(name: PCWSTR) -> u32 { unsafe { RegisterClipboardFormatW(name) } }

pub fn init(app: &AppHandle, shared: &Arc<SharedState>) -> Result<(), Box<dyn std::error::Error>> {
    let path = store::path(app, "clipboard.json")?;
    let images = store::path(app, "clipboard")?;
    let mut history = match store::load::<History>(&path) {
        Ok(history) => history,
        Err(error) => {
            let _ = fs::rename(&path, path.with_extension("json.corrupt"));
            shared.report(app, format!("El historial del portapapeles estaba dañado y se ha reiniciado: {error}"));
            History::default()
        }
    };
    let evicted = history.sanitize();
    let inner = Arc::new(Inner {
        app: app.clone(),
        shared: shared.clone(),
        path,
        images,
        history: Mutex::new(history),
        hwnd: AtomicIsize::new(0),
        formats: Formats {
            exclude_monitor: register_format(w!("ExcludeClipboardContentFromMonitorProcessing")),
            viewer_ignore: register_format(w!("Clipboard Viewer Ignore")),
            can_include: register_format(w!("CanIncludeInClipboardHistory")),
            png: register_format(w!("PNG")),
        },
    });
    for entry in &evicted { inner.delete_image(entry); }
    remove_orphans(&inner);

    let (ready, wait) = mpsc::channel::<Result<isize, String>>();
    let worker = inner.clone();
    LISTENER.set(inner.clone()).map_err(|_| "El portapapeles ya estaba inicializado.")?;
    std::thread::Builder::new().name("clipboard-listener".into()).spawn(move || unsafe {
        match create_listener_window() {
            Ok(hwnd) => {
                worker.hwnd.store(hwnd.0 as isize, Ordering::Release);
                let _ = ready.send(Ok(hwnd.0 as isize));
                let mut message = MSG::default();
                while GetMessageW(&mut message, HWND::default(), 0, 0).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            Err(error) => { let _ = ready.send(Err(error)); }
        }
    })?;
    match wait.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => shared.report(app, error),
        Err(_) => shared.report(app, "El portapapeles no respondió al iniciar."),
    }
    use tauri::Manager;
    app.manage(ClipboardState(inner));
    Ok(())
}

/// Delete thumbnails no entry refers to (left by crashes or manual edits).
fn remove_orphans(inner: &Inner) {
    let Ok(listing) = fs::read_dir(&inner.images) else { return };
    let history = inner.history.lock().unwrap_or_else(|e| e.into_inner());
    for file in listing.flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        let used = history.entries.iter().any(|e| e.image.as_ref().is_some_and(|i| i.file == name));
        if !used && name.ends_with(".png") { let _ = fs::remove_file(file.path()); }
    }
}

// ---- write-back -----------------------------------------------------------------------------

fn set_global(format: u32, bytes: &[u8]) -> Result<(), String> {
    unsafe {
        let global = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).map_err(|e| format!("Sin memoria para el portapapeles: {e}"))?;
        let pointer = GlobalLock(global) as *mut u8;
        if pointer.is_null() {
            let _ = GlobalFree(global);
            return Err("No se pudo reservar memoria para el portapapeles.".into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer, bytes.len());
        let _ = GlobalUnlock(global);
        if let Err(error) = SetClipboardData(format, HANDLE(global.0)) {
            let _ = GlobalFree(global);
            return Err(format!("No se pudo escribir en el portapapeles: {error}"));
        }
    }
    Ok(())
}

fn write_clipboard(inner: &Inner, entry: &Entry) -> Result<(), String> {
    let image = match (&entry.kind, &entry.image) {
        (Kind::Image, Some(info)) => {
            let png = fs::read(inner.image_path(&info.file)).map_err(|e| format!("Falta la miniatura de la imagen: {e}"))?;
            let dib = png_to_dibv5(&png)?;
            Some((png, dib))
        }
        _ => None,
    };
    let _guard = open_clipboard(inner.hwnd())
        .ok_or("No se pudo abrir el portapapeles: otra aplicación lo está usando.")?;
    unsafe { EmptyClipboard() }.map_err(|e| format!("No se pudo vaciar el portapapeles: {e}"))?;
    match entry.kind {
        Kind::Text | Kind::Link => {
            let mut bytes: Vec<u8> = entry.text.encode_utf16().flat_map(u16::to_le_bytes).collect();
            bytes.extend_from_slice(&[0, 0]);
            set_global(CF_UNICODETEXT, &bytes)
        }
        Kind::Files => set_global(CF_HDROP, &build_hdrop(&entry.files)),
        Kind::Image => {
            let (png, dib) = image.ok_or("La imagen no tiene miniatura guardada.")?;
            set_global(CF_DIBV5, &dib)?;
            set_global(inner.formats.png, &png)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------------------------

#[tauri::command]
pub async fn clipboard_list(filter: Filter, query: String, state: State<'_, ClipboardState>) -> Result<Listing, String> {
    let history = state.0.history.lock().unwrap_or_else(|e| e.into_inner());
    Ok(Listing {
        items: history.view(filter, &query).into_iter().map(to_item).collect(),
        total: history.entries.len(),
        pinned: history.entries.iter().filter(|e| e.pinned).count(),
        limit: history.limit,
        paused: history.paused,
    })
}

#[tauri::command]
pub async fn clipboard_settings(state: State<'_, ClipboardState>) -> Result<Settings, String> {
    let history = state.0.history.lock().unwrap_or_else(|e| e.into_inner());
    Ok(Settings { limit: history.limit, paused: history.paused, max_text_kb: MAX_TEXT_BYTES / 1024 })
}

/// Thumbnail of an image item as a `data:image/png;base64,...` URL.
#[tauri::command]
pub async fn clipboard_image(id: u64, state: State<'_, ClipboardState>) -> Result<String, String> {
    let file = {
        let history = state.0.history.lock().unwrap_or_else(|e| e.into_inner());
        history.get(id).and_then(|e| e.image.as_ref()).map(|i| i.file.clone())
    }.ok_or("La imagen ya no está en el historial.")?;
    let bytes = fs::read(state.0.image_path(&file)).map_err(|e| format!("Falta la miniatura de la imagen: {e}"))?;
    Ok(format!("data:image/png;base64,{}", STANDARD.encode(bytes)))
}

/// Put an item back on the Windows clipboard and move it to the top. The write is owned by our
/// hidden window, so the listener ignores it (no self-capture).
#[tauri::command]
pub async fn clipboard_copy(id: u64, state: State<'_, ClipboardState>) -> Result<(), String> {
    let inner = &state.0;
    let entry = inner.history.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned()
        .ok_or("El elemento ya no está en el historial.")?;
    write_clipboard(inner, &entry)?;
    let now = now_ms();
    inner.mutate(|h| { let hit = h.bump_id(id, now); ((), hit, Vec::new()) })
}

#[tauri::command]
pub async fn clipboard_pin(id: u64, pinned: bool, state: State<'_, ClipboardState>) -> Result<(), String> {
    let now = now_ms();
    state.0.mutate(|h| { let changed = h.set_pinned(id, pinned, now); ((), changed, h.enforce_limit()) })
}

#[tauri::command]
pub async fn clipboard_remove(id: u64, state: State<'_, ClipboardState>) -> Result<(), String> {
    state.0.mutate(|h| { let removed: Vec<Entry> = h.remove(id).into_iter().collect(); ((), !removed.is_empty(), removed) })
}

/// Remove everything except pinned items. Returns how many were removed.
#[tauri::command]
pub async fn clipboard_clear(state: State<'_, ClipboardState>) -> Result<usize, String> {
    state.0.mutate(|h| { let removed = h.clear(); (removed.len(), !removed.is_empty(), removed) })
}

#[tauri::command]
pub async fn clipboard_set_paused(paused: bool, state: State<'_, ClipboardState>) -> Result<(), String> {
    state.0.mutate(|h| { let changed = h.paused != paused; h.paused = paused; ((), changed, Vec::new()) })
}

#[tauri::command]
pub async fn clipboard_set_limit(limit: usize, state: State<'_, ClipboardState>) -> Result<(), String> {
    if !(MIN_LIMIT..=MAX_LIMIT).contains(&limit) { return Err("Límite de historial no válido.".into()); }
    state.0.mutate(|h| { let changed = h.limit != limit; let removed = h.set_limit(limit); ((), changed, removed) })
}

// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn text_entry(text: &str) -> Entry {
        let mut e = blank_entry(Kind::Text, hash_text(Kind::Text, text));
        e.text = text.to_string();
        e
    }

    fn ids(history: &History, filter: Filter, query: &str) -> Vec<String> {
        history.view(filter, query).iter().map(|e| e.text.clone()).collect()
    }

    #[test]
    fn same_content_bumps_instead_of_duplicating() {
        let mut h = History::default();
        h.add(text_entry("a"), 1);
        h.add(text_entry("b"), 2);
        h.add(text_entry("c"), 3);
        assert!(h.bump_hash(hash_text(Kind::Text, "a"), 10));
        assert_eq!(h.entries.len(), 3);
        assert_eq!(ids(&h, Filter::All, ""), ["a", "c", "b"]);
        assert_eq!(h.entries[0].time, 10);
        assert!(!h.bump_hash(hash_text(Kind::Text, "zzz"), 11));
    }

    #[test]
    fn hash_separates_kinds_and_content() {
        assert_ne!(hash_text(Kind::Text, "x"), hash_text(Kind::Link, "x"));
        assert_ne!(hash_text(Kind::Text, "x"), hash_text(Kind::Text, "y"));
        assert_ne!(hash_files(&["a".into(), "b".into()]), hash_files(&["ab".into()]));
    }

    #[test]
    fn cap_evicts_oldest_unpinned_only() {
        let mut h = History::default();
        h.limit = 3;
        let mut evicted = Vec::new();
        for (i, t) in ["a", "b", "c", "d", "e"].iter().enumerate() {
            evicted.extend(h.add(text_entry(t), i as u64));
        }
        assert_eq!(ids(&h, Filter::All, ""), ["e", "d", "c"]);
        assert_eq!(evicted.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn pinned_items_do_not_count_and_survive_cap_and_clear() {
        let mut h = History::default();
        h.limit = 2;
        h.add(text_entry("keep"), 1);
        let keep = h.entries[0].id;
        assert!(h.set_pinned(keep, true, 5));
        for (i, t) in ["a", "b", "c", "d"].iter().enumerate() {
            h.add(text_entry(t), 10 + i as u64);
        }
        assert_eq!(ids(&h, Filter::All, ""), ["keep", "d", "c"]);
        let removed = h.clear();
        assert_eq!(removed.len(), 2);
        assert_eq!(ids(&h, Filter::All, ""), ["keep"]);
        // Lowering the limit never evicts pins.
        assert!(h.set_limit(MIN_LIMIT).is_empty());
        assert_eq!(h.entries.len(), 1);
    }

    #[test]
    fn pinned_come_first_latest_pin_on_top() {
        let mut h = History::default();
        for (i, t) in ["a", "b", "c", "d"].iter().enumerate() { h.add(text_entry(t), i as u64); }
        let id = |h: &History, t: &str| h.entries.iter().find(|e| e.text == t).unwrap().id;
        let (a, c) = (id(&h, "a"), id(&h, "c"));
        h.set_pinned(a, true, 100);
        h.set_pinned(c, true, 200);
        assert_eq!(ids(&h, Filter::All, ""), ["c", "a", "d", "b"]);
        assert!(!h.set_pinned(c, true, 300), "pinning twice changes nothing");
        // Bumping a pinned item keeps it among the pins; unpinning returns it by recency.
        h.bump_hash(hash_text(Kind::Text, "a"), 400);
        assert_eq!(ids(&h, Filter::All, ""), ["c", "a", "d", "b"]);
        h.set_pinned(c, false, 500);
        assert_eq!(ids(&h, Filter::All, ""), ["a", "d", "c", "b"]);
    }

    #[test]
    fn filter_and_search() {
        let mut h = History::default();
        h.add(text_entry("Hola mundo"), 1);
        let mut link = blank_entry(Kind::Link, hash_text(Kind::Link, "https://example.com"));
        link.text = "https://example.com".into();
        h.add(link, 2);
        let mut files = blank_entry(Kind::Files, hash_files(&["C:\\Docs\\Informe.pdf".into()]));
        files.files = vec!["C:\\Docs\\Informe.pdf".into()];
        h.add(files, 3);
        assert_eq!(h.view(Filter::Text, "").len(), 1);
        assert_eq!(h.view(Filter::Link, "").len(), 1);
        assert_eq!(h.view(Filter::Files, "").len(), 1);
        assert_eq!(h.view(Filter::Image, "").len(), 0);
        assert_eq!(h.view(Filter::All, "  MUNDO ").len(), 1);
        assert_eq!(h.view(Filter::All, "informe").len(), 1);
        assert_eq!(h.view(Filter::Text, "informe").len(), 0);
    }

    #[test]
    fn remove_and_ids_are_unique() {
        let mut h = History::default();
        h.add(text_entry("a"), 1);
        let a = h.entries[0].id;
        h.add(text_entry("b"), 2);
        assert!(h.remove(a).is_some());
        assert!(h.remove(a).is_none());
        h.add(text_entry("c"), 3);
        let all: Vec<u64> = h.entries.iter().map(|e| e.id).collect();
        assert_eq!(all.len(), 2);
        assert_ne!(all[0], all[1]);
        assert!(!all.contains(&a));
    }

    #[test]
    fn link_detection() {
        for yes in ["https://example.com", " http://localhost:3000/x?y=1#z ", "HTTPS://Sub.Example.org/path", "http://user:pw@host.io/", "https://[::1]:8080/", "https://ejemplo.es/ñandú"] {
            assert!(is_link(yes), "{yes}");
        }
        for no in ["", "example.com", "ftp://example.com", "https://", "http:// x.com", "mira https://example.com", "https://a.com\nhttps://b.com", "https:///path", "https://-.com", "javascript:alert(1)"] {
            assert!(!is_link(no), "{no}");
        }
        assert!(!is_link(&format!("https://e.com/{}", "a".repeat(2100))));
    }

    #[test]
    fn truncation_respects_char_boundaries() {
        let mut text = "ñ".repeat(10); // 2 bytes each
        assert!(truncate_text(&mut text, 5));
        assert_eq!(text, "ññ");
        let mut short = String::from("abc");
        assert!(!truncate_text(&mut short, 3));
    }

    #[test]
    fn sanitize_clamps_and_fixes_ids() {
        let mut h = History { limit: 9999, paused: false, next_id: 0, entries: vec![] };
        h.entries.push(Entry { id: 7, ..text_entry("x") });
        h.sanitize();
        assert_eq!(h.limit, MAX_LIMIT);
        assert_eq!(h.next_id, 8);
    }

    #[test]
    fn hdrop_roundtrip() {
        let paths = vec!["C:\\a b\\ñ.txt".to_string(), "D:\\x".to_string()];
        assert_eq!(parse_hdrop(&build_hdrop(&paths)), paths);
        assert!(parse_hdrop(&[1, 2, 3]).is_empty());
    }

    fn dib32(width: usize, height: i32, pixel: impl Fn(usize, usize) -> [u8; 4], v5: bool) -> Vec<u8> {
        let header = if v5 { 124 } else { 40 };
        let rows = height.unsigned_abs() as usize;
        let mut d = vec![0u8; header + width * rows * 4];
        d[0..4].copy_from_slice(&(header as u32).to_le_bytes());
        d[4..8].copy_from_slice(&(width as i32).to_le_bytes());
        d[8..12].copy_from_slice(&height.to_le_bytes());
        d[12..14].copy_from_slice(&1u16.to_le_bytes());
        d[14..16].copy_from_slice(&32u16.to_le_bytes());
        if v5 {
            d[16..20].copy_from_slice(&3u32.to_le_bytes());
            d[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
            d[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
            d[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
            d[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
        }
        for y in 0..rows {
            for x in 0..width {
                let at = header + (y * width + x) * 4;
                d[at..at + 4].copy_from_slice(&pixel(x, y));
            }
        }
        d
    }

    #[test]
    fn thumbnail_scales_and_roundtrips() {
        // 640x320 bottom-up opaque BGRA: stored row 0 is the bottom of the picture.
        let dib = dib32(640, 320, |_, y| if y < 2 { [0, 0, 255, 0] } else { [255, 0, 0, 0] }, false);
        let t = make_thumbnail(&dib).expect("thumbnail");
        assert_eq!((t.width, t.height, t.source_width, t.source_height), (320, 160, 640, 320));
        let back = png_to_dibv5(&t.png).expect("decode");
        assert_eq!(le32(&back, 0), Some(124));
        assert_eq!(le32(&back, 4), Some(320));
        // Bottom-up: first stored row is the picture bottom = red (B,G,R,A = 0,0,255,255).
        assert_eq!(&back[124..128], &[0, 0, 255, 255]);
        // Top of the picture (last stored row) is blue.
        let last = 124 + 159 * 320 * 4;
        assert_eq!(&back[last..last + 4], &[255, 0, 0, 255]);
    }

    #[test]
    fn thumbnail_keeps_small_images_and_alpha() {
        let dib = dib32(4, -4, |_, _| [10, 20, 30, 128], true);
        let t = make_thumbnail(&dib).expect("thumbnail");
        assert_eq!((t.width, t.height), (4, 4));
        let back = png_to_dibv5(&t.png).expect("decode");
        assert_eq!(&back[124..128], &[10, 20, 30, 128]);
        // Plain CF_DIB with a zero alpha byte is opaque, not invisible.
        let opaque = dib32(2, 2, |_, _| [1, 2, 3, 0], false);
        let back = png_to_dibv5(&make_thumbnail(&opaque).unwrap().png).unwrap();
        assert_eq!(&back[124..128], &[1, 2, 3, 255]);
    }

    #[test]
    fn dib_rejects_unsupported_or_truncated() {
        assert!(make_thumbnail(&[0u8; 10]).is_err());
        let mut d = dib32(2, 2, |_, _| [0; 4], false);
        d.truncate(50);
        assert!(make_thumbnail(&d).is_err());
        let mut d = dib32(2, 2, |_, _| [0; 4], false);
        d[14..16].copy_from_slice(&8u16.to_le_bytes());
        assert!(make_thumbnail(&d).is_err());
    }
}
