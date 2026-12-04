#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod appearance;
mod desktop;
mod media;
mod state;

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
async fn set_surface_mode(mode: desktop::SurfaceMode, services: State<'_, Services>) -> Result<bool, String> {
    services.desktop.set_surface_mode(mode).await
}

#[tauri::command]
fn get_appearance(services: State<'_, Services>) -> appearance::Appearance {
    services.desktop.appearance()
}

#[tauri::command]
async fn set_appearance(appearance: appearance::Appearance, services: State<'_, Services>) -> Result<appearance::Appearance, String> {
    services.desktop.set_appearance(appearance).await
}

#[tauri::command]
fn quit(app: tauri::AppHandle) { app.exit(0); }

fn main() {
    let result = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![get_snapshot, get_backend_error, media_action,
            set_surface_mode, get_appearance, set_appearance, quit])
        .setup(|app| {
            let window = app.get_webview_window("main")
                .ok_or("No se pudo encontrar la ventana de Wild Island.")?;
            let appearance_path = app.path().app_config_dir()?.join("appearance.json");
            let (desktop, desktop_requests) = desktop::Desktop::new(window.hwnd()?.0 as usize, appearance_path)?;
            let desktop = Arc::new(desktop);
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
            desktop::start(app.handle().clone(), shared, desktop, desktop_requests)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                window.app_handle().exit(0);
            }
        })
        .run(tauri::generate_context!());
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
