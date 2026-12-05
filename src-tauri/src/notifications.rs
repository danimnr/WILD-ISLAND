// Windows notification viewer (tab "Avisos").
//
// Source: Windows.UI.Notifications.Management.UserNotificationListener, the only public API.
// Experiment on this unpackaged Win32 exe (MTA and STA, before/after RequestAccessAsync):
//   - GetAccessStatus / RequestAccessAsync -> Allowed, GetNotificationsAsync(Toast) works,
//     AppInfo().DisplayInfo().DisplayName() and the toast text bindings are readable;
//   - NotificationChanged(handler) FAILS with HRESULT 0x80070490 (E_NOTFOUND): the change event
//     needs package identity, which this exe does not have. There is therefore no push signal.
//   - AppDisplayInfo.GetLogo returned a null interface, so no app icons are offered.
// Hence the frontend polls list() ONLY while the tab is visible (see src/tabs/notifications.ts);
// there is no background polling. Notification content is read only when access is Allowed.

use std::{
    collections::{HashMap, HashSet},
    error::Error,
    sync::{mpsc, Arc},
    thread,
};

use serde::Serialize;
use tauri::{AppHandle, Manager, State};
use tokio::sync::oneshot;
use windows::{
    core::w,
    UI::Notifications::{
        Management::{UserNotificationListener, UserNotificationListenerAccessStatus},
        NotificationKinds, UserNotification,
    },
    Win32::{
        System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED},
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    },
};

use crate::state::SharedState;

/// Newest notifications returned to the UI (Action Center can hold many more).
const MAX_ITEMS: usize = 100;
/// Milliseconds between 1601-01-01 (Windows DateTime epoch) and 1970-01-01.
const EPOCH_DIFF_MS: i64 = 11_644_473_600_000;
#[derive(Clone, Serialize)]
pub struct NotificationItem {
    pub id: u32,
    pub app_id: String,
    pub app_name: String,
    pub title: String,
    pub body: String,
    /// Creation time, milliseconds since the Unix epoch.
    pub created_ms: i64,
}

#[derive(Serialize)]
pub struct ListReply {
    /// "allowed" | "denied" | "unspecified". Items are only read when "allowed".
    pub status: &'static str,
    /// Notifications present in Windows (may exceed `items.len()`).
    pub total: usize,
    pub items: Vec<NotificationItem>,
}

type Reply<T> = oneshot::Sender<Result<T, String>>;

enum Request {
    List(Reply<ListReply>),
    Remove(Vec<u32>, Reply<()>),
    Clear(Reply<()>),
}

pub struct NotificationsState {
    requests: mpsc::Sender<Request>,
}

pub fn init(app: &AppHandle, shared: &Arc<SharedState>) -> Result<(), Box<dyn Error>> {
    let (requests, receiver) = mpsc::channel();
    app.manage(NotificationsState { requests });
    let app = app.clone();
    let shared = shared.clone();
    thread::Builder::new()
        .name("wi-notifications".into())
        .spawn(move || {
            // WinRT `.get()` blocks: dedicated MTA thread, asleep (recv) between requests.
            if let Err(error) = unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
                shared.report(&app, format!("No se pudo iniciar el servicio de avisos de Windows: {error}"));
                return;
            }
            let mut worker = Worker { listener: None, cache: HashMap::new(), apps: HashMap::new() };
            while let Ok(request) = receiver.recv() {
                match request {
                    Request::List(reply) => { let _ = reply.send(worker.list()); }
                    Request::Remove(ids, reply) => { let _ = reply.send(worker.remove(&ids)); }
                    Request::Clear(reply) => { let _ = reply.send(worker.clear()); }
                }
            }
        })?;
    Ok(())
}

struct Worker {
    listener: Option<UserNotificationListener>,
    /// Immutable per notification Id: content is read once, not on every refresh.
    cache: HashMap<u32, NotificationItem>,
    apps: HashMap<String, String>,
}

impl Worker {
    fn listener(&mut self) -> Result<UserNotificationListener, String> {
        if let Some(listener) = &self.listener {
            return Ok(listener.clone());
        }
        let listener = UserNotificationListener::Current()
            .map_err(|e| format!("No se pudo abrir el servicio de notificaciones de Windows: {e}"))?;
        self.listener = Some(listener.clone());
        Ok(listener)
    }

    fn list(&mut self) -> Result<ListReply, String> {
        let listener = self.listener()?;
        let mut status = listener
            .GetAccessStatus()
            .map_err(|e| format!("No se pudo comprobar el acceso a las notificaciones: {e}"))?;
        if status == UserNotificationListenerAccessStatus::Unspecified {
            status = listener
                .RequestAccessAsync()
                .and_then(|operation| operation.get())
                .map_err(|e| format!("No se pudo solicitar el acceso a las notificaciones: {e}"))?;
        }
        if status != UserNotificationListenerAccessStatus::Allowed {
            // Never read content without access; drop anything cached earlier.
            self.cache.clear();
            let status = if status == UserNotificationListenerAccessStatus::Denied { "denied" } else { "unspecified" };
            return Ok(ListReply { status, total: 0, items: Vec::new() });
        }

        let notifications = listener
            .GetNotificationsAsync(NotificationKinds::Toast)
            .and_then(|operation| operation.get())
            .map_err(|e| format!("No se pudieron leer las notificaciones de Windows: {e}"))?;

        let mut present = HashSet::new();
        let mut items = Vec::new();
        for notification in &notifications {
            let Ok(id) = notification.Id() else { continue };
            present.insert(id);
            if !self.cache.contains_key(&id) {
                let item = self.read(&notification, id);
                self.cache.insert(id, item);
            }
            items.push(self.cache[&id].clone());
        }
        self.cache.retain(|id, _| present.contains(id));

        let total = items.len();
        items.sort_by(|a, b| b.created_ms.cmp(&a.created_ms).then(b.id.cmp(&a.id)));
        items.truncate(MAX_ITEMS);
        Ok(ListReply { status: "allowed", total, items })
    }

    fn read(&mut self, notification: &UserNotification, id: u32) -> NotificationItem {
        // A missing AppInfo/text is legitimate (null interface, Error(S_OK) in windows 0.58): leave empty.
        let (app_id, app_name) = match notification.AppInfo() {
            Ok(info) => {
                let app_id = info.AppUserModelId().map(|s| s.to_string()).unwrap_or_default();
                let name = match self.apps.get(&app_id) {
                    Some(name) => name.clone(),
                    None => {
                        let name = info
                            .DisplayInfo()
                            .and_then(|display| display.DisplayName())
                            .map(|s| s.to_string())
                            .unwrap_or_default();
                        self.apps.insert(app_id.clone(), name.clone());
                        name
                    }
                };
                (app_id, name)
            }
            Err(_) => (String::new(), String::new()),
        };

        let mut texts: Vec<String> = Vec::new();
        if let Ok(bindings) = notification.Notification().and_then(|n| n.Visual()).and_then(|v| v.Bindings()) {
            for binding in &bindings {
                if let Ok(elements) = binding.GetTextElements() {
                    for element in &elements {
                        if let Ok(text) = element.Text() {
                            let text = text.to_string();
                            if !text.trim().is_empty() { texts.push(text); }
                        }
                    }
                }
                if !texts.is_empty() { break; }
            }
        }
        let mut texts = texts.into_iter();
        let title = texts.next().unwrap_or_default();
        let body = texts.collect::<Vec<_>>().join("\n");

        let created_ms = notification
            .CreationTime()
            .map(|time| filetime_ticks_to_unix_ms(time.UniversalTime))
            .unwrap_or(0);
        NotificationItem { id, app_id, app_name, title, body, created_ms }
    }

    fn remove(&mut self, ids: &[u32]) -> Result<(), String> {
        let listener = self.listener()?;
        let mut first_error = None;
        for id in ids {
            self.cache.remove(id);
            if let Err(error) = listener.RemoveNotification(*id) {
                first_error.get_or_insert(format!("No se pudo borrar la notificación: {error}"));
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    fn clear(&mut self) -> Result<(), String> {
        let listener = self.listener()?;
        self.cache.clear();
        listener
            .ClearNotifications()
            .map_err(|e| format!("No se pudieron borrar las notificaciones: {e}"))
    }
}

/// Windows `DateTime.UniversalTime` (100 ns ticks since 1601-01-01 UTC) to Unix milliseconds.
fn filetime_ticks_to_unix_ms(ticks: i64) -> i64 {
    ticks / 10_000 - EPOCH_DIFF_MS
}

async fn ask<T>(
    state: &State<'_, NotificationsState>,
    build: impl FnOnce(Reply<T>) -> Request,
) -> Result<T, String> {
    const UNAVAILABLE: &str = "El servicio de avisos de Windows no está disponible.";
    let (reply, response) = oneshot::channel();
    state.requests.send(build(reply)).map_err(|_| UNAVAILABLE.to_string())?;
    response.await.map_err(|_| UNAVAILABLE.to_string())?
}

#[tauri::command]
pub async fn notifications_list(state: State<'_, NotificationsState>) -> Result<ListReply, String> {
    ask(&state, Request::List).await
}

#[tauri::command]
pub async fn notifications_remove(ids: Vec<u32>, state: State<'_, NotificationsState>) -> Result<(), String> {
    ask(&state, |reply| Request::Remove(ids, reply)).await
}

#[tauri::command]
pub async fn notifications_clear(state: State<'_, NotificationsState>) -> Result<(), String> {
    ask(&state, Request::Clear).await
}

#[tauri::command]
pub fn notifications_open_settings() -> Result<(), String> {
    let result = unsafe { ShellExecuteW(None, w!("open"), w!("ms-settings:privacy-notifications"), None, None, SW_SHOWNORMAL) };
    // ShellExecute reports success with a value greater than 32.
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err("No se pudo abrir Configuración de Windows.".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::filetime_ticks_to_unix_ms;

    #[test]
    fn windows_epoch_maps_to_unix_epoch() {
        // 1970-01-01T00:00:00Z expressed in 100 ns ticks since 1601.
        assert_eq!(filetime_ticks_to_unix_ms(116_444_736_000_000_000), 0);
        // 2026-12-05T00:00:00Z.
        assert_eq!(filetime_ticks_to_unix_ms(116_444_736_000_000_000 + 1_796_428_800 * 10_000_000), 1_796_428_800_000);
    }
}
