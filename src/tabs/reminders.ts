import { formatTime, untilNextMinute } from '../format';
import { animateIn, animateOut, ease, keyedList, ms, morphText, motionEnabled, swapContent } from '../motion';
import { prefs } from '../prefs';
import type { TabContext, TabHandle, TabModule } from './types';
import './reminders.css';

// ---------------------------------------------------------------------------------------------
// Tipos del backend (src-tauri/src/reminders.rs)
// ---------------------------------------------------------------------------------------------

type Repeat = 'none' | 'daily' | 'weekdays' | 'weekly' | 'monthly';
type TimerState = 'idle' | 'running' | 'paused' | 'finished';
type Mode = 'focus' | 'break';

interface Reminder {
  id: number;
  text: string;
  due: number;
  repeat: Repeat;
  done: boolean;
  snooze_until: number | null;
  alerting: boolean;
}

interface Alert {
  id: number;
  kind: 'reminder' | 'timer';
  text: string;
  due: number;
  repeat: Repeat;
}

interface TimerStatus {
  state: TimerState;
  label: string;
  total_ms: number;
  remaining_ms: number;
  end_at: number | null;
}

interface Plan { mode: Mode; minutes: number }

const REPEATS: ReadonlyArray<readonly [Repeat, string]> = [
  ['none', 'Una vez'], ['daily', 'Cada día'], ['weekdays', 'Laborables'], ['weekly', 'Cada semana'], ['monthly', 'Cada mes'],
];
const SNOOZES = [5, 10, 15, 30, 60] as const;
const MODE_LABEL: Record<Mode, string> = { focus: 'Enfoque', break: 'Descanso' };
const DEFAULT_MINUTES: Record<Mode, number> = { focus: 25, break: 5 };

const ICON = {
  tab: '<circle cx="12" cy="13" r="7.5"/><path d="M12 9v4.5l2.5 1.5M5 4 2.5 6.5M19 4l2.5 2.5"/>',
  plus: '<path d="M12 5v14M5 12h14"/>',
  minus: '<path d="M5 12h14"/>',
  check: '<path d="m5 12.5 4.5 4.5L19 7.5"/>',
  pencil: '<path d="M4 20h4L19 9l-4-4L4 16z"/><path d="m13.5 6.5 4 4"/>',
  trash: '<path d="M5 7h14"/><path d="M10 11v6M14 11v6"/><path d="M6.5 7l1 12h9l1-12"/><path d="M9.5 7V4.5h5V7"/>',
  repeat: '<path d="M17 3l3 3-3 3"/><path d="M4 11V9.5A3.5 3.5 0 0 1 7.5 6H20"/><path d="M7 21l-3-3 3-3"/><path d="M20 13v1.5a3.5 3.5 0 0 1-3.5 3.5H4"/>',
  calendar: '<rect x="4" y="5" width="16" height="15" rx="3"/><path d="M8 3v4M16 3v4M4 10h16"/>',
  play: '<path class="filled" d="M8 5.5v13l11-6.5z"/>',
  pause: '<rect class="filled" x="7" y="5" width="3.6" height="14" rx="1.2"/><rect class="filled" x="13.4" y="5" width="3.6" height="14" rx="1.2"/>',
  reset: '<path d="M4 12a8 8 0 1 0 2.5-5.8"/><path d="M4 4v4h4"/>',
  back: '<path d="m14.5 6-6 6 6 6"/>',
  prev: '<path d="m14.5 6-6 6 6 6"/>',
  next: '<path d="m9.5 6 6 6-6 6"/>',
  timer: '<circle cx="12" cy="13.5" r="7"/><path d="M12 10v3.5l2.2 1.5"/><path d="M9.5 3h5"/>',
  bell: '<path d="M6 16.5V11a6 6 0 0 1 12 0v5.5l1.5 2h-15z"/><path d="M10 21h4"/>',
} as const;

// ---------------------------------------------------------------------------------------------
// Estado de módulo: vive aunque la pestaña no se haya abierto nunca (start())
// ---------------------------------------------------------------------------------------------

interface Store {
  ctx: TabContext | null;
  reminders: Reminder[];
  loaded: boolean;
  loadError: string;
  alerts: Alert[];
  timer: TimerStatus;
  plan: Plan;
  listeners: Set<() => void>;
}

const store: Store = {
  ctx: null,
  reminders: [],
  loaded: false,
  loadError: '',
  alerts: [],
  timer: { state: 'idle', label: MODE_LABEL.focus, total_ms: 25 * 60_000, remaining_ms: 25 * 60_000, end_at: null },
  plan: { mode: 'focus', minutes: 25 },
  listeners: new Set(),
};

const notify = (): void => { for (const listener of [...store.listeners]) listener(); };

const setting = {
  snooze: (): number => clampInt(store.ctx?.load<unknown>('reminders.snooze', 10), 1, 1440, 10),
  sound: (): boolean => store.ctx?.load<unknown>('reminders.sound', true) !== false,
  minutes: (mode: Mode): number => clampInt(store.ctx?.load<unknown>(`reminders.${mode}`, DEFAULT_MINUTES[mode]), 1, 240, DEFAULT_MINUTES[mode]),
};

function clampInt(value: unknown, min: number, max: number, fallback: number): number {
  return typeof value === 'number' && Number.isFinite(value) ? Math.min(max, Math.max(min, Math.round(value))) : fallback;
}

function messageOf(error: unknown): string {
  if (typeof error === 'string' && error) return error;
  if (error instanceof Error && error.message) return error.message;
  return 'No se pudo completar la acción de recordatorios.';
}

/** Invoca un comando; los errores (ya en español desde Rust) van al aviso de la isla. */
async function call<T = void>(command: string, args?: Record<string, unknown>): Promise<T | undefined> {
  const ctx = store.ctx;
  if (!ctx) return undefined;
  try {
    return await ctx.invoke<T>(command, args);
  } catch (error) {
    ctx.showError(messageOf(error));
    return undefined;
  }
}

/** Comandos sin valor de retorno: true si se ejecutaron. */
async function attempt(command: string, args?: Record<string, unknown>): Promise<boolean> {
  const ctx = store.ctx;
  if (!ctx) return false;
  try {
    await ctx.invoke(command, args);
    return true;
  } catch (error) {
    ctx.showError(messageOf(error));
    return false;
  }
}

const alertKey = (alert: Pick<Alert, 'kind' | 'id'>): string => `${alert.kind}:${alert.id}`;

let pulse: Animation | null = null;
let pulseTimer = 0;
const presentedAlerts = new Set<string>();

/** Atención suave en el botón de la pestaña: unos pulsos y se detiene (sin animación permanente). */
function nudgeBadge(): void {
  window.clearTimeout(pulseTimer);
  pulse?.cancel();
  pulse = null;
  if (!motionEnabled()) return;
  pulseTimer = window.setTimeout(() => {
    const badge = document.querySelector<HTMLElement>('.tab-button[data-tab="reminders"] .tab-badge');
    if (!badge || badge.hidden) return;
    pulse = badge.animate(
      [{ transform: 'scale(1)' }, { transform: 'scale(1.4)' }, { transform: 'scale(1)' }],
      { duration: ms(900), iterations: 4, easing: ease.inOut },
    );
  }, ms(360));
}

function afterAlertsChanged(): void {
  const ctx = store.ctx;
  const count = store.alerts.length;
  ctx?.setBadge('reminders', count > 0 ? String(count) : null);
  const active = new Set(store.alerts.map(alertKey));
  for (const key of presentedAlerts) {
    if (!active.has(key)) presentedAlerts.delete(key);
  }
  ctx?.holdOpen('reminders-alert', presentedAlerts.size > 0);
  if (count === 0) {
    window.clearTimeout(pulseTimer);
    pulse?.cancel();
    pulse = null;
  }
  notify();
}

function pushAlert(alert: Alert): void {
  const key = alertKey(alert);
  const index = store.alerts.findIndex((item) => alertKey(item) === key);
  if (index >= 0) {
    store.alerts[index] = alert;
    notify();
    return;
  }
  store.alerts.push(alert);
  store.alerts.sort((a, b) => (a.kind === b.kind ? a.due - b.due : a.kind === 'timer' ? 1 : -1));
  afterAlertsChanged();
}

/** Presentación dirigida por el coordinador nativo: nunca se ejecuta en las demás islas. */
function presentAlert(alert: Alert): void {
  pushAlert(alert);
  const key = alertKey(alert);
  if (presentedAlerts.has(key)) return;
  presentedAlerts.add(key);
  afterAlertsChanged();
  store.ctx?.expand('reminders');
  nudgeBadge();
  playSound();
}

function playSound(): void {
  if (!setting.sound()) return;
  void store.ctx?.invoke('reminders_beep').catch(() => undefined);
}

function dropAlert(alert: Pick<Alert, 'kind' | 'id'>): Alert | undefined {
  const key = alertKey(alert);
  const index = store.alerts.findIndex((item) => alertKey(item) === key);
  if (index < 0) return undefined;
  const [removed] = store.alerts.splice(index, 1);
  afterAlertsChanged();
  return removed;
}

function onReminders(list: Reminder[]): void {
  store.reminders = list;
  store.loaded = true;
  store.loadError = '';
  const before = store.alerts.length;
  store.alerts = store.alerts.filter((alert) => alert.kind === 'timer'
    || list.some((item) => item.id === alert.id && item.alerting && !item.done));
  if (store.alerts.length !== before) afterAlertsChanged();
  else notify();
}

function onTimer(status: TimerStatus): void {
  const previous = store.timer.state;
  store.timer = status;
  if (previous === 'running' && status.state === 'finished') {
    // Tras un enfoque toca descanso y viceversa.
    const next: Mode = store.plan.mode === 'focus' ? 'break' : 'focus';
    setPlan({ mode: next, minutes: setting.minutes(next) });
  }
  if (status.state !== 'finished') dropAlert({ kind: 'timer', id: 0 });
  notify();
}

function setPlan(plan: Plan): void {
  store.plan = plan;
  store.ctx?.save('reminders.plan', plan);
}

function loadPlan(ctx: TabContext): Plan {
  const saved = ctx.load<unknown>('reminders.plan', null) as Partial<Plan> | null;
  const mode: Mode = saved?.mode === 'break' ? 'break' : 'focus';
  return { mode, minutes: clampInt(saved?.minutes, 1, 1440, setting.minutes(mode)) };
}

async function refresh(): Promise<void> {
  const ctx = store.ctx;
  if (!ctx) return;
  try {
    const [list, timer] = await Promise.all([
      ctx.invoke<Reminder[]>('reminders_list'),
      ctx.invoke<TimerStatus>('timer_status'),
    ]);
    store.timer = timer;
    onReminders(list);
  } catch (error) {
    store.loadError = messageOf(error);
    notify();
  }
}

async function boot(ctx: TabContext): Promise<void> {
  try {
    await Promise.all([
      ctx.listen<Reminder[]>('reminders-changed', onReminders),
      ctx.listen<TimerStatus>('timer-state', onTimer),
      ctx.listen<Alert>('reminder-due', pushAlert),
      ctx.listen<Alert>('reminder-present', presentAlert),
    ]);
  } catch (error) {
    store.loadError = messageOf(error);
    notify();
    return;
  }
  await refresh();
  // La interfaz puede cargarse después del aviso: recupera los pendientes.
  try {
    const pending = await ctx.invoke<Alert[]>('reminders_pending');
    for (const alert of pending) pushAlert(alert);
  } catch (error) {
    ctx.showError(messageOf(error));
  }
}

// ---------------------------------------------------------------------------------------------
// Fechas y textos
// ---------------------------------------------------------------------------------------------

const dayFormat = new Intl.DateTimeFormat('es-ES', { weekday: 'short', day: 'numeric', month: 'short' });
const dayYearFormat = new Intl.DateTimeFormat('es-ES', { weekday: 'short', day: 'numeric', month: 'short', year: 'numeric' });
const tidy = (text: string): string => text.replace(/\./g, '');
const startOfDay = (date: Date): number => new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
/** Días de calendario entre dos fechas (robusto al cambio horario). */
const dayDiff = (a: Date, b: Date): number => Math.round((startOfDay(a) - startOfDay(b)) / 86_400_000);

function whenLabel(at: number, now = Date.now()): string {
  const date = new Date(at);
  const time = formatTime(date);
  const diff = dayDiff(date, new Date(now));
  if (diff === 0) {
    const delta = Math.round((at - now) / 60_000);
    if (delta > 0 && delta < 60) return `en ${delta} min`;
    if (delta <= 0 && delta > -60) return delta === 0 ? 'ahora' : `hace ${-delta} min`;
    return `hoy ${time}`;
  }
  if (diff === 1) return `mañana ${time}`;
  if (diff === -1) return `ayer ${time}`;
  return `${tidy(dayFormat.format(date))} ${time}`;
}

function agoLabel(at: number, now = Date.now()): string {
  const delta = Math.round((now - at) / 60_000);
  if (delta < 1) return 'ahora mismo';
  if (delta < 60) return `hace ${delta} min`;
  return `a las ${formatTime(new Date(at))}`;
}

const repeatLabel = (repeat: Repeat): string => REPEATS.find(([id]) => id === repeat)?.[1] ?? '';

function fullDayLabel(date: Date, now = Date.now()): string {
  const diff = dayDiff(date, new Date(now));
  const text = tidy((date.getFullYear() === new Date(now).getFullYear() ? dayFormat : dayYearFormat).format(date));
  if (diff === 0) return `Hoy · ${text}`;
  if (diff === 1) return `Mañana · ${text}`;
  return text;
}

function formatClock(ms: number): string {
  const total = Math.max(0, Math.ceil(ms / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  const two = (n: number): string => String(n).padStart(2, '0');
  return hours > 0 ? `${hours}:${two(minutes)}:${two(seconds)}` : `${two(minutes)}:${two(seconds)}`;
}

/** Hora hablada para lectores de pantalla: «2 minutos 5 segundos». */
function spokenClock(ms: number): string {
  const total = Math.max(0, Math.ceil(ms / 1000));
  const parts: string[] = [];
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  if (hours) parts.push(`${hours} ${hours === 1 ? 'hora' : 'horas'}`);
  if (minutes) parts.push(`${minutes} ${minutes === 1 ? 'minuto' : 'minutos'}`);
  if (seconds || !parts.length) parts.push(`${seconds} ${seconds === 1 ? 'segundo' : 'segundos'}`);
  return parts.join(' ');
}

// ---------------------------------------------------------------------------------------------
// Utilidades de DOM
// ---------------------------------------------------------------------------------------------

function make<K extends keyof HTMLElementTagNameMap>(tag: K, className = '', html = ''): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (html) node.innerHTML = html;
  return node;
}

const icon = (inner: string, extra = ''): string => store.ctx?.icon(inner, extra)
  ?? `<svg class="icon ${extra}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${inner}</svg>`;

function button(className: string, label: string, inner: string, type: 'button' | 'submit' = 'button'): HTMLButtonElement {
  const node = make('button', className, inner);
  node.type = type;
  node.setAttribute('aria-label', label);
  node.title = label;
  return node;
}

/** Sacudida breve de un control que rechaza la acción (movimiento reducido: sin sacudida). */
function shake(node: HTMLElement): void {
  if (!motionEnabled()) return;
  node.animate(
    [{ transform: 'translateX(0)' }, { transform: 'translateX(-5px)' }, { transform: 'translateX(4px)' }, { transform: 'translateX(-2px)' }, { transform: 'translateX(0)' }],
    { duration: ms(320), easing: ease.out },
  );
}

/** Foco por flechas (radio / pestañas): mueve y activa; solo el seleccionado entra por Tab. */
function roving(container: HTMLElement, selector: string): void {
  container.addEventListener('keydown', (event) => {
    if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return;
    const items = [...container.querySelectorAll<HTMLButtonElement>(selector)].filter((item) => !item.disabled);
    const index = items.indexOf(document.activeElement as HTMLButtonElement);
    if (index < 0 || !items.length) return;
    event.preventDefault();
    const next = event.key === 'Home' ? 0 : event.key === 'End' ? items.length - 1
      : (index + (event.key === 'ArrowRight' ? 1 : -1) + items.length) % items.length;
    items[next].focus({ preventScroll: true });
    items[next].click();
  });
}

const setRoving = (items: HTMLButtonElement[], attribute: 'aria-checked' | 'aria-selected'): void => {
  for (const item of items) item.tabIndex = item.getAttribute(attribute) === 'true' ? 0 : -1;
};

// ---------------------------------------------------------------------------------------------
// Stepper (− valor +): pulsación mantenida, rueda y teclado
// ---------------------------------------------------------------------------------------------

interface StepperOptions {
  label: string;
  text(): string;
  /** Aplica un incremento (en unidades del control); false si no es posible. */
  bump(delta: number): boolean;
  canBump(delta: number): boolean;
  /** Unidad de los botones (la flecha del teclado usa 1). */
  unit: number;
  wide?: boolean;
}

interface Stepper { el: HTMLElement; refresh(): void; setDisabled(disabled: boolean): void }

function createStepper(options: StepperOptions): Stepper {
  const el = make('div', `rm-stepper${options.wide ? ' wide' : ''}`);
  el.setAttribute('role', 'group');
  el.setAttribute('aria-label', options.label);
  const down = button('wi-icon-btn rm-step', `Disminuir: ${options.label}`, icon(ICON.minus));
  const up = button('wi-icon-btn rm-step', `Aumentar: ${options.label}`, icon(ICON.plus));
  const value = make('span', 'rm-step-value wi-num');
  value.setAttribute('role', 'spinbutton');
  value.setAttribute('aria-label', options.label);
  value.tabIndex = 0;
  el.append(down, value, up);
  let disabled = false;

  const refresh = (animate = true): void => {
    const text = options.text();
    if (animate) morphText(value, text); else value.textContent = text;
    value.setAttribute('aria-valuetext', text);
    down.disabled = disabled || !options.canBump(-options.unit);
    up.disabled = disabled || !options.canBump(options.unit);
    value.tabIndex = disabled ? -1 : 0;
    value.setAttribute('aria-disabled', String(disabled));
  };
  const apply = (delta: number): boolean => {
    if (disabled || !options.canBump(delta)) return false;
    const ok = options.bump(delta);
    refresh();
    return ok;
  };

  let hold = 0;
  let repeat = 0;
  const stop = (): void => { window.clearTimeout(hold); window.clearInterval(repeat); hold = 0; repeat = 0; };
  for (const [node, sign] of [[down, -1], [up, 1]] as const) {
    node.addEventListener('pointerdown', (event) => {
      if (event.button !== 0 || node.disabled) return;
      stop();
      apply(sign * options.unit);
      hold = window.setTimeout(() => {
        repeat = window.setInterval(() => { if (!apply(sign * options.unit)) stop(); }, 90);
      }, 380);
    });
    node.addEventListener('click', (event) => { if (event.detail === 0) apply(sign * options.unit); });
    for (const type of ['pointerup', 'pointerleave', 'pointercancel', 'blur'] as const) node.addEventListener(type, stop);
  }
  value.addEventListener('keydown', (event) => {
    const map: Record<string, number> = { ArrowUp: 1, ArrowRight: 1, ArrowDown: -1, ArrowLeft: -1, PageUp: options.unit, PageDown: -options.unit };
    const delta = map[event.key];
    if (delta === undefined) return;
    event.preventDefault();
    apply(delta);
  });
  el.addEventListener('wheel', (event) => {
    if (disabled) return;
    event.preventDefault();
    apply(event.deltaY < 0 ? options.unit : -options.unit);
  }, { passive: false });

  refresh(false);
  return {
    el,
    refresh: () => refresh(true),
    setDisabled(next) { disabled = next; el.classList.toggle('is-disabled', next); refresh(false); },
  };
}

function minutesStepper(label: string, get: () => number, set: (value: number) => void, max = 240): Stepper {
  return createStepper({
    label,
    unit: 5,
    wide: true,
    text: () => `${get()} min`,
    canBump: (delta) => (delta < 0 ? get() > 1 : get() < max),
    bump(delta) {
      const next = Math.min(max, Math.max(1, get() + delta));
      // Con saltos de 5 se alinea a múltiplos de 5 para valores cómodos.
      set(Math.abs(delta) === 5 ? Math.min(max, Math.max(1, Math.round(next / 5) * 5 || 1)) : next);
      return true;
    },
  });
}

// ---------------------------------------------------------------------------------------------
// Módulo
// ---------------------------------------------------------------------------------------------

const reminders: TabModule = {
  id: 'reminders',
  label: 'Recordatorios',
  icon: ICON.tab,
  order: 40,

  start(context) {
    store.ctx = context;
    store.plan = loadPlan(context);
    if (!context.native) return;
    void boot(context);
  },

  mount(root, context): TabHandle {
    store.ctx ??= context;
    return mountView(root, context);
  },

  settings(root, context) {
    store.ctx ??= context;
    root.innerHTML = `
      <div class="appearance-row">
        <span id="rm-set-snooze">Posponer por defecto</span>
        <div class="wi-segmented" role="group" aria-labelledby="rm-set-snooze">
          ${SNOOZES.map((minutes) => `<button type="button" data-minutes="${minutes}" aria-pressed="false">${minutes} min</button>`).join('')}
        </div>
      </div>
      <div class="appearance-row">
        <label id="rm-set-sound">Sonido al avisar</label>
        <button class="wi-switch" type="button" role="switch" aria-checked="true" aria-labelledby="rm-set-sound"></button>
      </div>
      <div class="appearance-row rm-set-steppers"></div>`;

    const snoozeButtons = [...root.querySelectorAll<HTMLButtonElement>('[data-minutes]')];
    const paintSnooze = (): void => {
      const current = setting.snooze();
      for (const item of snoozeButtons) item.setAttribute('aria-pressed', String(Number(item.dataset.minutes) === current));
    };
    for (const item of snoozeButtons) {
      item.addEventListener('click', () => { context.save('reminders.snooze', Number(item.dataset.minutes)); paintSnooze(); notify(); });
    }
    paintSnooze();

    const toggle = root.querySelector<HTMLButtonElement>('.wi-switch')!;
    toggle.setAttribute('aria-checked', String(setting.sound()));
    toggle.addEventListener('click', () => {
      const next = !setting.sound();
      context.save('reminders.sound', next);
      toggle.setAttribute('aria-checked', String(next));
      if (next) playSound();
    });

    const steppers = root.querySelector<HTMLElement>('.rm-set-steppers')!;
    for (const mode of ['focus', 'break'] as const) {
      const group = make('div', 'rm-set-group');
      const label = make('span', 'wi-muted', `${MODE_LABEL[mode]}`);
      const stepper = minutesStepper(`Duración de ${MODE_LABEL[mode].toLowerCase()}`, () => setting.minutes(mode), (value) => context.save(`reminders.${mode}`, value), 240);
      group.append(label, stepper.el);
      steppers.append(group);
    }
  },
};

export default reminders;

// ---------------------------------------------------------------------------------------------
// Vista
// ---------------------------------------------------------------------------------------------

type Pane = 'list' | 'timer';

interface Choice { id: 'in10' | 'in60' | 'tomorrow' | 'custom'; at?: number; repeat?: Repeat }

const PRESETS = [
  { id: 'in10', label: 'En 10 min', at: (now: number): number => now + 10 * 60_000 },
  { id: 'in60', label: 'En 1 h', at: (now: number): number => now + 3_600_000 },
  {
    id: 'tomorrow', label: 'Mañana 9:00',
    at: (now: number): number => { const d = new Date(now); d.setDate(d.getDate() + 1); d.setHours(9, 0, 0, 0); return d.getTime(); },
  },
] as const;

function mountView(root: HTMLElement, context: TabContext): TabHandle {
  const ctx = context;
  root.classList.add('rm-root');
  root.innerHTML = `
    <div class="rm-head">
      <div class="wi-segmented rm-tabs" role="tablist" aria-label="Recordatorios y enfoque">
        <button type="button" role="tab" id="rm-tab-list" aria-controls="rm-pane-list" aria-selected="true">Recordatorios<span class="rm-count" hidden></span></button>
        <button type="button" role="tab" id="rm-tab-timer" aria-controls="rm-pane-timer" aria-selected="false">Enfoque<span class="rm-dot" hidden></span></button>
      </div>
      <span class="rm-next wi-muted wi-ellipsis" aria-live="off"></span>
    </div>
    <div class="rm-body"></div>
    <div class="rm-picker" role="dialog" aria-modal="true" aria-label="Elegir fecha y hora" hidden></div>
    <div class="rm-alerts" role="alertdialog" aria-modal="true" aria-label="Avisos" hidden>
      <div class="rm-alerts-head"><span class="wi-title">Ahora</span><span class="rm-alerts-count wi-muted"></span></div>
      <div class="rm-alerts-scroll scroll"></div>
    </div>
    <div class="rm-live" role="status" aria-live="polite"></div>`;

  const head = root.querySelector<HTMLElement>('.rm-head')!;
  const body = root.querySelector<HTMLElement>('.rm-body')!;
  const picker = root.querySelector<HTMLElement>('.rm-picker')!;
  const alertLayer = root.querySelector<HTMLElement>('.rm-alerts')!;
  const alertScroll = root.querySelector<HTMLElement>('.rm-alerts-scroll')!;
  const alertCount = root.querySelector<HTMLElement>('.rm-alerts-count')!;
  const live = root.querySelector<HTMLElement>('.rm-live')!;
  const nextLabel = root.querySelector<HTMLElement>('.rm-next')!;
  const countBadge = root.querySelector<HTMLElement>('.rm-count')!;
  const timerDot = root.querySelector<HTMLElement>('.rm-dot')!;
  const tabButtons = [...root.querySelectorAll<HTMLButtonElement>('.rm-tabs [role="tab"]')];

  let visible = false;
  let pane: Pane = 'list';
  let minuteTimer = 0;
  const announce = (text: string): void => { live.textContent = ''; window.setTimeout(() => { live.textContent = text; }, 30); };

  // ---- Lista -----------------------------------------------------------------------------
  const listPane = make('section', 'rm-pane rm-list-pane');
  listPane.id = 'rm-pane-list';
  listPane.setAttribute('role', 'tabpanel');
  listPane.setAttribute('aria-labelledby', 'rm-tab-list');
  listPane.innerHTML = `
    <form class="rm-compose" autocomplete="off">
      <input class="wi-input rm-text-input" type="text" maxlength="200" placeholder="Recordarme…" aria-label="Texto del recordatorio" enterkeyhint="done">
      <button class="wi-btn primary rm-add" type="submit" aria-label="Añadir recordatorio" title="Añadir recordatorio">${icon(ICON.plus)}</button>
    </form>
    <div class="rm-presets" role="radiogroup" aria-label="Cuándo avisar"></div>
    <div class="rm-listwrap">
      <div class="rm-listhost"></div>
      <div class="rm-undo" role="status" hidden><span class="rm-undo-text wi-text"></span><button type="button" class="wi-btn rm-undo-btn">Deshacer</button></div>
    </div>`;
  const form = listPane.querySelector<HTMLFormElement>('.rm-compose')!;
  const input = listPane.querySelector<HTMLInputElement>('.rm-text-input')!;
  const presetBar = listPane.querySelector<HTMLElement>('.rm-presets')!;
  const listHost = listPane.querySelector<HTMLElement>('.rm-listhost')!;
  const undoBar = listPane.querySelector<HTMLElement>('.rm-undo')!;
  const undoText = listPane.querySelector<HTMLElement>('.rm-undo-text')!;
  const undoButton = listPane.querySelector<HTMLButtonElement>('.rm-undo-btn')!;

  const listEl = make('div', 'rm-list scroll');
  listEl.setAttribute('role', 'list');
  listEl.setAttribute('aria-label', 'Recordatorios pendientes');

  const stateEl = (title: string, detail: string, extra?: HTMLElement): HTMLElement => {
    const empty = make('div', 'wi-empty rm-empty');
    empty.innerHTML = `${icon(ICON.bell)}<strong class="rm-empty-title">${title}</strong><span class="rm-empty-detail">${detail}</span>`;
    if (extra) empty.append(extra);
    return empty;
  };
  const emptyEl = stateEl('Sin recordatorios', 'Escribe arriba y pulsa Intro.');
  const loadingEl = stateEl('Cargando…', 'Recuperando tus recordatorios.');
  loadingEl.setAttribute('aria-busy', 'true');
  const retry = make('button', 'wi-btn', 'Reintentar');
  retry.type = 'button';
  retry.addEventListener('click', () => { void refresh(); });
  const errorEl = stateEl('No se pudieron cargar', 'Comprueba la aplicación e inténtalo de nuevo.', retry);
  const browserEl = stateEl('Solo en Windows', 'Los recordatorios funcionan dentro de la app de Wild Island.');

  // Presets
  let choice: Choice = { id: 'in10' };
  const presetButtons = new Map<string, HTMLButtonElement>();
  const hint = make('span', 'rm-hint wi-muted wi-ellipsis');
  hint.setAttribute('aria-live', 'off');
  for (const preset of PRESETS) {
    const chip = make('button', 'rm-chip', preset.label);
    chip.type = 'button';
    chip.setAttribute('role', 'radio');
    chip.addEventListener('click', () => { choice = { id: preset.id }; paintChoice(); });
    presetButtons.set(preset.id, chip);
    presetBar.append(chip);
  }
  const customChip = make('button', 'rm-chip', `${icon(ICON.calendar)}<span>Elegir…</span>`);
  customChip.type = 'button';
  customChip.setAttribute('role', 'radio');
  customChip.addEventListener('click', () => openPicker({ mode: 'create' }));
  presetButtons.set('custom', customChip);
  presetBar.append(customChip, hint);
  roving(presetBar, '.rm-chip');

  const resolveChoice = (now = Date.now()): { at: number; repeat: Repeat } => {
    if (choice.id === 'custom' && choice.at !== undefined) return { at: choice.at, repeat: choice.repeat ?? 'none' };
    const preset = PRESETS.find((item) => item.id === choice.id) ?? PRESETS[0];
    return { at: preset.at(now), repeat: 'none' };
  };

  function paintChoice(): void {
    for (const [id, chip] of presetButtons) chip.setAttribute('aria-checked', String(id === choice.id));
    setRoving([...presetButtons.values()], 'aria-checked');
    const resolved = resolveChoice();
    const text = `${whenLabel(resolved.at)}${resolved.repeat !== 'none' ? ` · ${repeatLabel(resolved.repeat)}` : ''}`;
    hint.textContent = text;
    form.querySelector<HTMLElement>('.rm-add')!.title = `Añadir recordatorio: ${text}`;
  }

  async function submit(): Promise<void> {
    const text = input.value.trim();
    if (!text) { shake(input); input.focus(); return; }
    const resolved = resolveChoice();
    if (resolved.at <= Date.now() + 1000) {
      ctx.showError('La hora elegida ya ha pasado. Elige otra.');
      openPicker({ mode: 'create' });
      return;
    }
    const added = await call<Reminder>('reminders_add', { text, due: resolved.at, repeat: resolved.repeat });
    if (!added) return;
    ctx.showError('');
    input.value = '';
    choice = { id: 'in10' };
    paintChoice();
    announce(`Recordatorio añadido: ${added.text}, ${whenLabel(added.due)}`);
    input.focus();
  }
  form.addEventListener('submit', (event) => { event.preventDefault(); void submit(); });

  // Filas
  const rowData = new WeakMap<HTMLElement, Reminder>();
  const pendingDone = new Map<number, number>();

  const effective = (item: Reminder): number => item.snooze_until ?? item.due;

  function patchRow(row: HTMLElement, item: Reminder): void {
    const previous = rowData.get(row);
    rowData.set(row, item);
    const now = Date.now();
    const at = effective(item);
    const overdue = at <= now;
    row.classList.toggle('is-overdue', overdue);
    row.classList.toggle('is-alerting', item.alerting);
    row.classList.toggle('is-snoozed', item.snooze_until !== null);
    row.dataset.repeat = item.repeat;
    const text = row.querySelector<HTMLElement>('.rm-text')!;
    if (!row.dataset.editing && text.textContent !== item.text) {
      if (previous) morphText(text, item.text); else text.textContent = item.text;
    }
    const label = row.querySelector<HTMLElement>('.rm-when-label')!;
    const when = whenLabel(at, now);
    if (previous) morphText(label, when); else label.textContent = when;
    const repeatIcon = row.querySelector<HTMLElement>('.rm-when-repeat')!;
    repeatIcon.hidden = item.repeat === 'none';
    const details = [overdue ? 'vencido' : '', item.snooze_until !== null ? 'pospuesto' : '', item.repeat !== 'none' ? repeatLabel(item.repeat).toLowerCase() : ''].filter(Boolean);
    const whenButton = row.querySelector<HTMLButtonElement>('.rm-when')!;
    whenButton.setAttribute('aria-label', `Cambiar hora: ${when}${details.length ? `, ${details.join(', ')}` : ''}`);
    whenButton.title = `${new Date(at).toLocaleString('es-ES', { dateStyle: 'full', timeStyle: 'short' })}${item.repeat !== 'none' ? ` · ${repeatLabel(item.repeat)}` : ''}`;
    row.querySelector('.rm-check')!.setAttribute('aria-label', `Marcar como hecho: ${item.text}`);
    row.querySelector('.rm-edit')!.setAttribute('aria-label', `Editar texto: ${item.text}`);
    row.querySelector('.rm-del')!.setAttribute('aria-label', `Borrar: ${item.text}`);
    if (previous && previous.due !== item.due && !pendingDone.has(item.id)) row.classList.remove('is-done');
  }

  function createRow(item: Reminder): HTMLElement {
    const row = make('div', 'wi-row rm-row');
    row.setAttribute('role', 'listitem');
    row.innerHTML = `
      <button type="button" class="rm-check" role="checkbox" aria-checked="false">${icon(ICON.check)}</button>
      <span class="rm-text wi-text wi-ellipsis"></span>
      <button type="button" class="rm-when"><span class="rm-when-label wi-num"></span><span class="rm-when-repeat" hidden>${icon(ICON.repeat)}</span></button>
      <button type="button" class="wi-icon-btn rm-edit" title="Editar texto">${icon(ICON.pencil)}</button>
      <button type="button" class="wi-icon-btn rm-del" title="Borrar"><span class="rm-del-label">¿Borrar?</span>${icon(ICON.trash)}</button>`;
    const check = row.querySelector<HTMLButtonElement>('.rm-check')!;
    check.addEventListener('click', () => toggleDone(row, check));
    row.querySelector('.rm-text')!.addEventListener('dblclick', () => startEdit(row));
    row.querySelector('.rm-edit')!.addEventListener('click', () => startEdit(row));
    row.querySelector('.rm-when')!.addEventListener('click', () => {
      const data = rowData.get(row);
      if (data) openPicker({ mode: 'edit', reminder: data, opener: row.querySelector<HTMLElement>('.rm-when')! });
    });
    const del = row.querySelector<HTMLButtonElement>('.rm-del')!;
    let disarm = 0;
    const setArmed = (armed: boolean): void => {
      window.clearTimeout(disarm);
      del.classList.toggle('is-armed', armed);
      const data = rowData.get(row);
      del.setAttribute('aria-label', armed ? `Confirmar el borrado: ${data?.text ?? ''}` : `Borrar: ${data?.text ?? ''}`);
      if (armed) disarm = window.setTimeout(() => setArmed(false), 2600);
    };
    del.addEventListener('click', async () => {
      if (!del.classList.contains('is-armed')) { setArmed(true); return; }
      setArmed(false);
      const data = rowData.get(row);
      if (!data) return;
      if (await attempt('reminders_remove', { id: data.id })) announce('Recordatorio borrado');
    });
    del.addEventListener('blur', () => setArmed(false));
    patchRow(row, item);
    return row;
  }

  function toggleDone(row: HTMLElement, check: HTMLButtonElement): void {
    const item = rowData.get(row);
    if (!item) return;
    const waiting = pendingDone.get(item.id);
    if (waiting !== undefined) {
      window.clearTimeout(waiting);
      pendingDone.delete(item.id);
      row.classList.remove('is-done');
      check.setAttribute('aria-checked', 'false');
      return;
    }
    row.classList.add('is-done');
    check.setAttribute('aria-checked', 'true');
    // Deja ver el tachado antes de que la fila se retire.
    pendingDone.set(item.id, window.setTimeout(async () => {
      pendingDone.delete(item.id);
      const result = await call<Reminder>('reminders_done', { id: item.id });
      if (!result) { row.classList.remove('is-done'); check.setAttribute('aria-checked', 'false'); return; }
      row.classList.remove('is-done');
      check.setAttribute('aria-checked', 'false');
      if (result.done) {
        showUndo(`Hecho: ${item.text}`, async () => { await call('reminders_update', { id: item.id, patch: { done: false } }); });
        announce(`Hecho: ${item.text}`);
      } else {
        showUndo(`Siguiente: ${whenLabel(result.due)}`, null);
        announce(`Hecho. Siguiente: ${whenLabel(result.due)}`);
      }
    }, ms(380)));
  }

  function startEdit(row: HTMLElement): void {
    if (row.dataset.editing) return;
    const item = rowData.get(row);
    const span = row.querySelector<HTMLElement>('.rm-text');
    if (!item || !span) return;
    const field = make('input', 'wi-input rm-edit-input');
    field.type = 'text';
    field.maxLength = 200;
    field.value = item.text;
    field.setAttribute('aria-label', 'Editar texto del recordatorio');
    row.dataset.editing = 'true';
    span.after(field);
    span.hidden = true;
    void animateIn(field, { y: 0, scale: .98 });
    field.focus();
    field.select();
    let finished = false;
    const finish = async (save: boolean, refocus: boolean): Promise<void> => {
      if (finished) return;
      finished = true;
      const value = field.value.trim();
      const changed = save && value !== '' && value !== item.text;
      if (save && value === '') ctx.showError('El texto no puede quedar vacío.');
      delete row.dataset.editing;
      if (changed) span.textContent = value;
      await animateOut(field, { y: 0, scale: .98 });
      field.remove();
      span.hidden = false;
      void animateIn(span, { y: 0 });
      if (refocus) row.querySelector<HTMLElement>('.rm-edit')?.focus({ preventScroll: true });
      if (changed) await call('reminders_update', { id: item.id, patch: { text: value } });
    };
    field.addEventListener('keydown', (event) => {
      if (event.key === 'Enter') { event.preventDefault(); void finish(true, true); }
      else if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); void finish(false, true); }
    });
    field.addEventListener('blur', () => { void finish(true, false); });
  }

  const list = keyedList<Reminder>(listEl, {
    key: (item) => String(item.id),
    create: createRow,
    update: patchRow,
  });

  // Aviso de deshacer / confirmación
  let undoTimer = 0;
  let undoAction: (() => Promise<void>) | null = null;
  let undoShown = false;
  function showUndo(message: string, action: (() => Promise<void>) | null): void {
    window.clearTimeout(undoTimer);
    undoAction = action;
    morphText(undoText, message);
    undoButton.hidden = action === null;
    undoBar.hidden = false;
    if (!undoShown) { undoShown = true; void animateIn(undoBar, { y: 10 }, { easing: ease.spring }); }
    undoTimer = window.setTimeout(hideUndo, 6000);
  }
  function hideUndo(): void {
    window.clearTimeout(undoTimer);
    if (!undoShown) return;
    undoShown = false;
    undoAction = null;
    void animateOut(undoBar, { y: 8 }).then((done) => { if (done) undoBar.hidden = true; });
  }
  undoButton.addEventListener('click', () => {
    const action = undoAction;
    hideUndo();
    if (action) void action();
  });

  // ---- Selector de fecha y hora --------------------------------------------------------
  interface PickerRequest { mode: 'create' | 'edit'; reminder?: Reminder; opener?: HTMLElement }
  let pickerShown = false;
  let pickerOpener: HTMLElement | null = null;

  function openPicker(request: PickerRequest): void {
    if (pickerShown) return;
    pickerShown = true;
    pickerOpener = request.opener ?? presetButtons.get('custom') ?? null;
    let base = request.reminder
      ? request.reminder.due
      : choice.id === 'custom' && choice.at ? choice.at : Date.now() + 3_600_000;
    // Una hora ya pasada (recordatorio vencido) no es editable con los controles: se parte de «ahora».
    if (base <= Date.now()) base = Date.now() + 300_000;
    const at = new Date(Math.ceil(base / 300_000) * 300_000);
    at.setSeconds(0, 0);
    let repeat: Repeat = request.reminder?.repeat ?? (choice.id === 'custom' ? choice.repeat ?? 'none' : 'none');
    const twelve = prefs.hour() === '12';
    const today = (): number => startOfDay(new Date());
    const tryAdjust = (change: (date: Date) => void): boolean => {
      const probe = new Date(at);
      change(probe);
      if (startOfDay(probe) < today()) return false;
      change(at);
      at.setSeconds(0, 0);
      return true;
    };
    const valid = (): boolean => at.getTime() > Date.now();

    picker.innerHTML = `
      <div class="rm-picker-head">
        <button type="button" class="wi-icon-btn rm-back" aria-label="Volver sin guardar" title="Volver">${icon(ICON.back)}</button>
        <span class="wi-title">${request.mode === 'edit' ? 'Cambiar hora' : 'Elegir fecha y hora'}</span>
      </div>
      <div class="rm-picker-row rm-date-row"></div>
      <div class="rm-picker-row rm-time-row"></div>
      <div class="rm-picker-row"><div class="wi-segmented rm-repeat" role="radiogroup" aria-label="Repetir"></div></div>
      <div class="rm-picker-foot">
        <span class="rm-picker-error" role="status" aria-live="polite"></span>
        <button type="button" class="wi-btn rm-cancel">Cancelar</button>
        <button type="button" class="wi-btn primary rm-ok">${icon(ICON.check)}Listo</button>
      </div>`;
    const dateRow = picker.querySelector<HTMLElement>('.rm-date-row')!;
    const timeRow = picker.querySelector<HTMLElement>('.rm-time-row')!;
    const repeatBar = picker.querySelector<HTMLElement>('.rm-repeat')!;
    const error = picker.querySelector<HTMLElement>('.rm-picker-error')!;
    const ok = picker.querySelector<HTMLButtonElement>('.rm-ok')!;

    const dateStepper = createStepper({
      label: 'Día', unit: 1, wide: true,
      text: () => fullDayLabel(at),
      canBump: (delta) => { const probe = new Date(at); probe.setDate(probe.getDate() + delta); return startOfDay(probe) >= today(); },
      bump: (delta) => tryAdjust((date) => date.setDate(date.getDate() + delta)),
    });
    const hourStepper = createStepper({
      label: 'Hora', unit: 1,
      text: () => (twelve ? String(((at.getHours() + 11) % 12) + 1) : String(at.getHours()).padStart(2, '0')),
      canBump: (delta) => { const probe = new Date(at); probe.setHours(probe.getHours() + delta); return startOfDay(probe) >= today(); },
      bump: (delta) => tryAdjust((date) => date.setHours(date.getHours() + delta)),
    });
    const minuteStepper = createStepper({
      label: 'Minutos', unit: 5,
      text: () => String(at.getMinutes()).padStart(2, '0'),
      canBump: (delta) => { const probe = new Date(at); probe.setMinutes(probe.getMinutes() + delta); return startOfDay(probe) >= today(); },
      bump: (delta) => tryAdjust((date) => date.setMinutes(date.getMinutes() + delta)),
    });
    const quick = make('div', 'wi-segmented rm-quick');
    quick.setAttribute('role', 'group');
    quick.setAttribute('aria-label', 'Atajos de día');
    for (const [label, days] of [['Hoy', 0], ['Mañana', 1], ['+1 sem.', 7]] as const) {
      const item = make('button', '', label);
      item.type = 'button';
      item.addEventListener('click', () => {
        const base = new Date();
        base.setDate(base.getDate() + days);
        at.setFullYear(base.getFullYear(), base.getMonth(), base.getDate());
        paint();
      });
      quick.append(item);
    }
    dateRow.append(dateStepper.el, quick);

    const colon = make('span', 'rm-colon', ':');
    colon.setAttribute('aria-hidden', 'true');
    timeRow.append(hourStepper.el, colon, minuteStepper.el);
    let meridiem: HTMLButtonElement | null = null;
    if (twelve) {
      meridiem = make('button', 'wi-btn rm-meridiem');
      meridiem.type = 'button';
      meridiem.addEventListener('click', () => { tryAdjust((date) => date.setHours(date.getHours() + (date.getHours() >= 12 ? -12 : 12))); paint(); });
      timeRow.append(meridiem);
    }

    const repeatButtons: HTMLButtonElement[] = [];
    for (const [id, label] of REPEATS) {
      const item = make('button', '', label);
      item.type = 'button';
      item.setAttribute('role', 'radio');
      item.dataset.repeat = id;
      item.addEventListener('click', () => { repeat = id; paint(); });
      repeatButtons.push(item);
      repeatBar.append(item);
    }
    roving(repeatBar, 'button');

    function paint(): void {
      dateStepper.refresh();
      hourStepper.refresh();
      minuteStepper.refresh();
      if (meridiem) meridiem.textContent = at.getHours() >= 12 ? 'PM' : 'AM';
      for (const item of repeatButtons) item.setAttribute('aria-selected', String(item.dataset.repeat === repeat));
      for (const item of repeatButtons) item.setAttribute('aria-checked', String(item.dataset.repeat === repeat));
      setRoving(repeatButtons, 'aria-checked');
      const good = valid();
      ok.disabled = !good;
      error.textContent = good ? '' : 'Esa hora ya ha pasado.';
    }

    const close = (refocus: boolean): void => {
      if (!pickerShown) return;
      pickerShown = false;
      head.inert = false;
      body.inert = false;
      void animateOut(picker, { y: 10 }).then((done) => { if (done) { picker.hidden = true; picker.innerHTML = ''; } });
      if (refocus) pickerOpener?.focus({ preventScroll: true });
    };
    picker.querySelector('.rm-back')!.addEventListener('click', () => close(true));
    picker.querySelector('.rm-cancel')!.addEventListener('click', () => close(true));
    ok.addEventListener('click', async () => {
      if (!valid()) { shake(ok); return; }
      const value = at.getTime();
      if (request.mode === 'edit' && request.reminder) {
        close(true);
        await call('reminders_update', { id: request.reminder.id, patch: { due: value, repeat } });
      } else {
        choice = { id: 'custom', at: value, repeat };
        paintChoice();
        close(false);
        input.focus({ preventScroll: true });
      }
    });
    picker.onkeydown = (event) => {
      if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); close(true); }
    };

    head.inert = true;
    body.inert = true;
    picker.hidden = false;
    paint();
    void animateIn(picker, { y: 10 });
    (ok.disabled ? dateStepper.el.querySelector<HTMLElement>('[role="spinbutton"]')! : ok).focus({ preventScroll: true });
  }

  // ---- Temporizador ----------------------------------------------------------------------
  const R = 52;
  const C = 2 * Math.PI * R;
  const timerPane = make('section', 'rm-pane rm-timer-pane');
  timerPane.id = 'rm-pane-timer';
  timerPane.setAttribute('role', 'tabpanel');
  timerPane.setAttribute('aria-labelledby', 'rm-tab-timer');
  timerPane.innerHTML = `
    <div class="rm-ring" role="timer" aria-live="off">
      <svg viewBox="0 0 120 120" aria-hidden="true">
        <circle class="rm-ring-track" cx="60" cy="60" r="${R}"/>
        <circle class="rm-ring-arc" cx="60" cy="60" r="${R}" transform="rotate(-90 60 60)" stroke-dasharray="${C.toFixed(2)}" stroke-dashoffset="0"/>
      </svg>
      <div class="rm-ring-center"><span class="rm-time wi-num">25:00</span><span class="rm-time-label wi-muted">Enfoque</span></div>
    </div>
    <div class="rm-timer-side">
      <div class="wi-segmented rm-modes" role="radiogroup" aria-label="Tipo de temporizador"></div>
      <div class="rm-duration"></div>
      <div class="rm-timer-actions">
        <button type="button" class="wi-btn primary rm-primary"><span class="rm-primary-icon"></span><span class="rm-primary-label">Iniciar</span></button>
        <button type="button" class="wi-icon-btn rm-reset" aria-label="Reiniciar temporizador" title="Reiniciar">${icon(ICON.reset)}</button>
      </div>
      <p class="rm-timer-note wi-muted" role="status" aria-live="polite"></p>
    </div>`;
  const ring = timerPane.querySelector<HTMLElement>('.rm-ring')!;
  const arc = timerPane.querySelector<SVGCircleElement>('.rm-ring-arc')!;
  const timeText = timerPane.querySelector<HTMLElement>('.rm-time')!;
  const timeLabel = timerPane.querySelector<HTMLElement>('.rm-time-label')!;
  const modeBar = timerPane.querySelector<HTMLElement>('.rm-modes')!;
  const durationHost = timerPane.querySelector<HTMLElement>('.rm-duration')!;
  const primary = timerPane.querySelector<HTMLButtonElement>('.rm-primary')!;
  const primaryIcon = timerPane.querySelector<HTMLElement>('.rm-primary-icon')!;
  const primaryLabel = timerPane.querySelector<HTMLElement>('.rm-primary-label')!;
  const resetButton = timerPane.querySelector<HTMLButtonElement>('.rm-reset')!;
  const timerNote = timerPane.querySelector<HTMLElement>('.rm-timer-note')!;

  const modeButtons = new Map<Mode, HTMLButtonElement>();
  for (const mode of ['focus', 'break'] as const) {
    const item = make('button', '', MODE_LABEL[mode]);
    item.type = 'button';
    item.setAttribute('role', 'radio');
    item.addEventListener('click', () => {
      if (store.timer.state === 'running' || store.timer.state === 'paused') return;
      setPlan({ mode, minutes: setting.minutes(mode) });
      paintTimer(true);
    });
    modeButtons.set(mode, item);
    modeBar.append(item);
  }
  roving(modeBar, 'button');

  const durationStepper = minutesStepper('Duración en minutos', () => store.plan.minutes, (value) => {
    setPlan({ ...store.plan, minutes: value });
    paintTimer(false);
  }, 1440);
  durationHost.append(durationStepper.el);

  const timerRunning = (): boolean => store.timer.state === 'running';
  const locked = (): boolean => store.timer.state === 'running' || store.timer.state === 'paused';

  function displayMs(now: number): { remaining: number; total: number } {
    const timer = store.timer;
    if (timer.state === 'idle') { const total = store.plan.minutes * 60_000; return { remaining: total, total }; }
    if (timer.state === 'running') return { remaining: Math.max(0, (timer.end_at ?? now) - now), total: timer.total_ms };
    if (timer.state === 'paused') return { remaining: timer.remaining_ms, total: timer.total_ms };
    return { remaining: 0, total: timer.total_ms };
  }

  let lastOffset = -1;
  let lastClock = '';
  function paintRing(now: number, smooth: boolean): void {
    const { remaining, total } = displayMs(now);
    const finished = store.timer.state === 'finished';
    const fraction = finished ? 1 : total > 0 ? remaining / total : 0;
    const offset = C * (1 - fraction);
    if (Math.abs(offset - lastOffset) >= .04 || smooth) {
      lastOffset = offset;
      arc.style.strokeDashoffset = offset.toFixed(2);
    }
    const clock = finished ? '¡Listo!' : formatClock(remaining);
    if (clock !== lastClock) {
      lastClock = clock;
      if (smooth || finished || !timerRunning()) morphText(timeText, clock); else timeText.textContent = clock;
    }
  }

  let raf = 0;
  function syncLoop(): void {
    const live = visible && pane === 'timer' && timerRunning();
    ring.classList.toggle('live', live);
    if (!live) { if (raf) { cancelAnimationFrame(raf); raf = 0; } return; }
    if (raf) return;
    const frame = (): void => {
      raf = 0;
      if (!(visible && pane === 'timer' && timerRunning())) return;
      paintRing(Date.now(), false);
      raf = requestAnimationFrame(frame);
    };
    raf = requestAnimationFrame(frame);
  }

  let lastPrimary = '';
  function paintTimer(smooth: boolean): void {
    const timer = store.timer;
    const mode = timer.state === 'idle' ? store.plan.mode : (timer.label === MODE_LABEL.break ? 'break' : 'focus');
    timerPane.dataset.state = timer.state;
    timerPane.dataset.mode = mode;
    ring.classList.toggle('is-finished', timer.state === 'finished');
    ring.classList.toggle('is-paused', timer.state === 'paused');
    morphText(timeLabel, timer.state === 'idle' ? MODE_LABEL[store.plan.mode] : timer.label);
    for (const [id, item] of modeButtons) {
      item.setAttribute('aria-checked', String(id === store.plan.mode));
      item.setAttribute('aria-selected', String(id === store.plan.mode));
      item.disabled = locked();
    }
    setRoving([...modeButtons.values()], 'aria-checked');
    durationStepper.setDisabled(locked());
    const label = timer.state === 'running' ? 'Pausar' : timer.state === 'paused' ? 'Reanudar' : 'Iniciar';
    if (label !== lastPrimary) {
      lastPrimary = label;
      primaryIcon.innerHTML = icon(timer.state === 'running' ? ICON.pause : ICON.play);
      morphText(primaryLabel, label);
      void animateIn(primaryIcon, { scale: .6, y: 0 }, { easing: ease.spring });
    }
    primary.setAttribute('aria-label', timer.state === 'idle' || timer.state === 'finished'
      ? `Iniciar ${MODE_LABEL[store.plan.mode].toLowerCase()} de ${store.plan.minutes} minutos` : label);
    resetButton.disabled = timer.state === 'idle';
    timerDot.hidden = timer.state === 'idle';
    timerDot.classList.toggle('is-running', timerRunning());
    timerNote.textContent = timer.state === 'finished'
      ? `¡${timer.label} terminado! Siguiente: ${MODE_LABEL[store.plan.mode].toLowerCase()} de ${store.plan.minutes} min.`
      : timer.state === 'paused' ? 'En pausa.' : timer.state === 'running' ? `${timer.label} en curso.` : '';
    const now = Date.now();
    paintRing(now, smooth);
    ring.setAttribute('aria-label', `${timer.state === 'idle' ? MODE_LABEL[store.plan.mode] : timer.label}: ${timer.state === 'finished' ? 'terminado' : spokenClock(displayMs(now).remaining)}`);
    syncLoop();
  }

  primary.addEventListener('click', async () => {
    const timer = store.timer;
    if (timer.state === 'running') await call('timer_pause');
    else if (timer.state === 'paused') await call('timer_start');
    else await call('timer_start', { seconds: store.plan.minutes * 60, label: MODE_LABEL[store.plan.mode] });
  });
  resetButton.addEventListener('click', () => { void call('timer_reset'); });

  // ---- Avisos -------------------------------------------------------------------------------
  const alertList = keyedList<Alert>(alertScroll, {
    key: alertKey,
    create: createAlertCard,
    update: patchAlertCard,
  });
  let alertsShown = false;

  function createAlertCard(alert: Alert): HTMLElement {
    const card = make('article', 'rm-alert');
    card.setAttribute('role', 'group');
    card.innerHTML = `
      <div class="rm-alert-icon" aria-hidden="true">${icon(alert.kind === 'timer' ? ICON.timer : ICON.bell)}</div>
      <div class="rm-alert-body"><p class="rm-alert-text wi-text"></p><p class="rm-alert-meta wi-muted"></p></div>
      <div class="rm-alert-actions">
        <button type="button" class="wi-btn rm-alert-secondary"></button>
        <button type="button" class="wi-btn primary rm-alert-primary">${icon(ICON.check)}<span></span></button>
      </div>`;
    const secondary = card.querySelector<HTMLButtonElement>('.rm-alert-secondary')!;
    const main = card.querySelector<HTMLButtonElement>('.rm-alert-primary')!;
    const act = (run: () => Promise<unknown>): void => {
      const current = store.alerts.find((item) => alertKey(item) === alertKey(alert));
      if (!current) return;
      secondary.disabled = true;
      main.disabled = true;
      dropAlert(current);
      void run().then((result) => {
        if (result !== undefined) return;
        // Falló: el aviso sigue pendiente.
        secondary.disabled = false;
        main.disabled = false;
        pushAlert(current);
      });
    };
    if (alert.kind === 'timer') {
      secondary.textContent = 'Descartar';
      secondary.addEventListener('click', () => act(() => call('timer_reset')));
      main.addEventListener('click', () => act(() => call('timer_start', { seconds: store.plan.minutes * 60, label: MODE_LABEL[store.plan.mode] })));
    } else {
      secondary.addEventListener('click', () => act(() => call('reminders_snooze', { id: alert.id, minutes: setting.snooze() })));
      main.addEventListener('click', () => act(() => call('reminders_done', { id: alert.id })));
    }
    patchAlertCard(card, alert);
    return card;
  }

  function patchAlertCard(card: HTMLElement, alert: Alert): void {
    const text = card.querySelector<HTMLElement>('.rm-alert-text')!;
    text.textContent = alert.text;
    const meta = card.querySelector<HTMLElement>('.rm-alert-meta')!;
    const detail = alert.kind === 'timer' ? agoLabel(alert.due) : `${agoLabel(alert.due)}${alert.repeat !== 'none' ? ` · ${repeatLabel(alert.repeat)}` : ''}`;
    if (meta.textContent !== detail) meta.textContent = detail;
    card.setAttribute('aria-label', alert.kind === 'timer' ? alert.text : `Recordatorio: ${alert.text}`);
    const secondary = card.querySelector<HTMLElement>('.rm-alert-secondary')!;
    if (alert.kind === 'reminder') secondary.textContent = `Posponer ${setting.snooze()} min`;
    card.querySelector<HTMLElement>('.rm-alert-primary span')!.textContent = alert.kind === 'timer'
      ? `Iniciar ${MODE_LABEL[store.plan.mode].toLowerCase()}` : 'Hecho';
  }

  function renderAlerts(): void {
    const has = store.alerts.length > 0;
    if (has) {
      alertLayer.hidden = false;
      alertCount.textContent = store.alerts.length > 1 ? `${store.alerts.length} avisos` : '';
      alertList.sync(store.alerts);
    }
    if (has && !alertsShown) {
      alertsShown = true;
      alertLayer.hidden = false;
      head.inert = true;
      body.inert = true;
      picker.inert = true;
      void animateIn(alertLayer, { y: 12, scale: .98 }, { easing: ease.spring, duration: 360 });
      const first = alertScroll.querySelector<HTMLButtonElement>('.rm-alert-primary');
      const active = document.activeElement;
      if (first && (active === document.body || root.contains(active))) first.focus({ preventScroll: true });
      announce(store.alerts.map((item) => item.text).join('. '));
    } else if (!has && alertsShown) {
      alertsShown = false;
      head.inert = false;
      body.inert = pickerShown;
      head.inert = pickerShown;
      picker.inert = false;
      void animateOut(alertLayer, { y: 8, scale: .98 }).then((done) => {
        if (!done) return;
        alertLayer.hidden = true;
        alertList.sync([]);
      });
    }
  }

  // ---- Lista: render ------------------------------------------------------------------------
  function renderList(): void {
    const items = store.reminders
      .filter((item) => !item.done)
      .sort((a, b) => effective(a) - effective(b) || a.id - b.id);
    if (!ctx.native) swapContent(listHost, browserEl);
    else if (store.loadError) swapContent(listHost, errorEl);
    else if (!store.loaded) swapContent(listHost, loadingEl);
    else if (items.length === 0) swapContent(listHost, emptyEl);
    else swapContent(listHost, listEl);
    list.sync(items);

    const count = items.length;
    if (count > 0) {
      if (countBadge.hidden) { countBadge.hidden = false; void animateIn(countBadge, { scale: .5, y: 0 }, { easing: ease.spring }); }
      morphText(countBadge, String(count));
    } else if (!countBadge.hidden) {
      void animateOut(countBadge, { scale: .5, y: 0 }).then((done) => { if (done) countBadge.hidden = true; });
    }
    const upcoming = items.find((item) => effective(item) > Date.now());
    morphText(nextLabel, upcoming && pane === 'list' ? `Próximo: ${whenLabel(effective(upcoming))}` : '');
    paintChoice();
  }

  function render(): void {
    renderList();
    renderAlerts();
    paintTimer(false);
  }

  // ---- Paneles ------------------------------------------------------------------------------
  const panes: Record<Pane, HTMLElement> = { list: listPane, timer: timerPane };
  function selectPane(next: Pane, focus = false): void {
    if (next === pane) return;
    pane = next;
    swapContent(body, panes[next]);
    for (const item of tabButtons) item.setAttribute('aria-selected', String(item.id === `rm-tab-${next}`));
    setRoving(tabButtons, 'aria-selected');
    if (next === 'timer') { hideUndo(); paintTimer(true); }
    renderList();
    syncLoop();
    if (focus) tabButtons.find((item) => item.getAttribute('aria-selected') === 'true')?.focus({ preventScroll: true });
  }
  tabButtons[0].addEventListener('click', () => selectPane('list'));
  tabButtons[1].addEventListener('click', () => selectPane('timer'));
  roving(root.querySelector<HTMLElement>('.rm-tabs')!, '[role="tab"]');
  setRoving(tabButtons, 'aria-selected');

  body.append(listPane);
  listPane.dataset.pane = 'list';

  // ---- Ciclo de vida ---------------------------------------------------------------------------
  const tick = (): void => {
    window.clearTimeout(minuteTimer);
    if (!visible) return;
    render();
    minuteTimer = window.setTimeout(tick, untilNextMinute());
  };
  const onStore = (): void => { if (visible) render(); };
  store.listeners.add(onStore);
  render();

  return {
    onShow() {
      visible = true;
      tick();
      syncLoop();
    },
    onHide() {
      visible = false;
      window.clearTimeout(minuteTimer);
      syncLoop();
    },
    dispose() {
      store.listeners.delete(onStore);
      window.clearTimeout(minuteTimer);
      window.clearTimeout(undoTimer);
      if (raf) cancelAnimationFrame(raf);
    },
  };
}
