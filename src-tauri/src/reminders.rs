//! Recordatorios y temporizador de enfoque.
//!
//! Un único hilo planificador duerme hasta el siguiente instante pendiente (recordatorio o fin
//! del temporizador) con `recv_timeout`; solo se despierta por un cambio, por el vencimiento o
//! por un aviso del sistema (reanudación tras suspender, cambio de hora). No hay sondeo.
//! Todas las fechas se guardan como milisegundos UNIX (UTC); las repeticiones se calculan en
//! hora local, de modo que el horario de verano y los fines de mes no desplazan la hora elegida.
use std::{
    collections::HashSet,
    error::Error,
    fs,
    path::PathBuf,
    sync::{mpsc::{self, Receiver, RecvTimeoutError, Sender}, Arc, Mutex, MutexGuard, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use windows::{
    core::w,
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, SYSTEMTIME, WPARAM},
        System::{
            Diagnostics::Debug::MessageBeep,
            LibraryLoader::GetModuleHandleW,
            Time::SystemTimeToTzSpecificLocalTime,
        },
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW,
            MB_ICONASTERISK, MSG, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, WINDOW_EX_STYLE,
            WM_POWERBROADCAST, WM_TIMECHANGE, WNDCLASSW, WS_POPUP,
        },
    },
};

use crate::{state::SharedState, store};

const MS_SECOND: i64 = 1_000;
const MS_MINUTE: i64 = 60_000;
const MS_DAY: i64 = 86_400_000;
const MAX_TEXT_CHARS: usize = 200;
const MAX_ITEMS: usize = 500;
/// Los recordatorios completados se conservan este tiempo para poder deshacer.
const DONE_KEEP_MS: i64 = MS_DAY;
/// Solo si no se pudo crear la ventana de avisos del sistema: revisión de seguridad.
const FALLBACK_GUARD: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------------------------
// Calendario civil y zonas horarias (lógica pura, comprobable)
// ---------------------------------------------------------------------------------------------

/// Días desde 1970-01-01 para una fecha civil (algoritmo de Howard Hinnant).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 { 29 } else { 28 },
    }
}

/// 0 = lunes … 6 = domingo (el 1970-01-01 fue jueves).
fn weekday(days: i64) -> i64 {
    (days + 3).rem_euclid(7)
}

fn is_weekend(days: i64) -> bool {
    weekday(days) >= 5
}

fn now_ms() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(elapsed) => elapsed.as_millis() as i64,
        Err(before) => -(before.duration().as_millis() as i64),
    }
}

/// Zona horaria: diferencia local-UTC vigente en un instante UTC.
trait Zone {
    fn offset_ms(&self, utc_ms: i64) -> i64;
}

/// Zona horaria de Windows (reglas de verano vigentes del sistema).
struct LocalZone;

impl Zone for LocalZone {
    fn offset_ms(&self, utc_ms: i64) -> i64 {
        let seconds = utc_ms.div_euclid(MS_SECOND);
        let days = seconds.div_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        if !(1601..=30_000).contains(&year) { return 0; }
        let rest = seconds.rem_euclid(86_400);
        let universal = SYSTEMTIME {
            wYear: year as u16,
            wMonth: month as u16,
            wDayOfWeek: 0,
            wDay: day as u16,
            wHour: (rest / 3_600) as u16,
            wMinute: (rest % 3_600 / 60) as u16,
            wSecond: (rest % 60) as u16,
            wMilliseconds: 0,
        };
        let mut local = SYSTEMTIME::default();
        if unsafe { SystemTimeToTzSpecificLocalTime(None, &universal, &mut local) }.is_err() { return 0; }
        let local_days = days_from_civil(i64::from(local.wYear), i64::from(local.wMonth), i64::from(local.wDay));
        let local_seconds = local_days * 86_400
            + i64::from(local.wHour) * 3_600 + i64::from(local.wMinute) * 60 + i64::from(local.wSecond);
        (local_seconds - seconds) * MS_SECOND
    }
}

/// Instante UTC de una hora de pared local. Hora repetida (fin de verano): la primera.
/// Hora inexistente (inicio de verano): se desplaza hacia delante la duración del salto.
fn local_to_utc(zone: &dyn Zone, local_ms: i64) -> i64 {
    let before = zone.offset_ms(local_ms - MS_DAY);
    let after = zone.offset_ms(local_ms + MS_DAY);
    let mut best: Option<i64> = None;
    for offset in [before, after] {
        let utc = local_ms - offset;
        if utc + zone.offset_ms(utc) == local_ms {
            best = Some(best.map_or(utc, |current| current.min(utc)));
        }
    }
    best.unwrap_or(local_ms - before)
}

/// Día del mes y minuto del día locales de un instante: anclas de la repetición.
fn anchors(zone: &dyn Zone, utc_ms: i64) -> (i64, i64) {
    let local = utc_ms + zone.offset_ms(utc_ms);
    let (_, _, day) = civil_from_days(local.div_euclid(MS_DAY));
    (day, local.rem_euclid(MS_DAY) / MS_MINUTE)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Repeat {
    #[default]
    None,
    Daily,
    Weekdays,
    Weekly,
    Monthly,
}

/// Siguiente ocurrencia estrictamente posterior a `after`. Conserva la hora local anclada
/// (`anchor_min`) y, en mensual, el día anclado recortado al fin de mes (31 → 28/29/30).
fn next_occurrence(zone: &dyn Zone, due: i64, repeat: Repeat, anchor_day: i64, anchor_min: i64, after: i64) -> Option<i64> {
    if repeat == Repeat::None { return None; }
    let due_days = (due + zone.offset_ms(due)).div_euclid(MS_DAY);
    let after_days = (after + zone.offset_ms(after)).div_euclid(MS_DAY);
    let (due_year, due_month, _) = civil_from_days(due_days);
    let (after_year, after_month, _) = civil_from_days(after_days);

    let mut cursor = due_days;
    let mut month_index = due_year * 12 + (due_month - 1);
    // Salto aproximado cerca de `after` para no iterar años de ocurrencias perdidas.
    let behind = after_days - 2 - due_days;
    if behind > 0 {
        match repeat {
            Repeat::Daily => cursor += behind,
            Repeat::Weekly | Repeat::Weekdays => cursor += behind / 7 * 7,
            Repeat::Monthly => month_index = (after_year * 12 + (after_month - 1) - 1).max(month_index),
            Repeat::None => {}
        }
    }
    for _ in 0..10_000 {
        let days = match repeat {
            Repeat::Daily => { cursor += 1; cursor }
            Repeat::Weekly => { cursor += 7; cursor }
            Repeat::Weekdays => {
                cursor += 1;
                while is_weekend(cursor) { cursor += 1; }
                cursor
            }
            Repeat::Monthly => {
                month_index += 1;
                let (year, month) = (month_index.div_euclid(12), month_index.rem_euclid(12) + 1);
                days_from_civil(year, month, anchor_day.min(days_in_month(year, month)))
            }
            Repeat::None => return None,
        };
        let candidate = local_to_utc(zone, days * MS_DAY + anchor_min * MS_MINUTE);
        if candidate > after { return Some(candidate); }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Modelo y reglas de los recordatorios
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Reminder {
    id: u64,
    text: String,
    /// Instante programado de la ocurrencia actual.
    due: i64,
    #[serde(default)]
    repeat: Repeat,
    #[serde(default)]
    anchor_day: i64,
    #[serde(default)]
    anchor_min: i64,
    #[serde(default)]
    done: bool,
    #[serde(default)]
    done_at: Option<i64>,
    /// Aplazamiento vigente: sustituye a `due` como instante de aviso.
    #[serde(default)]
    snooze_until: Option<i64>,
}

impl Reminder {
    fn alert_at(&self) -> i64 {
        self.snooze_until.unwrap_or(self.due)
    }

    /// Fija una nueva hora: recalcula anclas, descarta el aplazamiento y evita fines de semana
    /// en la repetición «laborables».
    fn set_due(&mut self, zone: &dyn Zone, due: i64) {
        self.due = due;
        self.snooze_until = None;
        let (day, minute) = anchors(zone, due);
        self.anchor_day = day;
        self.anchor_min = minute;
        self.normalize(zone);
    }

    fn normalize(&mut self, zone: &dyn Zone) {
        if self.repeat != Repeat::Weekdays { return; }
        let local = self.due + zone.offset_ms(self.due);
        let mut days = local.div_euclid(MS_DAY);
        if !is_weekend(days) { return; }
        while is_weekend(days) { days += 1; }
        self.due = local_to_utc(zone, days * MS_DAY + self.anchor_min * MS_MINUTE);
    }

    /// «Hecho»: la puntual se archiva; la repetida pasa a su próxima ocurrencia futura
    /// (saltando también la actual si aún no había vencido).
    fn complete(&mut self, zone: &dyn Zone, now: i64) {
        self.snooze_until = None;
        let base = self.due.max(now);
        match next_occurrence(zone, self.due, self.repeat, self.anchor_day, self.anchor_min, base) {
            Some(next) => self.due = next,
            None => {
                self.done = true;
                self.done_at = Some(now);
            }
        }
    }

    fn snooze(&mut self, now: i64, minutes: u32) {
        self.snooze_until = Some(now + i64::from(minutes) * MS_MINUTE);
    }
}

/// Recordatorios activos cuyo instante de aviso ya llegó y que aún no se han avisado.
fn due_ids(items: &[Reminder], fired: &HashSet<u64>, now: i64) -> Vec<u64> {
    items.iter()
        .filter(|item| !item.done && !fired.contains(&item.id) && item.alert_at() <= now)
        .map(|item| item.id)
        .collect()
}

/// Próximo instante en que habrá que despertar por recordatorios.
fn next_deadline(items: &[Reminder], fired: &HashSet<u64>) -> Option<i64> {
    items.iter()
        .filter(|item| !item.done && !fired.contains(&item.id))
        .map(Reminder::alert_at)
        .min()
}

fn prune(items: &mut Vec<Reminder>, now: i64) {
    items.retain(|item| !item.done || item.done_at.map_or(false, |at| now - at < DONE_KEEP_MS));
}

// ---------------------------------------------------------------------------------------------
// Temporizador de enfoque
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TimerPhase {
    Idle,
    Running,
    Paused,
    Finished,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TimerStatus {
    state: TimerPhase,
    label: String,
    total_ms: i64,
    remaining_ms: i64,
    /// Instante UNIX de finalización mientras corre.
    end_at: Option<i64>,
}

#[derive(Clone, Debug)]
struct Timer {
    phase: TimerPhase,
    label: String,
    total_ms: i64,
    /// Válido en Idle/Paused.
    remaining_ms: i64,
    end_at: i64,
}

impl Timer {
    fn new() -> Self {
        let total_ms = 25 * MS_MINUTE;
        Timer { phase: TimerPhase::Idle, label: "Enfoque".into(), total_ms, remaining_ms: total_ms, end_at: 0 }
    }

    /// Reanuda si está en pausa y no se pide duración; en otro caso empieza de cero.
    fn start(&mut self, now: i64, seconds: Option<u32>, label: Option<String>) -> Result<(), String> {
        if let Some(seconds) = seconds {
            if !(1..=86_400).contains(&seconds) {
                return Err("La duración debe estar entre 1 segundo y 24 horas.".into());
            }
        }
        match (self.phase, seconds) {
            (TimerPhase::Running, None) => return Ok(()),
            (TimerPhase::Paused, None) => {
                self.end_at = now + self.remaining_ms;
                self.phase = TimerPhase::Running;
                return Ok(());
            }
            _ => {}
        }
        if let Some(seconds) = seconds { self.total_ms = i64::from(seconds) * MS_SECOND; }
        if let Some(label) = label {
            let label = label.trim();
            if !label.is_empty() { self.label = label.chars().take(40).collect(); }
        }
        self.remaining_ms = self.total_ms;
        self.end_at = now + self.total_ms;
        self.phase = TimerPhase::Running;
        Ok(())
    }

    fn pause(&mut self, now: i64) {
        if self.phase != TimerPhase::Running { return; }
        self.remaining_ms = (self.end_at - now).max(0);
        self.phase = TimerPhase::Paused;
    }

    fn reset(&mut self) {
        self.phase = TimerPhase::Idle;
        self.remaining_ms = self.total_ms;
    }

    /// Devuelve true en el instante en que termina.
    fn tick(&mut self, now: i64) -> bool {
        if self.phase == TimerPhase::Running && now >= self.end_at {
            self.phase = TimerPhase::Finished;
            self.remaining_ms = 0;
            return true;
        }
        false
    }

    fn deadline(&self) -> Option<i64> {
        (self.phase == TimerPhase::Running).then_some(self.end_at)
    }

    fn status(&self, now: i64) -> TimerStatus {
        let running = self.phase == TimerPhase::Running;
        TimerStatus {
            state: self.phase,
            label: self.label.clone(),
            total_ms: self.total_ms,
            remaining_ms: if running { (self.end_at - now).max(0) } else { self.remaining_ms },
            end_at: running.then_some(self.end_at),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Estado compartido, persistencia y comandos
// ---------------------------------------------------------------------------------------------

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    next_id: u64,
    #[serde(default)]
    items: Vec<Reminder>,
}

struct Data {
    next_id: u64,
    items: Vec<Reminder>,
    /// Avisados y pendientes de «Hecho»/«Posponer» (solo en memoria: al reiniciar vuelven a avisar).
    fired: HashSet<u64>,
    timer: Timer,
}

#[derive(Clone, Serialize)]
pub struct ReminderView {
    id: u64,
    text: String,
    due: i64,
    repeat: Repeat,
    done: bool,
    snooze_until: Option<i64>,
    alerting: bool,
}

#[derive(Clone, Serialize)]
pub struct ReminderDue {
    /// 0 para el temporizador.
    id: u64,
    /// "reminder" | "timer"
    kind: &'static str,
    text: String,
    due: i64,
    repeat: Repeat,
}

#[derive(Default, Deserialize)]
pub struct Patch {
    text: Option<String>,
    due: Option<i64>,
    repeat: Option<Repeat>,
    done: Option<bool>,
}

enum Msg {
    Wake,
}

pub struct RemindersState {
    inner: Arc<Inner>,
}

struct Inner {
    app: AppHandle,
    shared: Arc<SharedState>,
    path: PathBuf,
    data: Mutex<Data>,
    wake: Sender<Msg>,
}

static SYSTEM_WAKE: OnceLock<Sender<Msg>> = OnceLock::new();

impl Data {
    fn view(&self, item: &Reminder) -> ReminderView {
        ReminderView {
            id: item.id,
            text: item.text.clone(),
            due: item.due,
            repeat: item.repeat,
            done: item.done,
            snooze_until: item.snooze_until,
            alerting: self.fired.contains(&item.id),
        }
    }

    fn views(&self) -> Vec<ReminderView> {
        self.items.iter().map(|item| self.view(item)).collect()
    }

    fn item_mut(&mut self, id: u64) -> Result<&mut Reminder, String> {
        self.items.iter_mut().find(|item| item.id == id)
            .ok_or_else(|| "Ese recordatorio ya no existe.".to_string())
    }

    fn due_payload(item: &Reminder) -> ReminderDue {
        ReminderDue { id: item.id, kind: "reminder", text: item.text.clone(), due: item.due, repeat: item.repeat }
    }

    fn timer_payload(&self) -> ReminderDue {
        ReminderDue {
            id: 0,
            kind: "timer",
            text: format!("{}: tiempo terminado", self.timer.label),
            due: self.timer.end_at,
            repeat: Repeat::None,
        }
    }
}

fn clean_text(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() { return Err("Escribe un texto para el recordatorio.".into()); }
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(format!("El texto es demasiado largo (máximo {MAX_TEXT_CHARS} caracteres)."));
    }
    Ok(text.to_string())
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Data> {
        self.data.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn emit<S: Serialize + Clone>(&self, event: &str, payload: &S) {
        if let Err(error) = self.app.emit(event, payload) {
            eprintln!("No se pudo enviar el evento {event}: {error}");
        }
    }

    fn persist(&self, data: &Data) -> Result<(), String> {
        let file = File { next_id: data.next_id, items: data.items.clone() };
        store::save(&self.path, &file).map_err(|error| {
            let message = format!("No se pudieron guardar los recordatorios: {error}");
            self.shared.report(&self.app, message.clone());
            message
        })
    }

    /// Aplica un cambio, lo guarda, avisa al planificador y a la interfaz.
    fn mutate<R>(&self, change: impl FnOnce(&mut Data, i64) -> Result<R, String>) -> Result<R, String> {
        let (result, views) = {
            let mut data = self.lock();
            let now = now_ms();
            let result = change(&mut data, now)?;
            prune(&mut data.items, now);
            let live: HashSet<u64> = data.items.iter().map(|item| item.id).collect();
            data.fired.retain(|id| live.contains(id));
            self.persist(&data)?;
            (result, data.views())
        };
        let _ = self.wake.send(Msg::Wake);
        self.emit("reminders-changed", &views);
        Ok(result)
    }

    fn view_of(data: &Data, id: u64) -> Result<ReminderView, String> {
        data.items.iter().find(|item| item.id == id).map(|item| data.view(item))
            .ok_or_else(|| "Ese recordatorio ya no existe.".to_string())
    }

    fn timer_change(&self, change: impl FnOnce(&mut Timer, i64) -> Result<(), String>) -> Result<TimerStatus, String> {
        let status = {
            let mut data = self.lock();
            let now = now_ms();
            change(&mut data.timer, now)?;
            data.timer.status(now)
        };
        let _ = self.wake.send(Msg::Wake);
        self.emit("timer-state", &status);
        Ok(status)
    }

    /// Dispara lo vencido y devuelve cuánto esperar hasta el siguiente instante pendiente.
    fn tick(&self) -> Option<Duration> {
        let (alerts, changed, timer_status, views, deadline, now) = {
            let mut data = self.lock();
            let now = now_ms();
            let ids = due_ids(&data.items, &data.fired, now);
            let mut alerts = Vec::new();
            for id in &ids {
                if let Some(item) = data.items.iter().find(|item| item.id == *id) {
                    alerts.push(Data::due_payload(item));
                }
                data.fired.insert(*id);
            }
            let timer_finished = data.timer.tick(now);
            if timer_finished { alerts.push(data.timer_payload()); }
            let deadline = [next_deadline(&data.items, &data.fired), data.timer.deadline()]
                .into_iter().flatten().min();
            let timer_status = timer_finished.then(|| data.timer.status(now));
            let views = (!ids.is_empty()).then(|| data.views());
            (alerts, !ids.is_empty(), timer_status, views, deadline, now)
        };
        if changed {
            if let Some(views) = &views { self.emit("reminders-changed", views); }
        }
        if let Some(status) = &timer_status { self.emit("timer-state", status); }
        // Los datos se sincronizan en todas las islas; solo una presenta el aviso y reproduce sonido.
        let target = crate::desktop::presentation_window(&self.app);
        for alert in &alerts {
            self.emit("reminder-due", alert);
            if let Some(target) = &target {
                if let Err(error) = self.app.emit_to(target, "reminder-present", alert) {
                    eprintln!("No se pudo presentar el recordatorio: {error}");
                }
            }
        }
        deadline.map(|at| Duration::from_millis((at - now).max(1) as u64))
    }
}

fn run_scheduler(inner: Arc<Inner>, receiver: Receiver<Msg>, guard: Option<Duration>) {
    loop {
        let wait = inner.tick();
        let outcome = match (wait, guard) {
            (Some(wait), Some(guard)) => receiver.recv_timeout(wait.min(guard)),
            (Some(wait), None) => receiver.recv_timeout(wait),
            (None, Some(guard)) => receiver.recv_timeout(guard),
            (None, None) => receiver.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        if matches!(outcome, Err(RecvTimeoutError::Disconnected)) { return; }
    }
}

// ---------------------------------------------------------------------------------------------
// Ventana oculta: avisos del sistema (reanudación, cambio de hora) sin ganchos globales
// ---------------------------------------------------------------------------------------------

unsafe extern "system" fn system_window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let resumed = message == WM_POWERBROADCAST
        && (wparam.0 == PBT_APMRESUMEAUTOMATIC as usize || wparam.0 == PBT_APMRESUMESUSPEND as usize);
    if resumed || message == WM_TIMECHANGE {
        if let Some(sender) = SYSTEM_WAKE.get() { let _ = sender.send(Msg::Wake); }
        return LRESULT(1);
    }
    DefWindowProcW(hwnd, message, wparam, lparam)
}

fn run_system_window(ready: Sender<Result<(), String>>) {
    let created = unsafe {
        let module = match GetModuleHandleW(None) {
            Ok(module) => module,
            Err(error) => { let _ = ready.send(Err(error.to_string())); return; }
        };
        let class = WNDCLASSW {
            lpfnWndProc: Some(system_window_proc),
            hInstance: HINSTANCE(module.0),
            lpszClassName: w!("WildIslandReminderEvents"),
            ..Default::default()
        };
        RegisterClassW(&class);
        CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("WildIslandReminderEvents"), w!("Wild Island recordatorios"),
            WS_POPUP, 0, 0, 0, 0, None, None, HINSTANCE(module.0), None,
        )
    };
    match created {
        Ok(_) => { let _ = ready.send(Ok(())); }
        Err(error) => { let _ = ready.send(Err(error.to_string())); return; }
    }
    let mut message = MSG::default();
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            DispatchMessageW(&message);
        }
    }
}

pub fn init(app: &AppHandle, shared: &Arc<SharedState>) -> Result<(), Box<dyn Error>> {
    let path = store::path(app, "reminders.json")?;
    let file: File = match store::load(&path) {
        Ok(file) => file,
        Err(error) => {
            // Archivo dañado: se aparta (no se pierde ni se sobrescribe) y se avisa.
            let _ = fs::rename(&path, path.with_extension("corrupt.json"));
            shared.report(app, format!("No se pudo leer la lista de recordatorios (se ha apartado el archivo dañado): {error}"));
            File::default()
        }
    };
    let mut items = file.items;
    prune(&mut items, now_ms());
    let next_id = items.iter().map(|item| item.id).max().unwrap_or(0).max(file.next_id) + 1;

    let (wake, receiver) = mpsc::channel();
    let inner = Arc::new(Inner {
        app: app.clone(),
        shared: shared.clone(),
        path,
        data: Mutex::new(Data { next_id, items, fired: HashSet::new(), timer: Timer::new() }),
        wake: wake.clone(),
    });
    app.manage(RemindersState { inner: inner.clone() });

    let _ = SYSTEM_WAKE.set(wake);
    let (ready_sender, ready_receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("reminders-events".into())
        .spawn(move || run_system_window(ready_sender))?;
    let guard = match ready_receiver.recv_timeout(Duration::from_secs(2)) {
        Ok(Ok(())) => None,
        other => {
            let detail = match other { Ok(Err(error)) => error, _ => "sin respuesta".into() };
            shared.report(app, format!("Los recordatorios no podrán detectar la reanudación del equipo ({detail}); se revisarán cada 30 s."));
            Some(FALLBACK_GUARD)
        }
    };
    std::thread::Builder::new()
        .name("reminders-scheduler".into())
        .spawn(move || run_scheduler(inner, receiver, guard))?;
    Ok(())
}

#[tauri::command]
pub fn reminders_list(state: State<'_, RemindersState>) -> Vec<ReminderView> {
    state.inner.lock().views()
}

#[tauri::command]
pub fn reminders_add(state: State<'_, RemindersState>, text: String, due: i64, repeat: Repeat) -> Result<ReminderView, String> {
    let text = clean_text(&text)?;
    state.inner.mutate(|data, _| {
        if data.items.len() >= MAX_ITEMS {
            return Err(format!("Has alcanzado el máximo de {MAX_ITEMS} recordatorios."));
        }
        let id = data.next_id;
        data.next_id += 1;
        let mut item = Reminder {
            id, text, due, repeat, anchor_day: 0, anchor_min: 0, done: false, done_at: None, snooze_until: None,
        };
        item.set_due(&LocalZone, due);
        data.items.push(item);
        Inner::view_of(data, id)
    })
}

#[tauri::command]
pub fn reminders_update(state: State<'_, RemindersState>, id: u64, patch: Patch) -> Result<ReminderView, String> {
    let text = patch.text.as_deref().map(clean_text).transpose()?;
    state.inner.mutate(|data, now| {
        let mut rearm = false;
        let mut undone = false;
        let item = data.item_mut(id)?;
        if let Some(text) = text { item.text = text; }
        if let Some(repeat) = patch.repeat {
            if repeat != item.repeat { item.repeat = repeat; item.normalize(&LocalZone); rearm = true; }
        }
        if let Some(due) = patch.due {
            item.set_due(&LocalZone, due);
            rearm = true;
        }
        match patch.done {
            Some(true) if !item.done => { item.done = true; item.done_at = Some(now); }
            Some(false) if item.done => { item.done = false; item.done_at = None; undone = true; }
            _ => {}
        }
        // Deshacer un vencido no debe volver a avisar al instante: queda marcado como vencido.
        let silent = undone && item.alert_at() <= now;
        if rearm || undone { data.fired.remove(&id); }
        if silent { data.fired.insert(id); }
        Inner::view_of(data, id)
    })
}

#[tauri::command]
pub fn reminders_remove(state: State<'_, RemindersState>, id: u64) -> Result<(), String> {
    state.inner.mutate(|data, _| {
        let before = data.items.len();
        data.items.retain(|item| item.id != id);
        if data.items.len() == before { return Err("Ese recordatorio ya no existe.".to_string()); }
        Ok(())
    })
}

#[tauri::command]
pub fn reminders_done(state: State<'_, RemindersState>, id: u64) -> Result<ReminderView, String> {
    state.inner.mutate(|data, now| {
        data.item_mut(id)?.complete(&LocalZone, now);
        data.fired.remove(&id);
        Inner::view_of(data, id)
    })
}

#[tauri::command]
pub fn reminders_snooze(state: State<'_, RemindersState>, id: u64, minutes: u32) -> Result<ReminderView, String> {
    if !(1..=1_440).contains(&minutes) {
        return Err("El aplazamiento debe estar entre 1 minuto y 24 horas.".into());
    }
    state.inner.mutate(|data, now| {
        data.item_mut(id)?.snooze(now, minutes);
        data.fired.remove(&id);
        Inner::view_of(data, id)
    })
}

/// Avisos vigentes sin atender (la interfaz puede cargarse después del evento).
#[tauri::command]
pub fn reminders_pending(state: State<'_, RemindersState>) -> Vec<ReminderDue> {
    let data = state.inner.lock();
    let mut pending: Vec<ReminderDue> = data.items.iter()
        .filter(|item| !item.done && data.fired.contains(&item.id))
        .map(Data::due_payload)
        .collect();
    pending.sort_by_key(|alert| alert.due);
    if data.timer.phase == TimerPhase::Finished { pending.push(data.timer_payload()); }
    pending
}

#[tauri::command]
pub fn reminders_beep() {
    let _ = unsafe { MessageBeep(MB_ICONASTERISK) };
}

#[tauri::command]
pub fn timer_start(state: State<'_, RemindersState>, seconds: Option<u32>, label: Option<String>) -> Result<TimerStatus, String> {
    state.inner.timer_change(|timer, now| timer.start(now, seconds, label))
}

#[tauri::command]
pub fn timer_pause(state: State<'_, RemindersState>) -> Result<TimerStatus, String> {
    state.inner.timer_change(|timer, now| { timer.pause(now); Ok(()) })
}

#[tauri::command]
pub fn timer_reset(state: State<'_, RemindersState>) -> Result<TimerStatus, String> {
    state.inner.timer_change(|timer, _| { timer.reset(); Ok(()) })
}

#[tauri::command]
pub fn timer_status(state: State<'_, RemindersState>) -> TimerStatus {
    state.inner.lock().timer.status(now_ms())
}

// ---------------------------------------------------------------------------------------------
// Pruebas
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3_600_000;

    /// Este de EE. UU.: verano del 2.º domingo de marzo (02:00) al 1.er domingo de noviembre (02:00).
    struct Eastern;

    fn nth_sunday(year: i64, month: i64, n: i64) -> i64 {
        let first = days_from_civil(year, month, 1);
        first + (6 - weekday(first)).rem_euclid(7) + 7 * (n - 1)
    }

    impl Zone for Eastern {
        fn offset_ms(&self, utc: i64) -> i64 {
            let (year, _, _) = civil_from_days(utc.div_euclid(MS_DAY));
            let spring = nth_sunday(year, 3, 2) * MS_DAY + 7 * HOUR; // 02:00 EST
            let fall = nth_sunday(year, 11, 1) * MS_DAY + 6 * HOUR; // 02:00 EDT
            if utc >= spring && utc < fall { -4 * HOUR } else { -5 * HOUR }
        }
    }

    struct Utc;
    impl Zone for Utc {
        fn offset_ms(&self, _: i64) -> i64 { 0 }
    }

    fn at(zone: &dyn Zone, year: i64, month: i64, day: i64, hour: i64, minute: i64) -> i64 {
        local_to_utc(zone, days_from_civil(year, month, day) * MS_DAY + (hour * 60 + minute) * MS_MINUTE)
    }

    /// (año, mes, día, hora, minuto) locales.
    fn local(zone: &dyn Zone, utc: i64) -> (i64, i64, i64, i64, i64) {
        let local = utc + zone.offset_ms(utc);
        let (year, month, day) = civil_from_days(local.div_euclid(MS_DAY));
        let minutes = local.rem_euclid(MS_DAY) / MS_MINUTE;
        (year, month, day, minutes / 60, minutes % 60)
    }

    fn next(zone: &dyn Zone, due: i64, repeat: Repeat, after: i64) -> i64 {
        let (day, minute) = anchors(zone, due);
        next_occurrence(zone, due, repeat, day, minute, after).expect("próxima ocurrencia")
    }

    fn reminder(zone: &dyn Zone, id: u64, due: i64, repeat: Repeat) -> Reminder {
        let mut item = Reminder {
            id, text: format!("r{id}"), due, repeat, anchor_day: 0, anchor_min: 0, done: false, done_at: None, snooze_until: None,
        };
        item.set_due(zone, due);
        item
    }

    #[test]
    fn civil_round_trip_and_weekday() {
        for days in [-800_000, -1, 0, 1, 11_016, 19_000, 2_932_896] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(weekday(0), 3); // jueves
        assert_eq!(civil_from_days(days_from_civil(2028, 2, 29)), (2028, 2, 29));
    }

    #[test]
    fn dst_gap_shifts_forward_and_overlap_takes_first() {
        // 2026-03-08 02:30 no existe en Nueva York: pasa a 03:30 de verano.
        let gap = at(&Eastern, 2026, 3, 8, 2, 30);
        assert_eq!(local(&Eastern, gap), (2026, 3, 8, 3, 30));
        // 2026-11-01 01:30 ocurre dos veces: se toma la primera (verano, UTC-4).
        let overlap = at(&Eastern, 2026, 11, 1, 1, 30);
        assert_eq!(Eastern.offset_ms(overlap), -4 * HOUR);
        assert_eq!(local(&Eastern, overlap), (2026, 11, 1, 1, 30));
    }

    #[test]
    fn daily_keeps_wall_time_across_dst() {
        let due = at(&Eastern, 2026, 3, 7, 2, 30);
        let (day, minute) = anchors(&Eastern, due);
        let gap_day = next_occurrence(&Eastern, due, Repeat::Daily, day, minute, due).unwrap();
        assert_eq!(local(&Eastern, gap_day), (2026, 3, 8, 3, 30)); // hora inexistente: se desplaza
        // La ancla evita arrastrar el desplazamiento: al día siguiente vuelve a las 02:30.
        let after_gap = next_occurrence(&Eastern, gap_day, Repeat::Daily, day, minute, gap_day).unwrap();
        assert_eq!(local(&Eastern, after_gap), (2026, 3, 9, 2, 30));

        let evening = at(&Eastern, 2026, 10, 31, 20, 0);
        let across_fall = next(&Eastern, evening, Repeat::Daily, evening);
        assert_eq!(local(&Eastern, across_fall), (2026, 11, 1, 20, 0));
        assert_eq!(across_fall - evening, 25 * HOUR);
    }

    #[test]
    fn weekly_keeps_wall_time_across_dst() {
        let due = at(&Eastern, 2026, 3, 5, 9, 0);
        let following = next(&Eastern, due, Repeat::Weekly, due);
        assert_eq!(local(&Eastern, following), (2026, 3, 12, 9, 0));
        assert_eq!(following - due, 7 * MS_DAY - HOUR);
    }

    #[test]
    fn monthly_clamps_to_month_end_without_drifting() {
        let jan31 = at(&Utc, 2027, 1, 31, 9, 0);
        let (day, minute) = anchors(&Utc, jan31);
        assert_eq!((day, minute), (31, 540));
        let feb = next_occurrence(&Utc, jan31, Repeat::Monthly, day, minute, jan31).unwrap();
        assert_eq!(local(&Utc, feb), (2027, 2, 28, 9, 0));
        let mar = next_occurrence(&Utc, feb, Repeat::Monthly, day, minute, feb).unwrap();
        assert_eq!(local(&Utc, mar), (2027, 3, 31, 9, 0));
        let apr = next_occurrence(&Utc, mar, Repeat::Monthly, day, minute, mar).unwrap();
        assert_eq!(local(&Utc, apr), (2027, 4, 30, 9, 0));

        let leap = at(&Utc, 2028, 1, 31, 9, 0);
        assert_eq!(local(&Utc, next(&Utc, leap, Repeat::Monthly, leap)), (2028, 2, 29, 9, 0));
        let december = at(&Utc, 2026, 12, 15, 8, 0);
        assert_eq!(local(&Utc, next(&Utc, december, Repeat::Monthly, december)), (2027, 1, 15, 8, 0));
    }

    #[test]
    fn weekdays_skip_weekends() {
        // 2026-03-06 es viernes.
        let friday = at(&Utc, 2026, 3, 6, 8, 0);
        assert_eq!(local(&Utc, next(&Utc, friday, Repeat::Weekdays, friday)), (2026, 3, 9, 8, 0));
        let monday = at(&Utc, 2026, 3, 9, 8, 0);
        assert_eq!(local(&Utc, next(&Utc, monday, Repeat::Weekdays, monday)), (2026, 3, 10, 8, 0));
        // Un sábado elegido con «laborables» se normaliza al lunes.
        let saturday = at(&Utc, 2026, 3, 7, 8, 0);
        let item = reminder(&Utc, 1, saturday, Repeat::Weekdays);
        assert_eq!(local(&Utc, item.due), (2026, 3, 9, 8, 0));
    }

    #[test]
    fn no_repeat_has_no_next_occurrence() {
        let due = at(&Utc, 2026, 3, 6, 8, 0);
        assert_eq!(next_occurrence(&Utc, due, Repeat::None, 6, 480, due), None);
    }

    #[test]
    fn next_occurrence_is_strictly_in_the_future_after_long_absence() {
        let due = at(&Utc, 2020, 1, 31, 9, 0);
        let now = at(&Utc, 2026, 6, 15, 12, 0);
        assert_eq!(local(&Utc, next(&Utc, due, Repeat::Daily, now)), (2026, 6, 16, 9, 0));
        assert_eq!(local(&Utc, next(&Utc, due, Repeat::Monthly, now)), (2026, 6, 30, 9, 0));
        // 2020-01-31 fue viernes: la semanal cae en viernes; el 2026-06-19 es el siguiente.
        assert_eq!(local(&Utc, next(&Utc, due, Repeat::Weekly, now)), (2026, 6, 19, 9, 0));
        // 2026-06-15 es lunes y ya pasaron las 09:00 (son las 12:00): toca el martes.
        assert_eq!(local(&Utc, next(&Utc, due, Repeat::Weekdays, now)), (2026, 6, 16, 9, 0));
        // Antes de la hora de hoy, hoy mismo sigue siendo la siguiente.
        let early = at(&Utc, 2026, 6, 15, 7, 0);
        assert_eq!(local(&Utc, next(&Utc, due, Repeat::Daily, early)), (2026, 6, 15, 9, 0));
        // Estrictamente posterior: con `after` exacto se pasa a la siguiente.
        let exact = at(&Utc, 2026, 6, 15, 9, 0);
        assert_eq!(local(&Utc, next(&Utc, due, Repeat::Daily, exact)), (2026, 6, 16, 9, 0));
    }

    #[test]
    fn done_advances_repeating_and_archives_single() {
        let now = at(&Utc, 2026, 6, 15, 12, 0);
        let mut daily = reminder(&Utc, 1, at(&Utc, 2026, 6, 15, 9, 0), Repeat::Daily);
        daily.complete(&Utc, now);
        assert_eq!(local(&Utc, daily.due), (2026, 6, 16, 9, 0));
        assert!(!daily.done);

        // Aún no vencido: «Hecho» salta esta ocurrencia.
        let mut upcoming = reminder(&Utc, 2, at(&Utc, 2026, 6, 15, 18, 0), Repeat::Daily);
        upcoming.complete(&Utc, now);
        assert_eq!(local(&Utc, upcoming.due), (2026, 6, 16, 18, 0));

        let mut single = reminder(&Utc, 3, at(&Utc, 2026, 6, 15, 9, 0), Repeat::None);
        single.complete(&Utc, now);
        assert!(single.done);
        assert_eq!(single.done_at, Some(now));
    }

    #[test]
    fn snooze_moves_alert_time_and_rearms() {
        let now = at(&Utc, 2026, 6, 15, 12, 0);
        let mut item = reminder(&Utc, 1, now - MS_MINUTE, Repeat::None);
        let mut fired = HashSet::new();
        assert_eq!(due_ids(std::slice::from_ref(&item), &fired, now), vec![1]);
        fired.insert(1);
        assert!(due_ids(std::slice::from_ref(&item), &fired, now).is_empty());

        item.snooze(now, 10);
        fired.remove(&1);
        assert_eq!(item.alert_at(), now + 10 * MS_MINUTE);
        assert!(due_ids(std::slice::from_ref(&item), &fired, now + 9 * MS_MINUTE).is_empty());
        assert_eq!(next_deadline(std::slice::from_ref(&item), &fired), Some(now + 10 * MS_MINUTE));
        assert_eq!(due_ids(std::slice::from_ref(&item), &fired, now + 10 * MS_MINUTE), vec![1]);
        // `due` original intacto (una repetida seguirá su calendario).
        assert_eq!(item.due, now - MS_MINUTE);
    }

    #[test]
    fn resume_catch_up_fires_everything_due_once() {
        let slept_from = at(&Utc, 2026, 6, 15, 22, 0);
        let items = vec![
            reminder(&Utc, 1, slept_from + 2 * HOUR, Repeat::None),
            reminder(&Utc, 2, slept_from + 5 * HOUR, Repeat::Daily),
            reminder(&Utc, 3, slept_from + 20 * HOUR, Repeat::None),
        ];
        let mut fired = HashSet::new();
        let resume = slept_from + 8 * HOUR;
        assert_eq!(next_deadline(&items, &fired), Some(slept_from + 2 * HOUR));
        assert_eq!(due_ids(&items, &fired, resume), vec![1, 2]);
        fired.extend([1, 2]);
        assert!(due_ids(&items, &fired, resume).is_empty());
        assert_eq!(next_deadline(&items, &fired), Some(slept_from + 20 * HOUR));
        // Reloj adelantado y retrasado: el cálculo solo depende de la hora de pared.
        assert!(due_ids(&items, &HashSet::new(), slept_from).is_empty());
        let mut done = items.clone();
        done[2].done = true;
        assert_eq!(next_deadline(&done, &fired), None);
    }

    #[test]
    fn done_reminders_are_pruned_after_a_day() {
        let now = at(&Utc, 2026, 6, 15, 12, 0);
        let mut recent = reminder(&Utc, 1, now, Repeat::None);
        recent.done = true;
        recent.done_at = Some(now - HOUR);
        let mut old = reminder(&Utc, 2, now, Repeat::None);
        old.done = true;
        old.done_at = Some(now - 2 * MS_DAY);
        let mut items = vec![recent, old, reminder(&Utc, 3, now, Repeat::None)];
        prune(&mut items, now);
        assert_eq!(items.iter().map(|item| item.id).collect::<Vec<_>>(), vec![1, 3]);
    }

    #[test]
    fn timer_state_machine() {
        let mut timer = Timer::new();
        let t0 = 1_000_000;
        assert_eq!(timer.status(t0).remaining_ms, 25 * MS_MINUTE);
        assert!(timer.start(t0, Some(0), None).is_err());
        timer.start(t0, Some(300), Some("Descanso".into())).unwrap();
        assert_eq!(timer.deadline(), Some(t0 + 300_000));
        assert_eq!(timer.status(t0 + 100_000).remaining_ms, 200_000);
        assert!(!timer.tick(t0 + 299_999));

        timer.pause(t0 + 100_000);
        assert_eq!(timer.phase, TimerPhase::Paused);
        assert_eq!(timer.deadline(), None);
        assert_eq!(timer.status(t0 + 900_000).remaining_ms, 200_000);
        assert!(!timer.tick(t0 + 900_000));

        timer.start(t0 + 1_000_000, None, None).unwrap(); // reanuda
        assert_eq!(timer.deadline(), Some(t0 + 1_200_000));
        assert!(timer.tick(t0 + 1_200_000));
        assert_eq!(timer.phase, TimerPhase::Finished);
        assert!(!timer.tick(t0 + 1_300_000)); // termina una sola vez
        assert_eq!(timer.status(t0).remaining_ms, 0);

        timer.reset();
        assert_eq!(timer.status(t0).remaining_ms, 300_000); // conserva el último preajuste
        assert_eq!(timer.label, "Descanso");
        // Empieza de nuevo con la misma duración si no se indica otra.
        timer.start(t0, None, None).unwrap();
        assert_eq!(timer.deadline(), Some(t0 + 300_000));
    }

    #[test]
    fn timer_ended_during_sleep_finishes_on_resume() {
        let mut timer = Timer::new();
        timer.start(0, Some(60), None).unwrap();
        assert!(timer.tick(8 * 3_600_000));
        assert_eq!(timer.phase, TimerPhase::Finished);
    }
}
