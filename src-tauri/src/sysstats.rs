//! Estadísticas del sistema (CPU, RAM, GPU, red) para la franja de juego y los widgets.
//!
//! Contrato: `stats_start`/`stats_stop` (referencias por ventana), evento `stats` una vez por
//! segundo mientras exista algún consumidor y `stats_now` (muestra puntual).
//!
//! Un único hilo duerme en una `Condvar` sin consumidores. Cada ventana conserva sus propias
//! referencias (franja y widgets pueden coexistir); destruirla elimina todas sus referencias.

use std::{
    collections::HashMap,
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{FILETIME, ERROR_SUCCESS},
        NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, IF_TYPE_SOFTWARE_LOOPBACK, MIB_IF_TABLE2},
        NetworkManagement::Ndis::IfOperStatusUp,
        System::{
            Performance::{
                PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
                PdhOpenQueryW, PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W,
                PDH_FMT_DOUBLE, PDH_MORE_DATA,
            },
            SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
            Threading::GetSystemTimes,
        },
    },
};

use crate::state::SharedState;

const PERIOD: Duration = Duration::from_secs(1);
/// Una muestra más joven que esto sirve a `stats_now` sin volver a medir.
const FRESH: Duration = Duration::from_millis(1500);
/// Intervalo de la medición puntual cuando no hay muestreador activo.
const ONE_SHOT_WINDOW: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Stats {
    /// 0-100
    pub cpu: f32,
    pub ram_percent: f32,
    pub ram_used_mb: u64,
    pub ram_total_mb: u64,
    /// 0-100, `null` si Windows no ofrece contadores de GPU.
    pub gpu: Option<f32>,
    /// Kilobits por segundo (1 kbps = 1000 bit/s).
    pub net_down_kbps: f32,
    pub net_up_kbps: f32,
}

// ---------------------------------------------------------------------------------------------
// Matemática pura (con pruebas)
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
struct CpuTimes {
    idle: u64,
    /// En Windows el tiempo de kernel incluye el de inactividad.
    kernel: u64,
    user: u64,
}

fn cpu_percent(previous: CpuTimes, current: CpuTimes) -> f32 {
    let idle = current.idle.saturating_sub(previous.idle);
    let total = current.kernel.saturating_sub(previous.kernel) + current.user.saturating_sub(previous.user);
    if total == 0 {
        return 0.0;
    }
    let busy = total.saturating_sub(idle);
    (busy as f64 / total as f64 * 100.0).clamp(0.0, 100.0) as f32
}

/// Contadores acumulados (entrada, salida) en octetos por interfaz.
type NetCounters = HashMap<u64, (u64, u64)>;

/// Kilobits por segundo (bajada, subida). Las interfaces nuevas aportan 0 en su primera lectura
/// y un contador que retrocede (reinicio del adaptador) se descarta en lugar de producir un pico.
fn net_rates(previous: &NetCounters, current: &NetCounters, seconds: f64) -> (f32, f32) {
    if seconds <= 0.0 {
        return (0.0, 0.0);
    }
    let (mut down, mut up) = (0u64, 0u64);
    for (luid, &(input, output)) in current {
        if let Some(&(old_in, old_out)) = previous.get(luid) {
            down = down.saturating_add(input.saturating_sub(old_in));
            up = up.saturating_add(output.saturating_sub(old_out));
        }
    }
    let to_kbps = |octets: u64| (octets as f64 * 8.0 / 1000.0 / seconds) as f32;
    (to_kbps(down), to_kbps(up))
}

/// Utilización de GPU como el Administrador de tareas: por motor se suman los procesos, por
/// adaptador se toma el motor más ocupado y entre adaptadores el más ocupado.
/// Nombre de instancia: `pid_1234_luid_0x00000000_0x0000ABCD_phys_0_eng_0_engtype_3D`.
fn gpu_utilization<'a>(instances: impl IntoIterator<Item = (&'a str, f64)>) -> f32 {
    let mut engines: HashMap<&str, (&str, f64)> = HashMap::new();
    for (name, value) in instances {
        if !value.is_finite() {
            continue;
        }
        let Some(start) = name.find("luid_") else { continue };
        let Some(phys) = name[start..].find("_phys_").map(|i| start + i) else { continue };
        let Some(kind) = name[start..].find("_engtype_").map(|i| start + i) else { continue };
        if kind < phys {
            continue;
        }
        let entry = engines.entry(&name[start..kind]).or_insert((&name[start..phys], 0.0));
        entry.1 += value.max(0.0);
    }
    let mut adapters: HashMap<&str, f64> = HashMap::new();
    for &(adapter, load) in engines.values() {
        let best = adapters.entry(adapter).or_insert(0.0);
        *best = best.max(load);
    }
    adapters.values().fold(0.0f64, |a, &b| a.max(b)).clamp(0.0, 100.0) as f32
}

// ---------------------------------------------------------------------------------------------
// Lecturas de Windows
// ---------------------------------------------------------------------------------------------

fn filetime(value: FILETIME) -> u64 {
    (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime)
}

fn read_cpu_times() -> Result<CpuTimes, String> {
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }
        .map_err(|e| format!("No se pudo leer el uso de la CPU: {e}"))?;
    Ok(CpuTimes { idle: filetime(idle), kernel: filetime(kernel), user: filetime(user) })
}

/// (porcentaje, usada en MB, total en MB)
fn read_memory() -> Result<(f32, u64, u64), String> {
    let mut status = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut status) }.map_err(|e| format!("No se pudo leer el uso de la memoria: {e}"))?;
    let total = status.ullTotalPhys;
    let used = total.saturating_sub(status.ullAvailPhys);
    let percent = if total == 0 { 0.0 } else { (used as f64 / total as f64 * 100.0) as f32 };
    Ok((percent, used / (1024 * 1024), total / (1024 * 1024)))
}

/// Contadores de interfaces físicas operativas. Se excluyen el bucle local, las interfaces
/// virtuales (VPN, vSwitch: su tráfico ya cuenta en el adaptador físico) y las capas de filtro.
fn read_net_counters() -> Result<NetCounters, String> {
    const HARDWARE_INTERFACE: u8 = 1 << 0;
    const FILTER_INTERFACE: u8 = 1 << 1;
    let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    let status = unsafe { GetIfTable2(&mut table) };
    if status != ERROR_SUCCESS || table.is_null() {
        return Err(format!("No se pudo leer el tráfico de red (error {}).", status.0));
    }
    let mut counters = NetCounters::new();
    unsafe {
        let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        for row in rows {
            let flags = row.InterfaceAndOperStatusFlags._bitfield;
            if row.Type == IF_TYPE_SOFTWARE_LOOPBACK
                || row.OperStatus != IfOperStatusUp
                || flags & HARDWARE_INTERFACE == 0
                || flags & FILTER_INTERFACE != 0
            {
                continue;
            }
            counters.insert(row.InterfaceLuid.Value, (row.InOctets, row.OutOctets));
        }
        FreeMibTable(table as *const _);
    }
    Ok(counters)
}

/// Consulta PDH de `\GPU Engine(*)\Utilization Percentage`. Se cierra al soltarla.
struct GpuQuery {
    query: isize,
    counter: isize,
    buffer: Vec<u64>,
}

impl GpuQuery {
    /// `None` si Windows no tiene el conjunto de contadores (sin GPU/WDDM 2.0).
    fn open() -> Option<Self> {
        unsafe {
            let mut query = 0isize;
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0 {
                return None;
            }
            let mut counter = 0isize;
            if PdhAddEnglishCounterW(query, w!("\\GPU Engine(*)\\Utilization Percentage"), 0, &mut counter) != 0
                || PdhCollectQueryData(query) != 0
            {
                PdhCloseQuery(query);
                return None;
            }
            Some(Self { query, counter, buffer: Vec::new() })
        }
    }

    fn read(&mut self) -> Option<f32> {
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            let (mut bytes, mut count) = (0u32, 0u32);
            let status = PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, None);
            if status != PDH_MORE_DATA {
                // Sin instancias activas Windows no devuelve datos: la GPU está ociosa.
                return if status == 0 { Some(0.0) } else { None };
            }
            // Las instancias cambian entre llamadas: se deja margen y se reintenta una vez.
            for _ in 0..2 {
                self.buffer.resize((bytes as usize).div_ceil(8) + 8, 0);
                let mut capacity = (self.buffer.len() * 8) as u32;
                let items = self.buffer.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
                let status =
                    PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut capacity, &mut count, Some(items));
                if status == PDH_MORE_DATA {
                    bytes = capacity;
                    continue;
                }
                if status != 0 {
                    return None;
                }
                let items = std::slice::from_raw_parts(items, count as usize);
                let names: Vec<(String, f64)> = items
                    .iter()
                    .filter(|item| {
                        item.FmtValue.CStatus == PDH_CSTATUS_VALID_DATA || item.FmtValue.CStatus == PDH_CSTATUS_NEW_DATA
                    })
                    .filter_map(|item| {
                        let name = item.szName.to_string().ok()?;
                        Some((name, item.FmtValue.Anonymous.doubleValue))
                    })
                    .collect();
                return Some(gpu_utilization(names.iter().map(|(n, v)| (n.as_str(), *v))));
            }
            None
        }
    }
}

impl Drop for GpuQuery {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.query) };
    }
}

// ---------------------------------------------------------------------------------------------
// Muestreador
// ---------------------------------------------------------------------------------------------

struct Sampler {
    cpu: CpuTimes,
    net: NetCounters,
    at: Instant,
    gpu: Option<GpuQuery>,
}

impl Sampler {
    /// Toma las lecturas base; la primera `sample()` mide desde aquí.
    fn new() -> Result<Self, String> {
        Ok(Self { cpu: read_cpu_times()?, net: read_net_counters()?, at: Instant::now(), gpu: GpuQuery::open() })
    }

    fn sample(&mut self) -> Result<Stats, String> {
        let cpu_now = read_cpu_times()?;
        let net_now = read_net_counters()?;
        let (ram_percent, ram_used_mb, ram_total_mb) = read_memory()?;
        let now = Instant::now();
        let (net_down_kbps, net_up_kbps) = net_rates(&self.net, &net_now, now.duration_since(self.at).as_secs_f64());
        let stats = Stats {
            cpu: cpu_percent(self.cpu, cpu_now),
            ram_percent,
            ram_used_mb,
            ram_total_mb,
            gpu: self.gpu.as_mut().and_then(GpuQuery::read),
            net_down_kbps,
            net_up_kbps,
        };
        self.cpu = cpu_now;
        self.net = net_now;
        self.at = now;
        Ok(stats)
    }
}

// ---------------------------------------------------------------------------------------------
// Estado compartido y comandos
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct Control {
    /// Referencias independientes por ventana (franja y widgets).
    subscribers: Mutex<HashMap<String, u32>>,
    wake: Condvar,
    latest: Mutex<Option<(Instant, Stats)>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct StatsState(Arc<Control>);

pub fn init(app: &AppHandle, shared: &Arc<SharedState>) -> Result<(), Box<dyn std::error::Error>> {
    let control = Arc::new(Control::default());
    app.manage(StatsState(control.clone()));
    let app = app.clone();
    let shared = shared.clone();
    std::thread::Builder::new()
        .name("wi-sysstats".into())
        .spawn(move || run(&app, &shared, &control))?;
    Ok(())
}

fn run(app: &AppHandle, shared: &SharedState, control: &Control) {
    loop {
        // Aparcado: sin CPU hasta que `stats_start` despierte el hilo.
        {
            let mut subscribers = lock(&control.subscribers);
            while subscribers.is_empty() {
                subscribers = control.wake.wait(subscribers).unwrap_or_else(|e| e.into_inner());
            }
        }
        let mut sampler = match Sampler::new() {
            Ok(sampler) => sampler,
            Err(message) => {
                shared.report(app, message);
                // Reintento solo mientras alguien consuma; espera interrumpible.
                wait_period(control);
                continue;
            }
        };
        while wait_period(control) {
            match sampler.sample() {
                Ok(stats) => {
                    *lock(&control.latest) = Some((Instant::now(), stats.clone()));
                    if let Err(error) = app.emit("stats", &stats) {
                        eprintln!("No se pudo enviar las estadísticas: {error}");
                    }
                }
                Err(message) => shared.report(app, message),
            }
        }
        // Sin consumidores: se suelta la consulta PDH y se descarta la última muestra.
        drop(sampler);
        *lock(&control.latest) = None;
    }
}

/// Espera un periodo; devuelve false en cuanto no quedan consumidores.
fn wait_period(control: &Control) -> bool {
    let deadline = Instant::now() + PERIOD;
    let mut subscribers = lock(&control.subscribers);
    loop {
        if subscribers.is_empty() {
            return false;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else {
            return true;
        };
        subscribers = control.wake.wait_timeout(subscribers, remaining).unwrap_or_else(|e| e.into_inner()).0;
    }
}

#[tauri::command]
pub fn stats_start(window: WebviewWindow, state: State<'_, StatsState>) {
    let mut subscribers = lock(&state.0.subscribers);
    let idle = subscribers.is_empty();
    let count = subscribers.entry(window.label().to_string()).or_default();
    *count = count.saturating_add(1);
    if idle {
        state.0.wake.notify_all();
    }
}

#[tauri::command]
pub fn stats_stop(window: WebviewWindow, state: State<'_, StatsState>) {
    let mut subscribers = lock(&state.0.subscribers);
    if let Some(count) = subscribers.get_mut(window.label()) {
        *count = count.saturating_sub(1);
        if *count == 0 {
            subscribers.remove(window.label());
        }
    }
    if subscribers.is_empty() {
        state.0.wake.notify_all();
    }
}

/// El cierre de una isla no debe dejar referencias huérfanas ni detener las otras.
pub fn release_window(app: &AppHandle, label: &str) {
    let Some(state) = app.try_state::<StatsState>() else { return };
    let mut subscribers = lock(&state.0.subscribers);
    subscribers.remove(label);
    if subscribers.is_empty() {
        state.0.wake.notify_all();
    }
}

fn one_shot() -> Result<Stats, String> {
    let mut sampler = Sampler::new()?;
    std::thread::sleep(ONE_SHOT_WINDOW);
    sampler.sample()
}

#[tauri::command]
pub async fn stats_now(state: State<'_, StatsState>) -> Result<Stats, String> {
    if let Some((at, stats)) = lock(&state.0.latest).as_ref() {
        if at.elapsed() < FRESH {
            return Ok(stats.clone());
        }
    }
    tauri::async_runtime::spawn_blocking(one_shot)
        .await
        .map_err(|e| format!("No se pudo medir el sistema: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn times(idle: u64, kernel: u64, user: u64) -> CpuTimes {
        CpuTimes { idle, kernel, user }
    }

    #[test]
    fn cpu_counts_idle_inside_kernel_time() {
        // 100 ticks de kernel (de los cuales 60 inactivos) + 100 de usuario => 140/200 ocupados.
        let value = cpu_percent(times(0, 0, 0), times(60, 100, 100));
        assert!((value - 70.0).abs() < 1e-4, "{value}");
        assert_eq!(cpu_percent(times(5, 10, 10), times(5, 10, 10)), 0.0);
        assert_eq!(cpu_percent(times(0, 0, 0), times(100, 100, 0)), 0.0);
        assert_eq!(cpu_percent(times(0, 0, 0), times(0, 100, 100)), 100.0);
        // Un contador que retrocede no desborda ni supera 100.
        assert!(cpu_percent(times(50, 50, 50), times(10, 10, 10)) <= 100.0);
    }

    #[test]
    fn net_rates_use_deltas_per_interface() {
        let previous: NetCounters = [(1, (1_000, 500)), (2, (10_000, 10_000))].into();
        // 1: +125_000 B entrada, +62_500 salida; 2 retrocede (reinicio): se ignora; 3 es nueva: 0.
        let current: NetCounters = [(1, (126_000, 63_000)), (2, (5, 5)), (3, (9_999_999, 9_999_999))].into();
        let (down, up) = net_rates(&previous, &current, 2.0);
        assert!((down - 500.0).abs() < 1e-3, "{down}");
        assert!((up - 250.0).abs() < 1e-3, "{up}");
        assert_eq!(net_rates(&previous, &current, 0.0), (0.0, 0.0));
    }

    #[test]
    fn gpu_takes_busiest_engine_per_adapter() {
        let a = "luid_0x00000000_0x0000AAAA_phys_0";
        let b = "luid_0x00000000_0x0000BBBB_phys_0";
        let items = [
            (format!("pid_1_{a}_eng_0_engtype_3D"), 30.0),
            (format!("pid_2_{a}_eng_0_engtype_3D"), 25.0), // mismo motor: se suma => 55
            (format!("pid_2_{a}_eng_1_engtype_Copy"), 80.0), // otro motor del mismo adaptador
            (format!("pid_3_{b}_eng_0_engtype_3D"), 10.0),
            ("basura".to_string(), 99.0),
        ];
        let value = gpu_utilization(items.iter().map(|(n, v)| (n.as_str(), *v)));
        assert!((value - 80.0).abs() < 1e-4, "{value}");
        let capped = [(format!("pid_1_{a}_eng_0_engtype_3D"), 70.0), (format!("pid_2_{a}_eng_0_engtype_3D"), 70.0)];
        assert_eq!(gpu_utilization(capped.iter().map(|(n, v)| (n.as_str(), *v))), 100.0);
        assert_eq!(gpu_utilization(std::iter::empty()), 0.0);
    }
}
