//! Estantería de archivos: referencias a archivos/carpetas soltados sobre la isla.
//!
//! - Soltar: eventos de arrastre de Tauri (WindowEvent::DragDrop) -> `shelf-drag` + alta en la lista.
//! - Arrastrar fuera: OLE nativo (`SHDoDragDrop` con el IDataObject que construye el propio shell
//!   a partir de los elementos), siempre en el hilo de la interfaz.
//! - Miniaturas/iconos: IShellItemImageFactory en un hilo STA dedicado, PNG en caché.
//! - Persistencia: `shelf.json` mediante `store`.
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};

use base64::Engine;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, DragDropEvent, Emitter, Manager, State, WebviewWindow, WindowEvent};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{HWND, SIZE},
        Graphics::Gdi::{
            DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
            DIB_RGB_COLORS, HGDIOBJ,
        },
        System::{
            Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, IBindCtx, IDataObject, COINIT_APARTMENTTHREADED},
            Ole::{IDropSource, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE},
        },
        UI::{
            Shell::{
                Common::ITEMIDLIST, IShellItemImageFactory, SHCreateItemFromParsingName,
                SHCreateShellItemArrayFromIDLists, SHDoDragDrop, SHParseDisplayName, ShellExecuteW, BHID_DataObject,
                SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
            },
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
};

use crate::{state::SharedState, store};

const MAX_ITEMS: usize = 200;
const THUMB_SIZE: i32 = 80;
const THUMB_CACHE_MAX: usize = 160;

// ---------------------------------------------------------------- datos

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct StoredItem {
    id: String,
    /// Ruta a la que apunta la estantería (la copia propia si `copied`).
    path: String,
    name: String,
    kind: String,
    size: u64,
    /// Milisegundos desde 1970 (0 si Windows no lo informa).
    mtime: i64,
    #[serde(default)]
    copied: bool,
    /// Ruta original cuando se copió a la estantería (para evitar duplicados).
    #[serde(default)]
    origin: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub copy_to_shelf: bool,
    pub remove_on_drag_out: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { copy_to_shelf: false, remove_on_drag_out: false }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct ShelfFile {
    items: Vec<StoredItem>,
    settings: Settings,
}

/// Elemento tal como lo ve la interfaz (tamaño/fecha actuales si el archivo existe).
#[derive(Clone, Debug, Serialize)]
pub struct Item {
    id: String,
    path: String,
    name: String,
    kind: String,
    size: u64,
    mtime: i64,
    missing: bool,
    copied: bool,
}

#[derive(Serialize, Clone)]
struct DragPayload {
    phase: &'static str,
    count: usize,
    names: Vec<String>,
}

#[derive(Serialize, Clone, Default, Debug, PartialEq)]
struct AddedPayload {
    added: usize,
    duplicates: usize,
    failed: usize,
    limited: usize,
    error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    None,
    Copy,
    Move,
    Link,
}

#[derive(Serialize)]
pub struct DragOutResult {
    effect: Effect,
    removed: Vec<String>,
}

// ---------------------------------------------------------------- lógica pura

fn now_millis() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!("{:x}-{:x}", now_millis(), COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// Clave de comparación de rutas (Windows no distingue mayúsculas, acepta `/` y prefijo `\\?\`).
fn path_key(path: &str) -> String {
    let trimmed = if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else {
        path.strip_prefix(r"\\?\").unwrap_or(path).to_string()
    };
    let mut key = trimmed.replace('/', "\\").to_lowercase();
    while key.len() > 3 && key.ends_with('\\') {
        key.pop();
    }
    key
}

fn item_key(item: &StoredItem) -> String {
    path_key(item.origin.as_deref().unwrap_or(&item.path))
}

fn kind_of(name: &str, is_dir: bool) -> &'static str {
    if is_dir {
        return "folder";
    }
    let extension = name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
    match extension.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "tif" | "tiff" | "heic" | "avif" => "image",
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" | "m4v" => "video",
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "opus" | "wma" => "audio",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "rtf" | "odt" | "ods" | "odp"
        | "csv" => "document",
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "iso" => "archive",
        "rs" | "ts" | "tsx" | "js" | "jsx" | "json" | "html" | "css" | "py" | "c" | "cpp" | "h" | "java" | "cs"
        | "go" | "toml" | "yml" | "yaml" | "xml" | "sh" | "ps1" | "bat" | "cmd" | "sql" => "code",
        "exe" | "msi" | "lnk" => "app",
        _ => "file",
    }
}

/// Rutas nuevas (sin repetir entre ellas ni respecto a la lista) y número de duplicados.
fn dedupe_paths(existing: &[StoredItem], incoming: &[String]) -> (Vec<String>, usize) {
    let mut seen: std::collections::HashSet<String> = existing.iter().map(item_key).collect();
    let mut fresh = Vec::new();
    let mut duplicates = 0;
    for path in incoming {
        if seen.insert(path_key(path)) {
            fresh.push(path.clone());
        } else {
            duplicates += 1;
        }
    }
    (fresh, duplicates)
}

/// Inserta al principio (lo más reciente primero). Devuelve los ids rechazados (duplicados
/// aparecidos entre medias) y el número rechazado por límite.
fn insert_front(list: &mut Vec<StoredItem>, new_items: Vec<StoredItem>, limit: usize) -> (Vec<StoredItem>, usize) {
    let mut keys: std::collections::HashSet<String> = list.iter().map(item_key).collect();
    let mut rejected = Vec::new();
    let mut accepted = Vec::new();
    let mut limited = 0;
    for item in new_items {
        if !keys.insert(item_key(&item)) {
            rejected.push(item);
        } else if list.len() + accepted.len() >= limit {
            limited += 1;
            rejected.push(item);
        } else {
            accepted.push(item);
        }
    }
    list.splice(0..0, accepted);
    (rejected, limited)
}

fn effect_from(bits: u32) -> Effect {
    if bits & DROPEFFECT_MOVE.0 != 0 {
        Effect::Move
    } else if bits & DROPEFFECT_COPY.0 != 0 {
        Effect::Copy
    } else if bits & DROPEFFECT_LINK.0 != 0 {
        Effect::Link
    } else {
        Effect::None
    }
}

/// Qué elementos se quitan tras un arrastre hacia fuera. `entries` = (id, el archivo sigue existiendo).
fn removal_ids(effect: Effect, remove_setting: bool, entries: &[(String, bool)]) -> Vec<String> {
    match effect {
        Effect::None => Vec::new(),
        // Mover: el destino se llevó el original; la referencia ya no vale aunque el ajuste esté apagado.
        Effect::Move => entries.iter().filter(|(_, exists)| remove_setting || !exists).map(|(id, _)| id.clone()).collect(),
        Effect::Copy | Effect::Link => {
            if remove_setting {
                entries.iter().map(|(id, _)| id.clone()).collect()
            } else {
                Vec::new()
            }
        }
    }
}

fn to_view(item: &StoredItem) -> Item {
    let live = fs::metadata(&item.path);
    let (missing, size, mtime) = match &live {
        Ok(meta) => (
            false,
            if meta.is_dir() { 0 } else { meta.len() },
            meta.modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(item.mtime),
        ),
        Err(_) => (true, item.size, item.mtime),
    };
    Item {
        id: item.id.clone(),
        path: item.path.clone(),
        name: item.name.clone(),
        kind: item.kind.clone(),
        size,
        mtime,
        missing,
        copied: item.copied,
    }
}

fn describe(path: &Path, id: String, copied_from: Option<String>) -> io::Result<StoredItem> {
    let meta = fs::metadata(path)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    Ok(StoredItem {
        id,
        path: path.to_string_lossy().into_owned(),
        kind: kind_of(&name, meta.is_dir()).to_string(),
        name,
        size: if meta.is_dir() { 0 } else { meta.len() },
        mtime: meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0),
        copied: copied_from.is_some(),
        origin: copied_from,
    })
}

fn copy_recursive(from: &Path, to: &Path) -> io::Result<()> {
    if fs::metadata(from)?.is_dir() {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &to.join(entry.file_name()))?;
        }
    } else {
        fs::copy(from, to)?;
    }
    Ok(())
}

fn io_message(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => "el archivo ya no existe".into(),
        io::ErrorKind::PermissionDenied => "Windows denegó el acceso".into(),
        _ => error.to_string(),
    }
}

fn to_wide(path: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_ref().encode_wide().chain(Some(0)).collect()
}

// ---------------------------------------------------------------- estado

struct ThumbJob {
    path: PathBuf,
    icon_only: bool,
    reply: tokio::sync::oneshot::Sender<Option<String>>,
}

pub struct Shelf {
    shared: Arc<SharedState>,
    data: Mutex<ShelfFile>,
    file: PathBuf,
    copies: PathBuf,
    dragging_out: AtomicBool,
    thumbs: Mutex<HashMap<String, String>>,
    thumb_jobs: mpsc::Sender<ThumbJob>,
}

impl Shelf {
    fn save(&self, data: &ShelfFile) -> Result<(), String> {
        store::save(&self.file, data).map_err(|e| format!("No se pudo guardar la estantería: {}", io_message(&e)))
    }

    fn views(&self) -> Vec<Item> {
        let items = self.data.lock().unwrap_or_else(|e| e.into_inner()).items.clone();
        items.iter().map(to_view).collect()
    }

    fn emit_items(&self, app: &AppHandle) {
        if let Err(error) = app.emit("shelf-items", self.views()) {
            eprintln!("No se pudo enviar la estantería: {error}");
        }
    }

    /// Borra la copia propia de un elemento (solo dentro del directorio de copias).
    fn drop_copy(&self, item: &StoredItem) {
        if !item.copied {
            return;
        }
        let folder = self.copies.join(&item.id);
        if folder.starts_with(&self.copies) && folder != self.copies {
            let _ = fs::remove_dir_all(folder);
        }
    }

    fn remove_ids(&self, ids: &[String]) -> Result<Vec<String>, String> {
        let removed: Vec<StoredItem> = {
            let mut data = self.data.lock().unwrap_or_else(|e| e.into_inner());
            let (gone, kept): (Vec<_>, Vec<_>) = data.items.drain(..).partition(|i| ids.contains(&i.id));
            data.items = kept;
            if !gone.is_empty() {
                self.save(&data)?;
            }
            gone
        };
        for item in &removed {
            self.drop_copy(item);
            if let Ok(mut cache) = self.thumbs.lock() {
                cache.retain(|key, _| !key.starts_with(&format!("{}:", item.id)));
            }
        }
        Ok(removed.into_iter().map(|i| i.id).collect())
    }

    fn find(&self, id: &str) -> Option<StoredItem> {
        self.data.lock().unwrap_or_else(|e| e.into_inner()).items.iter().find(|i| i.id == id).cloned()
    }

    /// Añade rutas soltadas (hilo de trabajo: copiar puede tardar).
    fn add_paths(&self, app: &AppHandle, target: &str, paths: Vec<PathBuf>) {
        let strings: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let (copy_mode, room, existing) = {
            let data = self.data.lock().unwrap_or_else(|e| e.into_inner());
            (data.settings.copy_to_shelf, MAX_ITEMS.saturating_sub(data.items.len()), data.items.clone())
        };
        let (fresh, duplicates) = dedupe_paths(&existing, &strings);
        let mut payload = AddedPayload { duplicates, ..Default::default() };
        let mut created: Vec<StoredItem> = Vec::new();
        for path in fresh {
            if created.len() >= room {
                payload.limited += 1;
                continue;
            }
            let source = PathBuf::from(&path);
            let name = source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone());
            let id = new_id();
            let built = if copy_mode {
                let target = self.copies.join(&id).join(&name);
                copy_recursive(&source, &target)
                    .map_err(|e| {
                        let _ = fs::remove_dir_all(self.copies.join(&id));
                        e
                    })
                    .and_then(|_| describe(&target, id.clone(), Some(path.clone())))
            } else {
                describe(&source, id.clone(), None)
            };
            match built {
                Ok(item) => created.push(item),
                Err(error) => {
                    payload.failed += 1;
                    payload.error.get_or_insert_with(|| format!("No se pudo añadir «{name}»: {}.", io_message(&error)));
                }
            }
        }
        let rejected_copies = {
            let mut data = self.data.lock().unwrap_or_else(|e| e.into_inner());
            let total = created.len();
            let (rejected, limited) = insert_front(&mut data.items, created, MAX_ITEMS);
            payload.added = total - rejected.len();
            payload.limited += limited;
            payload.duplicates += rejected.len() - limited;
            if payload.added > 0 {
                if let Err(message) = self.save(&data) {
                    self.shared.report(app, message);
                }
            }
            rejected
        };
        for item in &rejected_copies {
            self.drop_copy(item);
        }
        if payload.limited > 0 && payload.error.is_none() {
            payload.error = Some(format!("La estantería admite como máximo {MAX_ITEMS} elementos."));
        }
        self.emit_items(app);
        let _ = app.emit_to(target, "shelf-added", payload);
    }
}

// ---------------------------------------------------------------- init / eventos de soltar

pub fn init(app: &AppHandle, shared: &Arc<SharedState>) -> Result<(), Box<dyn std::error::Error>> {
    let file = store::path(app, "shelf.json")?;
    let copies = store::path(app, "shelf-files")?;
    let data = match store::load::<ShelfFile>(&file) {
        Ok(data) => data,
        Err(error) => {
            // Nunca descartar en silencio: se conserva el archivo dañado aparte.
            let backup = file.with_extension("json.bad");
            let _ = fs::rename(&file, &backup);
            shared.report(
                app,
                format!("El archivo de la estantería estaba dañado y se guardó como «{}»: {error}", backup.display()),
            );
            ShelfFile::default()
        }
    };

    let (jobs, receiver) = mpsc::channel::<ThumbJob>();
    std::thread::Builder::new().name("shelf-thumbs".into()).spawn(move || thumbnail_worker(receiver))?;

    let shelf = Arc::new(Shelf {
        shared: shared.clone(),
        data: Mutex::new(data),
        file,
        copies,
        dragging_out: AtomicBool::new(false),
        thumbs: Mutex::new(HashMap::new()),
        thumb_jobs: jobs,
    });
    app.manage(shelf);
    Ok(())
}

/// Instala los eventos de soltar de una isla; los datos siguen siendo únicos para la aplicación.
pub fn attach_window(window: &WebviewWindow) -> Result<(), String> {
    let handle = window.app_handle().clone();
    let shelf = handle.try_state::<Arc<Shelf>>()
        .ok_or("El servicio de estantería no está disponible.")?.inner().clone();
    let target = window.label().to_string();
    window.on_window_event(move |event| {
        let WindowEvent::DragDrop(drag) = event else { return };
        // Soltar sobre la propia isla un arrastre que sale de ella no debe volver a añadirse.
        if shelf.dragging_out.load(Ordering::Relaxed) {
            return;
        }
        match drag {
            DragDropEvent::Enter { paths, .. } => {
                let names = paths.iter().take(3).filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
                let _ = handle.emit_to(&target, "shelf-drag", DragPayload { phase: "enter", count: paths.len(), names });
            }
            DragDropEvent::Drop { paths, .. } => {
                let _ = handle.emit_to(&target, "shelf-drag", DragPayload { phase: "drop", count: paths.len(), names: Vec::new() });
                let (shelf, handle, target, paths) = (shelf.clone(), handle.clone(), target.clone(), paths.clone());
                std::thread::spawn(move || shelf.add_paths(&handle, &target, paths));
            }
            DragDropEvent::Leave => {
                let _ = handle.emit_to(&target, "shelf-drag", DragPayload { phase: "leave", count: 0, names: Vec::new() });
            }
            _ => {}
        }
    });
    Ok(())
}

// ---------------------------------------------------------------- comandos

#[tauri::command]
pub async fn shelf_list(shelf: State<'_, Arc<Shelf>>) -> Result<Vec<Item>, String> {
    Ok(shelf.views())
}

#[tauri::command]
pub async fn shelf_remove(app: AppHandle, shelf: State<'_, Arc<Shelf>>, ids: Vec<String>) -> Result<(), String> {
    shelf.remove_ids(&ids)?;
    shelf.emit_items(&app);
    Ok(())
}

#[tauri::command]
pub async fn shelf_clear(app: AppHandle, shelf: State<'_, Arc<Shelf>>) -> Result<(), String> {
    let all: Vec<String> = shelf.data.lock().unwrap_or_else(|e| e.into_inner()).items.iter().map(|i| i.id.clone()).collect();
    shelf.remove_ids(&all)?;
    shelf.emit_items(&app);
    Ok(())
}

#[tauri::command]
pub async fn shelf_get_settings(shelf: State<'_, Arc<Shelf>>) -> Result<Settings, String> {
    Ok(shelf.data.lock().unwrap_or_else(|e| e.into_inner()).settings.clone())
}

#[tauri::command]
pub async fn shelf_set_settings(shelf: State<'_, Arc<Shelf>>, settings: Settings) -> Result<(), String> {
    let mut data = shelf.data.lock().unwrap_or_else(|e| e.into_inner());
    data.settings = settings;
    shelf.save(&data)
}

fn existing_item(shelf: &Shelf, id: &str) -> Result<StoredItem, String> {
    shelf.find(id).ok_or_else(|| "Ese elemento ya no está en la estantería.".to_string())
}

#[tauri::command]
pub async fn shelf_open(shelf: State<'_, Arc<Shelf>>, id: String) -> Result<(), String> {
    let item = existing_item(&shelf, &id)?;
    if fs::metadata(&item.path).is_err() {
        return Err(format!("«{}» ya no existe en su ubicación.", item.name));
    }
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let outcome = unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let file = to_wide(&item.path);
            let result = ShellExecuteW(None, windows::core::w!("open"), PCWSTR(file.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
            CoUninitialize();
            let code = result.0 as isize;
            if code > 32 {
                Ok(())
            } else {
                Err(match code {
                    2 | 3 => format!("«{}» ya no existe en su ubicación.", item.name),
                    5 => format!("Windows denegó el acceso a «{}».", item.name),
                    31 => format!("No hay ninguna aplicación asociada para abrir «{}».", item.name),
                    _ => format!("No se pudo abrir «{}» (código {code}).", item.name),
                })
            }
        };
        let _ = sender.send(outcome);
    });
    receiver.await.map_err(|_| "No se pudo abrir el archivo.".to_string())?
}

#[tauri::command]
pub async fn shelf_reveal(shelf: State<'_, Arc<Shelf>>, id: String) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let item = existing_item(&shelf, &id)?;
    let target = if fs::metadata(&item.path).is_ok() {
        format!("/select,\"{}\"", item.path)
    } else {
        // El archivo ya no está: abrir su carpeta si existe.
        let parent = Path::new(&item.path).parent().filter(|p| p.is_dir());
        match parent {
            Some(parent) => format!("\"{}\"", parent.display()),
            None => return Err(format!("«{}» y su carpeta ya no existen.", item.name)),
        }
    };
    std::process::Command::new("explorer.exe")
        .raw_arg(target)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("No se pudo abrir el Explorador de archivos: {}", io_message(&e)))
}

#[tauri::command]
pub async fn shelf_thumbnail(shelf: State<'_, Arc<Shelf>>, id: String) -> Result<Option<String>, String> {
    let Some(item) = shelf.find(&id) else { return Ok(None) };
    let Ok(meta) = fs::metadata(&item.path) else { return Ok(None) };
    let stamp = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis()).unwrap_or(0);
    let key = format!("{}:{stamp}", item.id);
    if let Some(hit) = shelf.thumbs.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return Ok(Some(hit.clone()));
    }
    let (reply, answer) = tokio::sync::oneshot::channel();
    shelf
        .thumb_jobs
        .send(ThumbJob { path: PathBuf::from(&item.path), icon_only: meta.is_dir(), reply })
        .map_err(|_| "El generador de miniaturas no está disponible.".to_string())?;
    let url = answer.await.map_err(|_| "El generador de miniaturas se detuvo.".to_string())?;
    if let Some(url) = &url {
        let mut cache = shelf.thumbs.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= THUMB_CACHE_MAX {
            cache.clear();
        }
        cache.insert(key, url.clone());
    }
    Ok(url)
}

/// Arrastre nativo hacia otras aplicaciones. Resuelve cuando termina el arrastre.
#[tauri::command]
pub async fn shelf_drag_out(app: AppHandle, window: WebviewWindow, shelf: State<'_, Arc<Shelf>>, ids: Vec<String>) -> Result<DragOutResult, String> {
    let items: Vec<StoredItem> = {
        let data = shelf.data.lock().unwrap_or_else(|e| e.into_inner());
        ids.iter().filter_map(|id| data.items.iter().find(|i| &i.id == id).cloned()).collect()
    };
    if items.is_empty() {
        return Err("Esos elementos ya no están en la estantería.".into());
    }
    let present: Vec<&StoredItem> = items.iter().filter(|i| fs::metadata(&i.path).is_ok()).collect();
    if present.is_empty() {
        return Err(if items.len() == 1 {
            format!("«{}» ya no existe en su ubicación.", items[0].name)
        } else {
            "Los archivos seleccionados ya no existen en su ubicación.".into()
        });
    }
    let paths: Vec<PathBuf> = present.iter().map(|i| PathBuf::from(&i.path)).collect();
    let hwnd = window.hwnd()
        .map_err(|e| format!("No se pudo obtener la ventana de la isla: {e}"))?
        .0 as isize;

    if shelf.dragging_out.swap(true, Ordering::SeqCst) {
        return Err("Ya hay un arrastre en curso.".into());
    }
    let (sender, receiver) = tokio::sync::oneshot::channel::<Result<u32, String>>();
    // OLE exige el hilo que posee la ventana; DoDragDrop abre un bucle de mensajes modal ahí.
    let scheduled = app.run_on_main_thread(move || {
        let outcome = unsafe { start_native_drag(HWND(hwnd as *mut std::ffi::c_void), &paths) };
        let _ = sender.send(outcome);
    });
    let outcome = match scheduled {
        Ok(()) => receiver.await.map_err(|_| "El arrastre se interrumpió antes de terminar.".to_string()).and_then(|r| r),
        Err(error) => Err(format!("No se pudo iniciar el arrastre: {error}")),
    };
    shelf.dragging_out.store(false, Ordering::SeqCst);

    let effect = effect_from(outcome?);
    let (remove_setting, entries) = {
        let data = shelf.data.lock().unwrap_or_else(|e| e.into_inner());
        (
            data.settings.remove_on_drag_out,
            present.iter().map(|i| (i.id.clone(), fs::metadata(&i.path).is_ok())).collect::<Vec<_>>(),
        )
    };
    let to_remove = removal_ids(effect, remove_setting, &entries);
    let removed = if to_remove.is_empty() { Vec::new() } else { shelf.remove_ids(&to_remove)? };
    if !removed.is_empty() {
        shelf.emit_items(&app);
    }
    Ok(DragOutResult { effect, removed })
}

struct Pidls(Vec<*mut ITEMIDLIST>);
impl Drop for Pidls {
    fn drop(&mut self) {
        for pidl in &self.0 {
            unsafe { CoTaskMemFree(Some(*pidl as *const _)) };
        }
    }
}

/// Debe llamarse en el hilo de la interfaz. Devuelve los bits DROPEFFECT finales.
unsafe fn start_native_drag(hwnd: HWND, paths: &[PathBuf]) -> Result<u32, String> {
    let mut pidls = Pidls(Vec::with_capacity(paths.len()));
    for path in paths {
        let wide = to_wide(path);
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>, &mut pidl, 0, None)
            .map_err(|e| format!("Windows no reconoce «{}»: {e}", path.display()))?;
        pidls.0.push(pidl);
    }
    let raw: Vec<*const ITEMIDLIST> = pidls.0.iter().map(|p| *p as *const ITEMIDLIST).collect();
    let array = SHCreateShellItemArrayFromIDLists(&raw)
        .map_err(|e| format!("No se pudo preparar los archivos para arrastrar: {e}"))?;
    // Mismo objeto de datos que usa el Explorador: CF_HDROP, ShellIDList e imagen de arrastre.
    let data: IDataObject = array
        .BindToHandler(None::<&IBindCtx>, &BHID_DataObject)
        .map_err(|e| format!("No se pudo crear el objeto de arrastre: {e}"))?;
    // Sin IDropSource propia: el shell usa la predeterminada (cursores, Esc para cancelar).
    let effect = SHDoDragDrop(hwnd, &data, None::<&IDropSource>, DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0 | DROPEFFECT_LINK.0))
        .map_err(|e| format!("El arrastre falló: {e}"))?;
    Ok(effect.0)
}

// ---------------------------------------------------------------- miniaturas

fn thumbnail_worker(jobs: mpsc::Receiver<ThumbJob>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    while let Ok(job) = jobs.recv() {
        let png = unsafe { render_thumbnail(&job.path, job.icon_only) };
        let url = png.map(|bytes| format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)));
        let _ = job.reply.send(url);
    }
    unsafe { CoUninitialize() };
}

unsafe fn render_thumbnail(path: &Path, icon_only: bool) -> Option<Vec<u8>> {
    let wide = to_wide(path);
    let factory: IShellItemImageFactory = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>).ok()?;
    let flags = if icon_only { SIIGBF_BIGGERSIZEOK | SIIGBF_ICONONLY } else { SIIGBF_BIGGERSIZEOK };
    let bitmap = factory.GetImage(SIZE { cx: THUMB_SIZE, cy: THUMB_SIZE }, flags).ok()?;
    let rgba = bitmap_to_rgba(bitmap);
    let _ = DeleteObject(HGDIOBJ(bitmap.0));
    let (width, height, pixels) = rgba?;
    encode_png(width, height, &pixels)
}

unsafe fn bitmap_to_rgba(bitmap: windows::Win32::Graphics::Gdi::HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let mut info = BITMAP::default();
    if GetObjectW(HGDIOBJ(bitmap.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut info as *mut _ as *mut _)) == 0 {
        return None;
    }
    let (width, height) = (info.bmWidth, info.bmHeight.abs());
    if width <= 0 || height <= 0 {
        return None;
    }
    let mut header = BITMAPINFO::default();
    header.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width,
        biHeight: -height, // de arriba abajo
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    let hdc = GetDC(None);
    let lines = GetDIBits(hdc, bitmap, 0, height as u32, Some(pixels.as_mut_ptr() as *mut _), &mut header, DIB_RGB_COLORS);
    ReleaseDC(None, hdc);
    if lines == 0 {
        return None;
    }
    bgra_to_rgba(&mut pixels);
    Some((width as u32, height as u32, pixels))
}

/// BGRA premultiplicado (o sin alfa) -> RGBA directo.
fn bgra_to_rgba(pixels: &mut [u8]) {
    let opaque_missing = pixels.chunks_exact(4).all(|p| p[3] == 0);
    for p in pixels.chunks_exact_mut(4) {
        if opaque_missing {
            p.swap(0, 2);
            p[3] = 255;
            continue;
        }
        let alpha = p[3] as u32;
        let unpremultiply = |c: u8| if alpha == 0 || alpha == 255 { c } else { ((c as u32 * 255 + alpha / 2) / alpha).min(255) as u8 };
        let (b, g, r) = (unpremultiply(p[0]), unpremultiply(p[1]), unpremultiply(p[2]));
        p[0] = r;
        p[1] = g;
        p[2] = b;
    }
}

fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(rgba).ok()?;
    writer.finish().ok()?;
    Some(out)
}

// ---------------------------------------------------------------- pruebas

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(id: &str, path: &str) -> StoredItem {
        StoredItem {
            id: id.into(),
            path: path.into(),
            name: path.rsplit('\\').next().unwrap().into(),
            kind: "file".into(),
            size: 1,
            mtime: 0,
            copied: false,
            origin: None,
        }
    }

    #[test]
    fn path_keys_ignore_case_slashes_prefix_and_trailing_separator() {
        assert_eq!(path_key(r"C:\Users\Ana\Foto.PNG"), path_key("c:/users/ana/foto.png"));
        assert_eq!(path_key(r"\\?\C:\Datos\"), path_key(r"c:\datos"));
        assert_eq!(path_key(r"\\?\UNC\srv\share\a.txt"), path_key(r"\\SRV\share\a.txt"));
        assert_eq!(path_key(r"C:\"), r"c:\");
        assert_ne!(path_key(r"C:\a"), path_key(r"C:\b"));
    }

    #[test]
    fn dedupe_removes_existing_and_repeated_paths() {
        let existing = vec![stored("1", r"C:\a\uno.txt")];
        let incoming: Vec<String> = vec![r"c:\A\UNO.txt".into(), r"C:\a\dos.txt".into(), r"C:\a\dos.txt".into(), r"C:\a\tres.txt".into()];
        let (fresh, duplicates) = dedupe_paths(&existing, &incoming);
        assert_eq!(fresh, vec![r"C:\a\dos.txt".to_string(), r"C:\a\tres.txt".to_string()]);
        assert_eq!(duplicates, 2);
    }

    #[test]
    fn dedupe_matches_the_origin_of_copied_items() {
        let mut copied = stored("1", r"C:\cfg\shelf-files\1\uno.txt");
        copied.copied = true;
        copied.origin = Some(r"D:\docs\uno.txt".into());
        let (fresh, duplicates) = dedupe_paths(&[copied], &[r"d:\DOCS\uno.txt".to_string()]);
        assert!(fresh.is_empty());
        assert_eq!(duplicates, 1);
    }

    #[test]
    fn insert_front_puts_newest_first_and_respects_limit_and_duplicates() {
        let mut list = vec![stored("a", r"C:\a"), stored("b", r"C:\b")];
        let (rejected, limited) = insert_front(&mut list, vec![stored("c", r"C:\c"), stored("d", r"C:\D"), stored("e", r"C:\e")], 4);
        let ids: Vec<&str> = list.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["c", "d", "a", "b"]);
        assert_eq!(limited, 1);
        assert_eq!(rejected.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), vec!["e"]);

        // Duplicado que aparece entre medias.
        let mut list = vec![stored("a", r"C:\a")];
        let (rejected, limited) = insert_front(&mut list, vec![stored("z", r"c:\A")], 10);
        assert_eq!(list.len(), 1);
        assert_eq!((rejected.len(), limited), (1, 0));
    }

    #[test]
    fn removal_follows_effect_and_setting() {
        let entries = vec![("a".to_string(), true), ("b".to_string(), false)];
        assert!(removal_ids(Effect::None, true, &entries).is_empty());
        assert!(removal_ids(Effect::Copy, false, &entries).is_empty());
        assert_eq!(removal_ids(Effect::Copy, true, &entries), vec!["a", "b"]);
        assert_eq!(removal_ids(Effect::Move, false, &entries), vec!["b"]);
        assert_eq!(removal_ids(Effect::Move, true, &entries), vec!["a", "b"]);
    }

    #[test]
    fn effect_bits_map_with_move_taking_priority() {
        assert_eq!(effect_from(0), Effect::None);
        assert_eq!(effect_from(1), Effect::Copy);
        assert_eq!(effect_from(3), Effect::Move);
        assert_eq!(effect_from(4), Effect::Link);
    }

    #[test]
    fn kinds_by_extension() {
        assert_eq!(kind_of("foto.JPG", false), "image");
        assert_eq!(kind_of("informe.docx", false), "document");
        assert_eq!(kind_of("sin_extension", false), "file");
        assert_eq!(kind_of("carpeta.zip", true), "folder");
    }

    #[test]
    fn persistence_roundtrip_and_legacy_files() {
        let dir = std::env::temp_dir().join(format!("wi-shelf-test-{}", new_id()));
        let file = dir.join("shelf.json");
        assert!(store::load::<ShelfFile>(&file).unwrap().items.is_empty());

        let mut data = ShelfFile::default();
        data.settings.remove_on_drag_out = true;
        data.items.push(stored("1", r"C:\a\uno.txt"));
        store::save(&file, &data).unwrap();
        let back: ShelfFile = store::load(&file).unwrap();
        assert_eq!(back.items, data.items);
        assert!(back.settings.remove_on_drag_out && !back.settings.copy_to_shelf);

        // Archivo anterior sin ajustes ni campos opcionales.
        fs::write(&file, r#"{"items":[{"id":"x","path":"C:\\a.txt","name":"a.txt","kind":"file","size":3,"mtime":7}]}"#).unwrap();
        let legacy: ShelfFile = store::load(&file).unwrap();
        assert_eq!(legacy.items.len(), 1);
        assert!(!legacy.items[0].copied && legacy.items[0].origin.is_none());
        assert_eq!(legacy.settings, Settings::default());

        // Archivo dañado: error, nunca valor por defecto silencioso.
        fs::write(&file, "{ no es json").unwrap();
        assert!(store::load::<ShelfFile>(&file).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn describe_and_copy_recursive_handle_files_and_folders() {
        let dir = std::env::temp_dir().join(format!("wi-shelf-copy-{}", new_id()));
        let source = dir.join("origen");
        fs::create_dir_all(source.join("sub")).unwrap();
        fs::write(source.join("a.txt"), "hola").unwrap();
        fs::write(source.join("sub").join("b.txt"), "mundo").unwrap();

        let folder = describe(&source, "1".into(), None).unwrap();
        assert_eq!((folder.kind.as_str(), folder.size), ("folder", 0));
        let file = describe(&source.join("a.txt"), "2".into(), None).unwrap();
        assert_eq!((file.kind.as_str(), file.size, file.name.as_str()), ("document", 4, "a.txt"));
        assert!(describe(&source.join("no-existe"), "3".into(), None).is_err());

        let target = dir.join("copia");
        copy_recursive(&source, &target).unwrap();
        assert_eq!(fs::read_to_string(target.join("sub").join("b.txt")).unwrap(), "mundo");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn pixel_conversion_unpremultiplies_and_fills_missing_alpha() {
        let mut opaque = [10u8, 20, 30, 0, 1, 2, 3, 0];
        bgra_to_rgba(&mut opaque);
        assert_eq!(opaque, [30, 20, 10, 255, 3, 2, 1, 255]);
        let mut half = [50u8, 100, 100, 128, 0, 0, 0, 255];
        bgra_to_rgba(&mut half);
        assert_eq!(half, [199, 199, 100, 128, 0, 0, 0, 255]);
        assert!(encode_png(2, 1, &[0, 0, 0, 255, 255, 255, 255, 255]).unwrap().starts_with(&[0x89, b'P', b'N', b'G']));
    }
}
