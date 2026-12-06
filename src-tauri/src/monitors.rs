use std::mem::size_of;
use serde::Serialize;
use windows::Win32::{
    Devices::Display::{DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
        DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS},
    Foundation::{BOOL, ERROR_INSUFFICIENT_BUFFER, LPARAM, RECT},
    Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW},
    UI::{HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI}, WindowsAndMessaging::MONITORINFOF_PRIMARY},
};

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Monitor {
    pub id: String,
    pub name: String,
    pub device_name: String,
    pub primary: bool,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
}

fn text(value: &[u16]) -> String {
    String::from_utf16_lossy(&value[..value.iter().position(|&unit| unit == 0).unwrap_or(value.len())])
}

unsafe extern "system" fn collect(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    (*(data.0 as *mut Vec<HMONITOR>)).push(monitor);
    BOOL(1)
}

fn active_paths() -> Result<Vec<DISPLAYCONFIG_PATH_INFO>, String> {
    // The buffer can change between the size query and the snapshot on hotplug.
    for _ in 0..4 {
        let (mut path_count, mut mode_count) = (0, 0);
        unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count) }
            .ok().map_err(|error| format!("No se pudo consultar la topología de pantallas: {error}"))?;
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        let result = unsafe { QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut path_count, paths.as_mut_ptr(),
            &mut mode_count, modes.as_mut_ptr(), None) };
        if result == ERROR_INSUFFICIENT_BUFFER { continue; }
        result.ok().map_err(|error| format!("No se pudo enumerar las pantallas activas: {error}"))?;
        paths.truncate(path_count as usize);
        return Ok(paths);
    }
    Err("La conexión de las pantallas está cambiando; vuelve a intentarlo.".into())
}

fn inventory() -> Result<Vec<(Monitor, HMONITOR)>, String> {
    let mut handles = Vec::new();
    unsafe { EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut handles as *mut Vec<HMONITOR> as isize)) }
        .ok().map_err(|error| format!("No se pudo enumerar los monitores: {error}"))?;
    let mut logical = Vec::with_capacity(handles.len());
    for handle in handles {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        unsafe { GetMonitorInfoW(handle, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) }
            .ok().map_err(|error| format!("No se pudo consultar un monitor: {error}"))?;
        logical.push((text(&info.szDevice), info.monitorInfo, handle));
    }
    let mut result = Vec::new();
    for path in active_paths()? {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        source.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        source.header.adapterId = path.sourceInfo.adapterId;
        source.header.id = path.sourceInfo.id;
        let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
        target.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
        target.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
        target.header.adapterId = path.targetInfo.adapterId;
        target.header.id = path.targetInfo.id;
        for header in [&mut source.header, &mut target.header] {
            let status = unsafe { DisplayConfigGetDeviceInfo(header) };
            if status != 0 {
                return Err(format!("No se pudo identificar una pantalla: {}", std::io::Error::from_raw_os_error(status)));
            }
        }
        let device_name = text(&source.viewGdiDeviceName);
        // Unlike DISPLAYn, the target interface identifies the physical device
        // across reordering, primary changes and unplug/replug cycles.
        let id = text(&target.monitorDevicePath).to_ascii_lowercase();
        if id.is_empty() {
            return Err(format!("Windows no proporcionó una identidad persistente para {device_name}."));
        }
        let Some((_, info, handle)) = logical.iter().find(|(device, _, _)| device.eq_ignore_ascii_case(&device_name)) else {
            return Err("La topología de pantallas cambió durante la consulta.".into());
        };
        let (mut dpi_x, mut dpi_y) = (96, 96);
        unsafe { GetDpiForMonitor(*handle, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }
            .map_err(|error| format!("No se pudo consultar la escala de {device_name}: {error}"))?;
        let friendly_name = text(&target.monitorFriendlyDeviceName);
        let display = device_name.strip_prefix(r"\\.\DISPLAY").unwrap_or(&device_name);
        let name = if friendly_name.is_empty() {
            format!("Pantalla {display}")
        } else {
            format!("Pantalla {display} · {friendly_name}")
        };
        let rect = info.rcMonitor;
        result.push((Monitor {
            id, name, device_name,
            primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
            x: rect.left, y: rect.top, width: (rect.right - rect.left) as u32,
            height: (rect.bottom - rect.top) as u32, dpi: dpi_x,
        }, *handle));
    }
    result.sort_by(|(left, _), (right, _)| left.id.cmp(&right.id));
    result.dedup_by(|(left, _), (right, _)| left.id == right.id);
    Ok(result)
}

pub fn enumerate() -> Result<Vec<Monitor>, String> {
    Ok(inventory()?.into_iter().map(|(monitor, _)| monitor).collect())
}

pub fn handle(id: &str) -> Result<HMONITOR, String> {
    inventory()?.into_iter().find(|(monitor, _)| monitor.id == id).map(|(_, handle)| handle)
        .ok_or_else(|| "La pantalla seleccionada ya no está conectada.".into())
}
