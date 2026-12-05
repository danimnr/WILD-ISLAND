use std::{sync::{Arc, atomic::{AtomicU8, AtomicU64, Ordering}}, time::{Instant, SystemTime, UNIX_EPOCH}};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use tauri::AppHandle;
use tokio::sync::{mpsc, oneshot, Notify};
use windows::{
    core::{Error, Result as WinResult},
    Foundation::{EventRegistrationToken, TypedEventHandler},
    Media::Control::{
        GlobalSystemMediaTransportControlsSession as Session,
        GlobalSystemMediaTransportControlsSessionManager as SessionManager,
        GlobalSystemMediaTransportControlsSessionMediaProperties as Properties,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
    },
    Storage::Streams::DataReader,
    Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
};
use crate::state::{Media, SharedState};

const SESSION: u8 = 1;
const METADATA: u8 = 2;
const PLAYBACK: u8 = 4;
const MAX_ARTWORK: u64 = 2 * 1024 * 1024;
const E_POINTER: i32 = 0x80004003_u32 as i32;
const RO_E_CLOSED: i32 = 0x80000013_u32 as i32;

/// 100 ns ticks between 1601-01-01 (WinRT DateTime epoch) and 1970-01-01.
const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
const TICKS_PER_MS: i64 = 10_000;
/// Position drift tolerated before a playback-only update is worth an IPC event.
const POSITION_TOLERANCE_MS: u64 = 1_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action { Toggle, Previous, Next, Seek { position_ms: u64 } }

/// Accepts `"toggle" | "previous" | "next"` and `{ "action": "seek", "position_ms": n }`.
impl<'de> Deserialize<'de> for Action {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "lowercase")]
        enum Simple { Toggle, Previous, Next }
        #[derive(Deserialize)]
        #[serde(rename_all = "lowercase")]
        enum SeekTag { Seek }
        #[derive(Deserialize)]
        struct SeekWire { #[allow(dead_code)] action: SeekTag, position_ms: u64 }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire { Simple(Simple), Seek(SeekWire) }
        Ok(match Wire::deserialize(deserializer)? {
            Wire::Simple(Simple::Toggle) => Action::Toggle,
            Wire::Simple(Simple::Previous) => Action::Previous,
            Wire::Simple(Simple::Next) => Action::Next,
            Wire::Seek(seek) => Action::Seek { position_ms: seek.position_ms },
        })
    }
}

pub struct Request {
    pub action: Action,
    pub reply: oneshot::Sender<Result<(), String>>,
}

#[derive(Default)]
struct Changes {
    flags: AtomicU8,
    generation: AtomicU64,
    wake: Notify,
}

impl Changes {
    fn signal(&self, flags: u8) {
        self.flags.fetch_or(flags, Ordering::Release);
        self.wake.notify_one();
    }

    fn signal_session(&self, generation: u64, flag: u8) {
        if self.generation.load(Ordering::Acquire) == generation {
            self.signal(flag);
        }
    }
}

struct SessionHooks {
    session: Session,
    metadata: Option<EventRegistrationToken>,
    playback: Option<EventRegistrationToken>,
    timeline: Option<EventRegistrationToken>,
    app: AppHandle,
    shared: Arc<SharedState>,
}

impl SessionHooks {
    fn attach(session: Session, changes: &Arc<Changes>, app: &AppHandle, shared: &Arc<SharedState>) -> WinResult<Self> {
        let generation = changes.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let mut hooks = Self {
            session, metadata: None, playback: None, timeline: None, app: app.clone(), shared: shared.clone(),
        };
        let changed = changes.clone();
        hooks.metadata = Some(hooks.session.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
            changed.signal_session(generation, METADATA);
            Ok(())
        }))?);
        let changed = changes.clone();
        hooks.playback = Some(hooks.session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
            changed.signal_session(generation, PLAYBACK);
            Ok(())
        }))?);
        let changed = changes.clone();
        hooks.timeline = Some(hooks.session.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| {
            changed.signal_session(generation, PLAYBACK);
            Ok(())
        }))?);
        Ok(hooks)
    }
}

impl Drop for SessionHooks {
    fn drop(&mut self) {
        if let Some(token) = self.metadata.take() {
            report_removal(self.session.RemoveMediaPropertiesChanged(token), &self.app, &self.shared);
        }
        if let Some(token) = self.playback.take() {
            report_removal(self.session.RemovePlaybackInfoChanged(token), &self.app, &self.shared);
        }
        if let Some(token) = self.timeline.take() {
            report_removal(self.session.RemoveTimelinePropertiesChanged(token), &self.app, &self.shared);
        }
    }
}

struct ManagerHooks {
    manager: SessionManager,
    current: Option<EventRegistrationToken>,
    sessions: Option<EventRegistrationToken>,
    app: AppHandle,
    shared: Arc<SharedState>,
}

impl Drop for ManagerHooks {
    fn drop(&mut self) {
        if let Some(token) = self.current.take() {
            report_removal(self.manager.RemoveCurrentSessionChanged(token), &self.app, &self.shared);
        }
        if let Some(token) = self.sessions.take() {
            report_removal(self.manager.RemoveSessionsChanged(token), &self.app, &self.shared);
        }
    }
}

fn report_removal(result: WinResult<()>, app: &AppHandle, shared: &SharedState) {
    if let Err(error) = result {
        if error.code().0 != RO_E_CLOSED {
            shared.report(app, format!("No se pudo liberar una notificación multimedia: {error}"));
        }
    }
}

pub fn start(app: AppHandle, shared: Arc<SharedState>, requests: mpsc::Receiver<Request>) -> std::io::Result<()> {
    std::thread::Builder::new().name("wild-island-media".into()).spawn(move || {
        // WinRT provider I/O waits on this dedicated MTA thread, never the UI.
        // The channel/notification loop sleeps when there are no events.
        if let Err(error) = unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            shared.report(&app, format!("No se pudo iniciar el servicio multimedia de Windows: {error}"));
            return;
        }
        let result = tauri::async_runtime::block_on(run(&app, &shared, requests));
        if let Err(error) = result {
            shared.set_media(&app, None);
            shared.report(&app, format!("El servicio multimedia de Windows no está disponible: {error}"));
        }
        unsafe { RoUninitialize(); }
    })?;
    Ok(())
}

async fn run(app: &AppHandle, shared: &Arc<SharedState>, mut requests: mpsc::Receiver<Request>) -> WinResult<()> {
    let manager = SessionManager::RequestAsync()?.get()?;
    let changes = Arc::new(Changes::default());
    let mut manager_hooks = ManagerHooks {
        manager, current: None, sessions: None, app: app.clone(), shared: shared.clone(),
    };
    let changed = changes.clone();
    manager_hooks.current = Some(manager_hooks.manager.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
        changed.signal(SESSION);
        Ok(())
    }))?);
    let changed = changes.clone();
    manager_hooks.sessions = Some(manager_hooks.manager.SessionsChanged(&TypedEventHandler::new(move |_, _| {
        changed.signal(SESSION);
        Ok(())
    }))?);
    let mut active: Option<SessionHooks> = None;
    // When the position in the shared snapshot was read (to tell real seeks from normal progress).
    let mut sampled = Instant::now();
    changes.signal(SESSION);

    loop {
        tokio::select! {
            _ = changes.wake.notified() => {
                let mut flags = changes.flags.swap(0, Ordering::AcqRel);
                if flags & SESSION != 0 {
                    let current = match manager_hooks.manager.GetCurrentSession() {
                        Ok(session) => Some(session),
                        // windows 0.58 maps a successful null interface to Error(S_OK).
                        Err(error) if error.code().is_ok() || error.code().0 == E_POINTER => None,
                        Err(error) => {
                            shared.report(app, format!("No se pudo consultar la sesión multimedia: {error}"));
                            None
                        }
                    };
                    if active.as_ref().map(|hooks| &hooks.session) != current.as_ref() {
                        changes.generation.fetch_add(1, Ordering::AcqRel);
                        active = None; // Unregister the old provider before binding the new one.
                        shared.set_media(app, None);
                        if let Some(session) = current {
                            match SessionHooks::attach(session, &changes, app, shared) {
                                Ok(hooks) => { active = Some(hooks); flags |= METADATA | PLAYBACK; }
                                Err(error) => shared.report(app, format!("No se pudieron suscribir los cambios multimedia: {error}")),
                            }
                        }
                    }
                }
                if let Some(hooks) = active.as_ref() {
                    let result = if flags & METADATA != 0 {
                        read_media(&hooks.session, app, shared).map(|media| {
                            // Discard metadata from a provider replaced while its I/O was in flight.
                            if changes.flags.load(Ordering::Acquire) & SESSION == 0 {
                                sampled = Instant::now();
                                shared.set_media(app, Some(media));
                            } else {
                                changes.signal(METADATA);
                            }
                        })
                    } else if flags & PLAYBACK != 0 {
                        read_playback(&hooks.session).map(|playback| {
                            shared.update(app, |snapshot| {
                                let Some(media) = snapshot.media.as_mut() else {
                                    changes.signal(METADATA);
                                    return false;
                                };
                                if media_matches(media, &playback, sampled.elapsed()) { return false; }
                                playback.apply(media);
                                sampled = Instant::now();
                                true
                            });
                        })
                    } else { Ok(()) };
                    if let Err(error) = result {
                        shared.set_media(app, None);
                        shared.report(app, format!("No se pudo leer la sesión multimedia: {error}"));
                        if error.code().0 == RO_E_CLOSED {
                            changes.generation.fetch_add(1, Ordering::AcqRel);
                            active = None;
                        }
                    }
                }
            }
            request = requests.recv() => {
                let Some(request) = request else { break; };
                let result = match active.as_ref() {
                    Some(hooks) => perform(&hooks.session, request.action),
                    None => Err("No hay una sesión multimedia activa.".into()),
                };
                let ok = result.is_ok();
                let _ = request.reply.send(result);
                changes.signal(PLAYBACK);
                if ok && matches!(request.action, Action::Seek { .. }) {
                    // Some providers never raise a timeline event after a seek: re-read once.
                    let later = changes.clone();
                    tauri::async_runtime::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
                        later.signal(PLAYBACK);
                    });
                }
            }
        }
    }
    Ok(())
}

/// Everything GSMTC reports about playback and the timeline at one instant.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Playback {
    playing: bool,
    can_play_pause: bool,
    can_previous: bool,
    can_next: bool,
    position_ms: Option<u64>,
    duration_ms: Option<u64>,
    can_seek: bool,
    rate: f64,
}

impl Playback {
    fn apply(&self, media: &mut Media) {
        media.playing = self.playing;
        media.can_play_pause = self.can_play_pause;
        media.can_previous = self.can_previous;
        media.can_next = self.can_next;
        media.position_ms = self.position_ms;
        media.duration_ms = self.duration_ms;
        media.can_seek = self.can_seek;
        media.playback_rate = self.rate;
    }
}

/// True when `playback` carries nothing the UI could not already derive from `media`
/// by interpolating `elapsed` since it was sampled.
fn media_matches(media: &Media, playback: &Playback, elapsed: std::time::Duration) -> bool {
    if media.playing != playback.playing
        || media.can_play_pause != playback.can_play_pause
        || media.can_previous != playback.can_previous
        || media.can_next != playback.can_next
        || media.duration_ms != playback.duration_ms
        || media.can_seek != playback.can_seek
        || media.playback_rate != playback.rate
    { return false; }
    match (media.position_ms, playback.position_ms) {
        (None, None) => true,
        (Some(old), Some(new)) => {
            let expected = if media.playing { old as f64 + elapsed.as_secs_f64() * 1000.0 * media.playback_rate } else { old as f64 };
            (expected - new as f64).abs() <= POSITION_TOLERANCE_MS as f64
        }
        _ => false,
    }
}

fn read_playback(session: &Session) -> WinResult<Playback> {
    let info = session.GetPlaybackInfo()?;
    let controls = info.Controls()?;
    let playing = info.PlaybackStatus()? == PlaybackStatus::Playing;
    let toggle = controls.IsPlayPauseToggleEnabled()?
        || if playing { controls.IsPauseEnabled()? } else { controls.IsPlayEnabled()? };
    // PlaybackRate is a nullable reference; absent means normal speed.
    let rate = info.PlaybackRate().and_then(|rate| rate.Value()).ok()
        .filter(|rate| rate.is_finite() && *rate > 0.0)
        .unwrap_or(1.0);
    let timeline = session.GetTimelineProperties()?;
    let start = timeline.StartTime()?.Duration;
    let end = timeline.EndTime()?.Duration;
    let length = end.saturating_sub(start);
    let (position_ms, duration_ms) = if length > 0 {
        let mut position = timeline.Position()?.Duration.saturating_sub(start);
        if playing {
            // Position is valid at LastUpdatedTime; carry it to "now".
            let updated = timeline.LastUpdatedTime()?.UniversalTime;
            let now = SystemTime::now().duration_since(UNIX_EPOCH)
                .map(|elapsed| (elapsed.as_nanos() / 100) as i64 + UNIX_EPOCH_TICKS)
                .unwrap_or(0);
            if updated > UNIX_EPOCH_TICKS && now > updated {
                position = position.saturating_add(((now - updated) as f64 * rate) as i64);
            }
        }
        let position = position.clamp(0, length);
        (Some((position / TICKS_PER_MS) as u64), Some((length / TICKS_PER_MS) as u64))
    } else {
        (None, None)
    };
    Ok(Playback {
        playing,
        can_play_pause: toggle,
        can_previous: controls.IsPreviousEnabled()?,
        can_next: controls.IsNextEnabled()?,
        position_ms,
        duration_ms,
        can_seek: duration_ms.is_some() && controls.IsPlaybackPositionEnabled()?,
        rate,
    })
}

fn read_media(session: &Session, app: &AppHandle, shared: &SharedState) -> WinResult<Media> {
    let properties = session.TryGetMediaPropertiesAsync()?.get()?;
    let title = properties.Title()?.to_string();
    let artist = properties.Artist()?.to_string();
    let album = properties.AlbumTitle()?.to_string();
    let artwork = match read_artwork(&properties) {
        Ok(artwork) => artwork,
        Err(error) => {
            shared.report(app, format!("No se pudo cargar la carátula: {error}"));
            None
        }
    };
    let playback = read_playback(session)?;
    Ok(Media {
        title, artist, album, artwork,
        playing: playback.playing,
        can_play_pause: playback.can_play_pause,
        can_previous: playback.can_previous,
        can_next: playback.can_next,
        position_ms: playback.position_ms,
        duration_ms: playback.duration_ms,
        can_seek: playback.can_seek,
        playback_rate: playback.rate,
    })
}

fn read_artwork(properties: &Properties) -> WinResult<Option<String>> {
    let thumbnail = match properties.Thumbnail() {
        Ok(thumbnail) => thumbnail,
        Err(error) if error.code().is_ok() || error.code().0 == E_POINTER => return Ok(None),
        Err(error) => return Err(error),
    };
    let stream = thumbnail.OpenReadAsync()?.get()?;
    let result = (|| {
        let size = stream.Size()?;
        if size == 0 || size > MAX_ARTWORK { return Ok(None); }
        let content_type = stream.ContentType()?.to_string();
        // Never inject active SVG/HTML from an external media provider into the WebView.
        let mime = match content_type.as_str() {
            "image/jpeg" | "image/png" | "image/webp" | "image/gif" | "image/bmp" => content_type.as_str(),
            _ => return Ok(None),
        };
        let input = stream.GetInputStreamAt(0)?;
        let reader = DataReader::CreateDataReader(&input)?;
        let result = (|| {
            let loaded = reader.LoadAsync(size as u32)?.get()?;
            if loaded != size as u32 {
                return Err(Error::new(windows::core::HRESULT(0x80004005_u32 as i32), "La carátula está incompleta."));
            }
            let mut bytes = vec![0_u8; loaded as usize];
            reader.ReadBytes(&mut bytes)?;
            let mut uri = String::with_capacity(32 + bytes.len().div_ceil(3) * 4);
            uri.push_str("data:");
            uri.push_str(mime);
            uri.push_str(";base64,");
            STANDARD.encode_string(&bytes, &mut uri);
            Ok(Some(uri))
        })();
        let close = reader.Close();
        result.and_then(|value| close.map(|_| value))
    })();
    let close = stream.Close();
    result.and_then(|value| close.map(|_| value))
}

fn perform(session: &Session, action: Action) -> Result<(), String> {
    let result = (|| -> WinResult<bool> {
        let info = session.GetPlaybackInfo()?;
        let controls = info.Controls()?;
        let operation = match action {
            Action::Toggle if controls.IsPlayPauseToggleEnabled()? => session.TryTogglePlayPauseAsync()?,
            Action::Toggle if info.PlaybackStatus()? == PlaybackStatus::Playing && controls.IsPauseEnabled()? => session.TryPauseAsync()?,
            Action::Toggle if info.PlaybackStatus()? != PlaybackStatus::Playing && controls.IsPlayEnabled()? => session.TryPlayAsync()?,
            Action::Previous if controls.IsPreviousEnabled()? => session.TrySkipPreviousAsync()?,
            Action::Next if controls.IsNextEnabled()? => session.TrySkipNextAsync()?,
            Action::Seek { position_ms } if controls.IsPlaybackPositionEnabled()? => {
                let timeline = session.GetTimelineProperties()?;
                let start = timeline.StartTime()?.Duration;
                let end = timeline.EndTime()?.Duration;
                let offset = i64::try_from(position_ms).unwrap_or(i64::MAX).saturating_mul(TICKS_PER_MS);
                session.TryChangePlaybackPositionAsync(start.saturating_add(offset).min(end).max(start))?
            }
            _ => return Ok(false),
        };
        operation.get()
    })();
    match result {
        Ok(true) => Ok(()),
        Ok(false) => Err("La aplicación multimedia no permite esta acción en este momento.".into()),
        Err(error) => Err(format!("No se pudo controlar la reproducción: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn media(playing: bool, position_ms: Option<u64>) -> Media {
        Media {
            title: String::new(), artist: String::new(), album: String::new(), artwork: None,
            playing, can_play_pause: true, can_previous: true, can_next: true,
            position_ms, duration_ms: Some(200_000), can_seek: true, playback_rate: 1.0,
        }
    }

    fn playback(playing: bool, position_ms: Option<u64>) -> Playback {
        Playback {
            playing, can_play_pause: true, can_previous: true, can_next: true,
            position_ms, duration_ms: Some(200_000), can_seek: true, rate: 1.0,
        }
    }

    #[test]
    fn action_accepts_legacy_strings_and_seek_object() {
        assert_eq!(serde_json::from_str::<Action>("\"toggle\"").unwrap(), Action::Toggle);
        assert_eq!(serde_json::from_str::<Action>("\"previous\"").unwrap(), Action::Previous);
        assert_eq!(serde_json::from_str::<Action>("\"next\"").unwrap(), Action::Next);
        assert_eq!(
            serde_json::from_str::<Action>(r#"{"action":"seek","position_ms":42500}"#).unwrap(),
            Action::Seek { position_ms: 42_500 },
        );
        assert!(serde_json::from_str::<Action>(r#"{"action":"seek"}"#).is_err());
        assert!(serde_json::from_str::<Action>("\"explode\"").is_err());
    }

    #[test]
    fn progress_is_not_a_change_but_a_seek_is() {
        let old = media(true, Some(10_000));
        // Three seconds later the provider reports the natural progress: nothing to emit.
        assert!(media_matches(&old, &playback(true, Some(13_100)), Duration::from_secs(3)));
        // A jump forward is a real seek.
        assert!(!media_matches(&old, &playback(true, Some(90_000)), Duration::from_secs(3)));
        // Paused media does not advance with time.
        let paused = media(false, Some(10_000));
        assert!(media_matches(&paused, &playback(false, Some(10_300)), Duration::from_secs(30)));
        assert!(!media_matches(&paused, &playback(false, Some(14_000)), Duration::from_secs(30)));
        // Play/pause flips always emit.
        assert!(!media_matches(&old, &playback(false, Some(13_000)), Duration::from_secs(3)));
    }
}
