use std::sync::Mutex;
use serde::Serialize;
use tauri::{AppHandle, Emitter};

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Snapshot {
    pub media: Option<Media>,
    pub battery: Option<Battery>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Media {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub artwork: Option<String>,
    pub playing: bool,
    pub can_play_pause: bool,
    pub can_previous: bool,
    pub can_next: bool,
    /// Position at the moment the snapshot was read (already extrapolated if playing); None when unknown.
    pub position_ms: Option<u64>,
    /// Track length; None for live streams / unknown.
    pub duration_ms: Option<u64>,
    pub can_seek: bool,
    /// Playback speed (1.0 = normal), used by the UI to interpolate the position.
    pub playback_rate: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
}

#[derive(Default)]
pub struct SharedState {
    pub snapshot: Mutex<Snapshot>,
    pub error: Mutex<Option<String>>,
}

impl SharedState {
    pub fn update(&self, app: &AppHandle, change: impl FnOnce(&mut Snapshot) -> bool) {
        let mut snapshot = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        if change(&mut snapshot) {
            if let Err(error) = app.emit("snapshot", &*snapshot) {
                eprintln!("No se pudo enviar el estado: {error}");
            }
        }
    }

    pub fn set_media(&self, app: &AppHandle, media: Option<Media>) {
        self.update(app, |snapshot| {
            if snapshot.media == media { return false; }
            snapshot.media = media;
            true
        });
    }

    pub fn report(&self, app: &AppHandle, message: impl Into<String>) {
        let message = message.into();
        let mut error = self.error.lock().unwrap_or_else(|e| e.into_inner());
        if error.as_ref() == Some(&message) { return; }
        eprintln!("Wild Island: {message}");
        *error = Some(message);
        if let Err(emit_error) = app.emit("backend-error", error.as_ref().unwrap()) {
            eprintln!("No se pudo enviar el error: {emit_error}");
        }
    }
}
