use std::sync::{Arc, atomic::{AtomicU8, AtomicU64, Ordering}};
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

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action { Toggle, Previous, Next }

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
    app: AppHandle,
    shared: Arc<SharedState>,
}

impl SessionHooks {
    fn attach(session: Session, changes: &Arc<Changes>, app: &AppHandle, shared: &Arc<SharedState>) -> WinResult<Self> {
        let generation = changes.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let mut hooks = Self {
            session, metadata: None, playback: None, app: app.clone(), shared: shared.clone(),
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
                                let old = (media.playing, media.can_play_pause, media.can_previous, media.can_next);
                                if old == playback { return false; }
                                (media.playing, media.can_play_pause, media.can_previous, media.can_next) = playback;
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
                let _ = request.reply.send(result);
                changes.signal(PLAYBACK);
            }
        }
    }
    Ok(())
}

fn read_playback(session: &Session) -> WinResult<(bool, bool, bool, bool)> {
    let info = session.GetPlaybackInfo()?;
    let controls = info.Controls()?;
    let playing = info.PlaybackStatus()? == PlaybackStatus::Playing;
    let toggle = controls.IsPlayPauseToggleEnabled()?
        || if playing { controls.IsPauseEnabled()? } else { controls.IsPlayEnabled()? };
    Ok((playing, toggle, controls.IsPreviousEnabled()?, controls.IsNextEnabled()?))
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
    let (playing, can_play_pause, can_previous, can_next) = read_playback(session)?;
    Ok(Media { title, artist, album, artwork, playing, can_play_pause, can_previous, can_next })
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
