//! Small atomic JSON persistence in the app config directory, shared by feature modules.
use std::{fs, io, path::{Path, PathBuf}};
use serde::{de::DeserializeOwned, Serialize};
use tauri::{AppHandle, Manager};

/// `%APPDATA%/personal.wild-island.desktop/<file>`.
pub fn path(app: &AppHandle, file: &str) -> io::Result<PathBuf> {
    app.path().app_config_dir()
        .map(|directory| directory.join(file))
        .map_err(|error| io::Error::other(error.to_string()))
}

/// Missing file => `T::default()`. A corrupt file is an error (never silently discarded).
pub fn load<T: DeserializeOwned + Default>(path: &Path) -> io::Result<T> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {error}", path.display()))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error),
    }
}

/// Write to a temporary file and replace atomically.
pub fn save<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    if let Some(directory) = path.parent() { fs::create_dir_all(directory)?; }
    let bytes = serde_json::to_vec(value).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, bytes)?;
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(())
}
