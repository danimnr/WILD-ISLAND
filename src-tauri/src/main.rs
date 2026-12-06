#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod appearance;
mod blur;
mod desktop;
mod monitors;
mod media;
mod prefs;
mod state;
mod store;
mod sysstats;
mod mic;
mod reminders;
mod shelf;
mod clipboard;
mod capture;
mod notifications;
mod controls;
// REGISTER-MODS (one `mod name;` per feature module)

use std::sync::Arc;
use tauri::{Manager, State, menu::{Menu, MenuItem}, tray::TrayIconBuilder};
use tokio::sync::{mpsc, oneshot};
use state::{SharedState, Snapshot};

struct Services {
    shared: Arc<SharedState>,
    desktop: Arc<desktop::Desktop>,
    requests: mpsc::Sender<media::Request>,
}

#[tauri::command]
fn get_snapshot(services: State<'_, Services>) -> Snapshot {
    let snapshot = services.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
    snapshot
}

#[tauri::command]
fn get_backend_error(services: State<'_, Services>) -> Option<String> {
    let error = services.shared.error.lock().unwrap_or_else(|e| e.into_inner()).clone();
    error
}

#[tauri::command]
async fn media_action(action: media::Action, services: State<'_, Services>) -> Result<(), String> {
    let (reply, result) = oneshot::channel();
    services.requests.try_send(media::Request { action, reply }).map_err(|error| match error {
        mpsc::error::TrySendError::Full(_) => "Espera a que termine la acción multimedia anterior.".to_string(),
        mpsc::error::TrySendError::Closed(_) => "El servicio multimedia no está disponible.".to_string(),
    })?;
    result.await.map_err(|_| "El servicio multimedia se ha detenido.".to_string())?
}

#[tauri::command]
async fn set_surface_mode(window: tauri::WebviewWindow, mode: desktop::SurfaceMode, services: State<'_, Services>) -> Result<bool, String> {
    let island = services.desktop.island(window.label()).await?;
    island.set_surface_mode(mode).await
}

#[tauri::command]
async fn set_blur_bounds(window: tauri::WebviewWindow, bounds: desktop::BlurBounds, services: State<'_, Services>) -> Result<bool, String> {
    let island = services.desktop.island(window.label()).await?;
    island.set_blur_bounds(bounds).await
}

#[tauri::command]
async fn get_appearance(window: tauri::WebviewWindow, services: State<'_, Services>) -> Result<appearance::Appearance, String> {
    Ok(services.desktop.island(window.label()).await?.appearance())
}

#[tauri::command]
async fn set_appearance(window: tauri::WebviewWindow, appearance: appearance::Appearance, services: State<'_, Services>) -> Result<appearance::Appearance, String> {
    let island = services.desktop.island(window.label()).await?;
    island.set_appearance(appearance).await
}

#[tauri::command]
async fn get_strip(window: tauri::WebviewWindow, services: State<'_, Services>) -> Result<bool, String> {
    Ok(services.desktop.island(window.label()).await?.strip_active())
}

#[tauri::command]
fn get_window_context(window: tauri::WebviewWindow, services: State<'_, Services>) -> Result<desktop::WindowContext, String> {
    services.desktop.context(window.label())
}

#[tauri::command]
fn get_monitors(services: State<'_, Services>) -> Vec<desktop::MonitorInfo> {
    services.desktop.monitors()
}

#[tauri::command]
async fn set_monitor_enabled(app: tauri::AppHandle, monitor_id: String, enabled: bool, services: State<'_, Services>) -> Result<Vec<desktop::MonitorInfo>, String> {
    services.desktop.clone().set_monitor_enabled(app, monitor_id, enabled).await
}

#[tauri::command]
fn quit(app: tauri::AppHandle) { app.exit(0); }

fn main() {
    let result = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![get_snapshot, get_backend_error, media_action,
            set_surface_mode, set_blur_bounds, get_appearance, set_appearance, get_strip, get_window_context,
            get_monitors, set_monitor_enabled, quit,
            prefs::get_prefs, prefs::set_pref,
            sysstats::stats_start, sysstats::stats_stop, sysstats::stats_now,
            mic::mic_state, mic::mic_toggle, mic::mic_hotkey_status, mic::mic_set_hotkey,
            reminders::reminders_list, reminders::reminders_add, reminders::reminders_update, reminders::reminders_remove,
            reminders::reminders_done, reminders::reminders_snooze, reminders::reminders_pending, reminders::reminders_beep,
            reminders::timer_start, reminders::timer_pause, reminders::timer_reset, reminders::timer_status,
            shelf::shelf_list, shelf::shelf_remove, shelf::shelf_clear, shelf::shelf_open, shelf::shelf_reveal, shelf::shelf_thumbnail, shelf::shelf_drag_out, shelf::shelf_get_settings, shelf::shelf_set_settings,
            clipboard::clipboard_list, clipboard::clipboard_settings, clipboard::clipboard_image, clipboard::clipboard_copy, clipboard::clipboard_pin, clipboard::clipboard_remove, clipboard::clipboard_clear, clipboard::clipboard_set_paused, clipboard::clipboard_set_limit,
            capture::capture_screen, capture::capture_open_folder, capture::capture_hide_island, capture::capture_get_settings, capture::snip_start, capture::gamebar_toggle_record, capture::copy_text, capture::color_pick_start, capture::color_pick_cancel,
            notifications::notifications_list, notifications::notifications_remove, notifications::notifications_clear, notifications::notifications_open_settings,
            controls::controls_watch, controls::controls_volume, controls::controls_volume_set, controls::controls_mute_set,
            controls::controls_brightness, controls::controls_brightness_set, controls::controls_radios,
            controls::controls_radio_set, controls::controls_power, controls::controls_power_set,
            // REGISTER-COMMANDS (one `module::command,` per line)
        ])
        .setup(|app| {
            let desktop = Arc::new(desktop::Desktop::new(app.path().app_config_dir()?)
                .map_err(std::io::Error::other)?);
            let shared = Arc::new(SharedState::default());
            let (requests, receiver) = mpsc::channel(8);
            app.manage(Services { shared: shared.clone(), desktop: desktop.clone(), requests });

            let exit = MenuItem::with_id(app, "quit", "Salir de Wild Island", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&exit])?;
            let icon = app.default_window_icon().cloned()
                .ok_or("No se pudo cargar el icono de Wild Island.")?;
            TrayIconBuilder::with_id("wild-island")
                .icon(icon)
                .tooltip("Wild Island")
                .menu(&menu)
                .on_menu_event(|app, event| {
                    if event.id.as_ref() == "quit" { app.exit(0); }
                })
                .build(app)?;

            media::start(app.handle().clone(), shared.clone(), receiver)?;
            prefs::init(app.handle(), &shared)?;
            sysstats::init(app.handle(), &shared)?;
            mic::init(app.handle(), &shared)?;
            reminders::init(app.handle(), &shared)?;
            shelf::init(app.handle(), &shared)?;
            clipboard::init(app.handle(), &shared)?;
            capture::init(app.handle(), &shared)?;
            notifications::init(app.handle(), &shared)?;
            controls::init(app.handle(), &shared)?;
            // REGISTER-INIT (one `module::init(app.handle(), &shared)?;` per feature; runs before desktop::start)
            desktop::start(app.handle().clone(), shared, desktop)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            match event {
                tauri::WindowEvent::CloseRequested { .. } => window.app_handle().exit(0),
                tauri::WindowEvent::Destroyed => {
                    if let Some(services) = window.app_handle().try_state::<Services>() {
                        services.desktop.release_window(window.label());
                    }
                    sysstats::release_window(window.app_handle(), window.label());
                    controls::release_window(window.app_handle(), window.label());
                }
                _ => {}
            }
        })
        .build(tauri::generate_context!())
        .map(|app| app.run(|handle, event| {
            match event {
                // Windows disappearing during topology reconciliation must not
                // quit the tray app; explicit app.exit(0) still exits normally.
                tauri::RunEvent::ExitRequested { code: None, api, .. } => api.prevent_exit(),
                tauri::RunEvent::Exit => {
                    if let Some(services) = handle.try_state::<Services>() { services.desktop.stop(); }
                    if let Some(service) = handle.try_state::<mic::MicService>() { service.shutdown(); }
                }
                _ => {}
            }
        }));
    if let Err(error) = result {
        let message: Vec<u16> = format!("No se pudo iniciar Wild Island.\n\n{error}")
            .encode_utf16().chain(Some(0)).collect();
        unsafe {
            use windows::{core::{w, PCWSTR}, Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK}};
            let _ = MessageBoxW(None, PCWSTR(message.as_ptr()), w!("Wild Island"), MB_OK | MB_ICONERROR);
        }
        std::process::exit(1);
    }
}
