//! UI preferences are isolated by stable monitor identity. Legacy prefs.json is
//! the migration seed; data owned by native feature services remains shared.
use std::{collections::BTreeMap, path::PathBuf, sync::{Arc, Mutex}};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tauri::{AppHandle, Manager, State, WebviewWindow};
use crate::{desktop, state::SharedState, store};

const MAX_KEY: usize = 64;
const MAX_VALUE_BYTES: usize = 64 * 1024;
const MAX_TOTAL_BYTES: usize = 512 * 1024;

#[derive(Default, Deserialize, Serialize)]
struct MonitorPrefs {
    profiles: BTreeMap<String, Map<String, Value>>,
}

impl MonitorPrefs {
    fn profile(&mut self, monitor: &str, legacy: &Map<String, Value>) -> &mut Map<String, Value> {
        self.profiles.entry(monitor.to_owned()).or_insert_with(|| legacy.clone())
    }
}

pub struct Prefs {
    path: PathBuf,
    legacy: Map<String, Value>,
    values: Mutex<MonitorPrefs>,
}

pub fn init(app: &AppHandle, _shared: &Arc<SharedState>) -> Result<(), Box<dyn std::error::Error>> {
    let legacy: Map<String, Value> = store::load(&store::path(app, "prefs.json")?)
        .map_err(|error| std::io::Error::new(error.kind(), format!("No se pudieron cargar las preferencias anteriores: {error}")))?;
    let path = store::path(app, "monitor-prefs.json")?;
    let values: MonitorPrefs = store::load(&path)
        .map_err(|error| std::io::Error::new(error.kind(), format!("No se pudieron cargar las preferencias por monitor: {error}")))?;
    app.manage(Prefs { path, legacy, values: Mutex::new(values) });
    Ok(())
}

#[tauri::command]
pub fn get_prefs(window: WebviewWindow, prefs: State<'_, Prefs>) -> Result<Map<String, Value>, String> {
    let monitor = desktop::monitor_id_for_window(window.app_handle(), window.label())?;
    let mut values = prefs.values.lock().unwrap_or_else(|e| e.into_inner());
    let is_new = !values.profiles.contains_key(&monitor);
    let profile = values.profile(&monitor, &prefs.legacy).clone();
    if is_new {
        if let Err(error) = store::save(&prefs.path, &*values) {
            values.profiles.remove(&monitor);
            return Err(format!("No se pudieron migrar las preferencias de este monitor: {error}"));
        }
    }
    Ok(profile)
}

/// `null` removes a key from the invoking monitor only.
#[tauri::command]
pub fn set_pref(window: WebviewWindow, key: String, value: Value, prefs: State<'_, Prefs>) -> Result<(), String> {
    if key.is_empty() || key.len() > MAX_KEY {
        return Err("La clave de preferencia no es válida.".into());
    }
    let size = serde_json::to_vec(&value).map_err(|error| error.to_string())?.len();
    if size > MAX_VALUE_BYTES {
        return Err("La preferencia es demasiado grande.".into());
    }
    let monitor = desktop::monitor_id_for_window(window.app_handle(), window.label())?;
    let mut values = prefs.values.lock().unwrap_or_else(|e| e.into_inner());
    let profile = values.profile(&monitor, &prefs.legacy);
    let previous = if value.is_null() { profile.remove(&key) } else { profile.insert(key.clone(), value) };
    let total = serde_json::to_vec(profile).map_err(|error| error.to_string())?.len();
    let result = if total > MAX_TOTAL_BYTES {
        Err("Las preferencias de este monitor ocupan demasiado espacio.".into())
    } else {
        store::save(&prefs.path, &*values).map_err(|error| format!("No se pudieron guardar las preferencias de este monitor: {error}"))
    };
    if result.is_err() {
        let profile = values.profile(&monitor, &prefs.legacy);
        match previous { Some(old) => { profile.insert(key, old); } None => { profile.remove(&key); } }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn monitor_preferences_are_independent_and_legacy_seed_is_unchanged() {
        let legacy = Map::from_iter([("ui.openDelay".into(), json!(140)), ("ui.tabsHidden".into(), json!(["music"]))]);
        let mut prefs = MonitorPrefs::default();
        prefs.profile("display-a", &legacy).insert("ui.openDelay".into(), json!(600));
        prefs.profile("display-a", &legacy).remove("ui.tabsHidden");
        assert_eq!(prefs.profile("display-b", &legacy)["ui.openDelay"], json!(140));
        assert_eq!(prefs.profile("display-b", &legacy)["ui.tabsHidden"], json!(["music"]));
        assert_eq!(prefs.profile("display-a", &legacy)["ui.openDelay"], json!(600));
        assert!(!prefs.profile("display-a", &legacy).contains_key("ui.tabsHidden"));
        assert_eq!(legacy["ui.openDelay"], json!(140));
    }

    #[test]
    fn existing_monitor_profile_does_not_inherit_removed_or_new_legacy_keys() {
        let mut prefs: MonitorPrefs = serde_json::from_value(json!({"profiles":{"a":{"ui.speed":0.6}}})).unwrap();
        let legacy = Map::from_iter([("ui.accent".into(), json!("#ff0000"))]);
        let restored = prefs.profile("a", &legacy);
        assert_eq!(restored["ui.speed"], json!(0.6));
        assert!(!restored.contains_key("ui.accent"));
    }
}
