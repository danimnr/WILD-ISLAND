//! UI-only preferences (accent, animation speed, tab layout, module options, …) as a flat
//! JSON object persisted in `prefs.json`. The frontend owns the keys and validates them.
use std::{path::PathBuf, sync::{Arc, Mutex}};
use serde_json::{Map, Value};
use tauri::{AppHandle, Manager, State};
use crate::{state::SharedState, store};

const MAX_KEY: usize = 64;
const MAX_VALUE_BYTES: usize = 64 * 1024;
const MAX_TOTAL_BYTES: usize = 512 * 1024;

pub struct Prefs {
    path: PathBuf,
    values: Mutex<Map<String, Value>>,
}

pub fn init(app: &AppHandle, _shared: &Arc<SharedState>) -> Result<(), Box<dyn std::error::Error>> {
    let path = store::path(app, "prefs.json")?;
    let values: Map<String, Value> = store::load(&path)
        .map_err(|error| std::io::Error::new(error.kind(), format!("No se pudieron cargar las preferencias: {error}")))?;
    app.manage(Prefs { path, values: Mutex::new(values) });
    Ok(())
}

#[tauri::command]
pub fn get_prefs(prefs: State<'_, Prefs>) -> Map<String, Value> {
    prefs.values.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// `null` removes the key.
#[tauri::command]
pub fn set_pref(key: String, value: Value, prefs: State<'_, Prefs>) -> Result<(), String> {
    if key.is_empty() || key.len() > MAX_KEY {
        return Err("La clave de preferencia no es válida.".into());
    }
    let size = serde_json::to_vec(&value).map_err(|error| error.to_string())?.len();
    if size > MAX_VALUE_BYTES {
        return Err("La preferencia es demasiado grande.".into());
    }
    let mut values = prefs.values.lock().unwrap_or_else(|e| e.into_inner());
    let previous = if value.is_null() { values.remove(&key) } else { values.insert(key.clone(), value) };
    let total = serde_json::to_vec(&*values).map_err(|error| error.to_string())?.len();
    let result = if total > MAX_TOTAL_BYTES {
        Err("Las preferencias ocupan demasiado espacio.".to_string())
    } else {
        store::save(&prefs.path, &*values).map_err(|error| format!("No se pudieron guardar las preferencias: {error}"))
    };
    if result.is_err() {
        match previous { Some(old) => { values.insert(key, old); } None => { values.remove(&key); } }
    }
    result
}
