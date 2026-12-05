// Shared plumbing for the Widgets tab: contract types, preferences, the single
// second-aligned ticker, StatsHub (ref-counted 'stats' sampling) and tiny helpers.
import type { TabContext } from '../types';
import { duration, ease, ms } from '../../motion';
import { onPref as onShellPref, prefs as shellPrefs } from '../../prefs';

export type Size = 1 | 2;
export type Kind = 'clock' | 'world' | 'calendar' | 'todo' | 'note' | 'timer' | 'battery' | 'perf' | 'progress' | 'calc' | 'stopwatch';

// ---------------------------------------------------------------- icons (24x24, stroke)
export const I = {
  widgets: '<rect x="4" y="4" width="7" height="7" rx="2"/><rect x="13" y="4" width="7" height="7" rx="2"/><rect x="4" y="13" width="7" height="7" rx="2"/><rect x="13" y="13" width="7" height="7" rx="2"/>',
  clock: '<circle cx="12" cy="12" r="8.5"/><path d="M12 7.5V12l3 2"/>',
  world: '<circle cx="12" cy="12" r="8.5"/><path d="M3.5 12h17M12 3.5c3.2 3.2 3.2 13.8 0 17M12 3.5c-3.2 3.2-3.2 13.8 0 17"/>',
  calendar: '<rect x="4" y="5" width="16" height="15" rx="3.5"/><path d="M8.5 3v4M15.5 3v4M4 10h16"/>',
  todo: '<path d="m4.5 7 1.8 1.8L9.5 5.5M4.5 15.5l1.8 1.8 3.2-3.3M13 7.5h6.5M13 16h6.5"/>',
  note: '<path d="M6 4h8.5L19 8.5V20H6z"/><path d="M14.5 4v4.5H19M9 13h6M9 16.5h4"/>',
  timer: '<circle cx="12" cy="13.5" r="7.2"/><path d="M12 9.5v4l2.6 1.6M9.5 3h5"/>',
  battery: '<rect x="3" y="7" width="16" height="10" rx="2.6"/><path d="M22 10.5v3"/>',
  perf: '<path d="M3 13h4l2.2-6 4 12 2.6-8H21"/>',
  progress: '<rect x="4" y="6" width="16" height="4" rx="2"/><rect x="4" y="14" width="10" height="4" rx="2"/>',
  calc: '<rect x="5" y="3" width="14" height="18" rx="3.5"/><path d="M8.5 7.5h7M9 12h.01M12 12h.01M15 12h.01M9 16h.01M12 16h.01M15 16h.01"/>',
  stopwatch: '<circle cx="12" cy="13.5" r="7"/><path d="M12 10.5v3.2l2 1.5M10 3h4M12 3v3.5M18.2 6.6l1.3-1.3"/>',
  edit: '<path d="M4.5 19.5H8L19 8.5 15.5 5 4.5 16z"/><path d="m13 7.5 3.5 3.5"/>',
  plus: '<path d="M12 5.5v13M5.5 12h13"/>',
  close: '<path d="m6.5 6.5 11 11M17.5 6.5l-11 11"/>',
  grip: '<path d="M9 6.5h.01M15 6.5h.01M9 12h.01M15 12h.01M9 17.5h.01M15 17.5h.01" stroke-width="3"/>',
  resize: '<path d="M14 4.5h5.5V10M10 19.5H4.5V14M19.5 4.5l-6 6M4.5 19.5l6-6"/>',
  check: '<path d="m5.5 12.5 4.3 4.3L18.5 7.8"/>',
  play: '<path class="filled" d="M8 5.5v13l10.5-6.5z"/>',
  pause: '<path class="filled" d="M7.5 5h3.2v14H7.5zM13.3 5h3.2v14h-3.2z"/>',
  reset: '<path d="M4.5 12a7.5 7.5 0 1 0 2.4-5.5M4.5 4.5V9H9"/>',
  flag: '<path d="M6 20.5V4m0 1h11l-2.2 4 2.2 4H6"/>',
  tune: '<path d="M4 8h8M17 8h3M4 16h3M12 16h8"/><circle cx="14.5" cy="8" r="2.3"/><circle cx="9.5" cy="16" r="2.3"/>',
  prev: '<path d="m14.5 6-6 6 6 6"/>',
  next: '<path d="m9.5 6 6 6-6 6"/>',
  sun: '<circle cx="12" cy="12" r="3.8"/><path d="M12 3.5v2M12 18.5v2M3.5 12h2M18.5 12h2M6 6l1.4 1.4M16.6 16.6 18 18M6 18l1.4-1.4M16.6 7.4 18 6"/>',
  moon: '<path d="M19.5 14.5A8 8 0 0 1 9.5 4.5a8 8 0 1 0 10 10z"/>',
  bolt: '<path class="filled" d="m13 2.5-7.5 11h5l-1 8 8.5-12h-5.3z"/>',
  warn: '<path d="M12 4 3 19.5h18z"/><path d="M12 10v4.2M12 17h.01"/>',
  back: '<path d="M9 6h11v12H9l-5.5-6z"/><path d="m12.5 9.5 5 5m0-5-5 5"/>',
  bell: '<path d="M6 16.5V11a6 6 0 0 1 12 0v5.5l1.5 1.5h-15zM10 20.5h4"/>',
} as const;

// ---------------------------------------------------------------- DOM helpers
export function h<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  cls = '',
  attrs: Record<string, string> = {},
  ...kids: Array<Node | string>
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (cls) node.className = cls;
  for (const [name, value] of Object.entries(attrs)) node.setAttribute(name, value);
  for (const kid of kids) node.append(kid);
  return node;
}

export function uid(): string {
  return Date.now().toString(36) + Math.random().toString(36).slice(2, 7);
}

/** Move an element between two layouts with a glide instead of a jump (translation only). */
export function flip(el: HTMLElement, mutate: () => void): void {
  const before = el.getBoundingClientRect();
  mutate();
  const time = ms(duration.base);
  if (time === 0) return;
  const after = el.getBoundingClientRect();
  const dx = before.left - after.left;
  const dy = before.top - after.top;
  if (Math.abs(dx) < .5 && Math.abs(dy) < .5) return;
  el.animate([{ transform: `translate(${dx}px, ${dy}px)` }, { transform: 'none' }], { duration: time, easing: ease.out });
}

/** Run a one-shot CSS animation class on an element; restartable, removed on end (no timers). */
export function pulse(el: HTMLElement, cls: string): void {
  el.classList.remove(cls);
  void el.offsetWidth;
  el.classList.add(cls);
  el.addEventListener('animationend', () => el.classList.remove(cls), { once: true });
}

export function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

/** hour: 'auto' follows the island-wide "Formato de hora" setting. weekStart: JS getDay() value. */
export interface Prefs { hour: 'auto' | '12' | '24'; weekStart: 0 | 1 | 6 }
export const prefs: Prefs = { hour: 'auto', weekStart: 1 };
const prefListeners = new Set<() => void>();
let prefsLoaded = false;

function notifyPrefs(): void {
  for (const listener of [...prefListeners]) listener();
}

/** Effective 12-hour clock: own setting, else the island-wide one (auto = es-ES default, 24 h). */
export function use12h(): boolean {
  return (prefs.hour === 'auto' ? shellPrefs.hour() : prefs.hour) === '12';
}

export function loadPrefs(ctx: TabContext): void {
  if (prefsLoaded) return;
  prefsLoaded = true;
  const saved = ctx.load<Partial<Prefs> | null>('widgets.prefs', null) ?? {};
  prefs.hour = saved.hour === '12' || saved.hour === '24' ? saved.hour : 'auto';
  prefs.weekStart = saved.weekStart === 0 || saved.weekStart === 6 ? saved.weekStart : 1;
  onShellPref((key) => { if (key === 'ui.hour') notifyPrefs(); });
}

export function setPrefs(ctx: TabContext, patch: Partial<Prefs>): void {
  Object.assign(prefs, patch);
  ctx.save('widgets.prefs', { ...prefs });
  notifyPrefs();
}

export function onPrefs(listener: () => void): () => void {
  prefListeners.add(listener);
  return () => { prefListeners.delete(listener); };
}

// ---------------------------------------------------------------- shared ticker
export interface TickSub {
  /** Ask for 100 ms ticks (stopwatch) instead of one per second. */
  setFast(fast: boolean): void;
  remove(): void;
}

/**
 * ONE timer for every widget. Aligned to the second boundary (100 ms only while a fast
 * subscriber exists). Runs only between start() and stop(): the module calls stop() in onHide,
 * so a hidden tab owns zero timers.
 */
class Ticker {
  private subs = new Map<(now: number) => void, { fast: boolean }>();
  private timer = 0;
  private running = false;
  private lastSecond = -1;

  add(fn: (now: number) => void): TickSub {
    const entry = { fast: false };
    this.subs.set(fn, entry);
    if (this.running) {
      fn(Date.now());
      this.schedule();
    }
    return {
      setFast: (fast) => { entry.fast = fast; if (this.running) this.schedule(); },
      remove: () => { this.subs.delete(fn); if (this.running) this.schedule(); },
    };
  }

  start(): void {
    if (this.running) return;
    this.running = true;
    this.lastSecond = -1;
    this.fire(true);
    this.schedule();
  }

  stop(): void {
    this.running = false;
    clearTimeout(this.timer);
    this.timer = 0;
  }

  /** Re-render everything now (e.g. after a preference change). */
  poke(): void {
    if (this.running) this.fire(true);
  }

  private fire(first: boolean): void {
    const now = Date.now();
    const second = Math.floor(now / 1000);
    const changed = second !== this.lastSecond;
    this.lastSecond = second;
    for (const [fn, entry] of [...this.subs]) {
      if (first || entry.fast || changed) fn(now);
    }
  }

  private schedule(): void {
    clearTimeout(this.timer);
    this.timer = 0;
    if (!this.running || this.subs.size === 0) return;
    let period = 1000;
    for (const entry of this.subs.values()) if (entry.fast) { period = 100; break; }
    const delay = period - (Date.now() % period) + 2;
    this.timer = window.setTimeout(() => {
      this.timer = 0;
      this.fire(false);
      this.schedule();
    }, delay);
  }
}

export const ticker = new Ticker();

// ---------------------------------------------------------------- stats hub
export interface Stats {
  cpu: number;
  ram_percent: number;
  ram_used_mb: number;
  ram_total_mb: number;
  gpu: number | null;
  net_down_kbps: number;
  net_up_kbps: number;
}

export type StatsListener = (stats: Stats | null, failed: boolean) => void;

/** Ref-counted access to the backend sampler: running only while visible AND somebody listens. */
export class StatsHub {
  private listeners = new Set<StatsListener>();
  private visible = false;
  private active = false;
  private generation = 0;
  private unlisten: (() => void) | null = null;
  private started: Promise<boolean> = Promise.resolve(false);
  last: Stats | null = null;
  failed = false;

  constructor(private readonly ctx: TabContext) {}

  add(listener: StatsListener): () => void {
    this.listeners.add(listener);
    listener(this.last, this.failed);
    this.sync();
    return () => { this.listeners.delete(listener); this.sync(); };
  }

  setVisible(visible: boolean): void {
    this.visible = visible;
    this.sync();
  }

  private emit(): void {
    for (const listener of [...this.listeners]) listener(this.last, this.failed);
  }

  private fail(): void {
    this.failed = true;
    this.last = null;
    this.emit();
  }

  private sync(): void {
    const want = this.visible && this.listeners.size > 0;
    if (want === this.active) return;
    this.active = want;
    if (want) this.start(); else this.stop();
  }

  private start(): void {
    const generation = ++this.generation;
    this.failed = false;
    this.ctx.listen<Stats>('stats', (stats) => {
      if (generation !== this.generation) return;
      this.last = stats;
      this.failed = false;
      this.emit();
    }).then((unlisten) => {
      if (generation !== this.generation) unlisten(); else this.unlisten = unlisten;
    }).catch(() => { if (generation === this.generation) this.fail(); });
    this.started = this.ctx.invoke('stats_start').then(() => true, () => {
      if (generation === this.generation) this.fail();
      return false;
    });
  }

  private stop(): void {
    this.generation++;
    this.last = null;
    this.failed = false;
    this.unlisten?.();
    this.unlisten = null;
    const started = this.started;
    this.started = Promise.resolve(false);
    void started.then((ok) => { if (ok) return this.ctx.invoke('stats_stop').catch(() => undefined); });
  }
}

// ---------------------------------------------------------------- widget contract
export interface SheetApi {
  open(title: string, build: (close: () => void) => HTMLElement): void;
  close(): void;
}

export interface Env<D> {
  readonly ctx: TabContext;
  /** Persisted per-instance state: mutate, then call save(). */
  readonly data: D;
  /** Debounced persist; resolves once written. */
  save(): Promise<void>;
  readonly stats: StatsHub;
  readonly sheet: SheetApi;
  /** Screen-reader announcement (polite). */
  announce(message: string): void;
  onPrefs(listener: () => void): () => void;
}

export interface Runtime {
  el: HTMLElement;
  /** Tab became visible: (re)subscribe to anything that only matters while visible. */
  show?(): void;
  /** Tab hidden: drop subscriptions. The shared ticker is stopped by the module. */
  hide?(): void;
  dispose?(): void;
}

export interface Def<D = unknown> {
  kind: Kind;
  name: string;
  desc: string;
  icon: string;
  /** First entry is the default size. */
  sizes: readonly Size[];
  /** Normalize persisted (possibly corrupt) data. */
  fix(raw: unknown): D;
  mount(env: Env<D>): Runtime;
}

// ---------------------------------------------------------------- Intl helpers
const dtfCache = new Map<string, Intl.DateTimeFormat>();
export function dtf(options: Intl.DateTimeFormatOptions): Intl.DateTimeFormat {
  const key = JSON.stringify(options);
  let format = dtfCache.get(key);
  if (!format) {
    format = new Intl.DateTimeFormat('es-ES', options);
    dtfCache.set(key, format);
  }
  return format;
}

export interface TimeParts { h: string; m: string; s: string; period: string }

export function timeParts(at: number, timeZone?: string): TimeParts {
  const twelve = use12h();
  const format = dtf({
    hour: twelve ? 'numeric' : '2-digit',
    minute: '2-digit',
    second: '2-digit',
    hourCycle: twelve ? 'h12' : 'h23',
    ...(timeZone ? { timeZone } : {}),
  });
  const out: TimeParts = { h: '', m: '', s: '', period: '' };
  for (const part of format.formatToParts(at)) {
    if (part.type === 'hour') out.h = part.value;
    else if (part.type === 'minute') out.m = part.value;
    else if (part.type === 'second') out.s = part.value;
    else if (part.type === 'dayPeriod') out.period = part.value.replace(/\./g, '').replace(/\s+/g, '').toLowerCase();
  }
  return out;
}

/** Wall-clock fields of an instant in a time zone. Throws RangeError for unknown zones. */
export function zoneFields(at: number, timeZone: string): { y: number; mo: number; d: number; h: number; mi: number; s: number } {
  const format = dtf({ timeZone, year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric', second: 'numeric', hourCycle: 'h23' });
  const out = { y: 0, mo: 0, d: 0, h: 0, mi: 0, s: 0 };
  for (const part of format.formatToParts(at)) {
    const value = Number(part.value);
    if (part.type === 'year') out.y = value;
    else if (part.type === 'month') out.mo = value;
    else if (part.type === 'day') out.d = value;
    else if (part.type === 'hour') out.h = value % 24;
    else if (part.type === 'minute') out.mi = value;
    else if (part.type === 'second') out.s = value;
  }
  return out;
}

const numberCache = new Map<number, Intl.NumberFormat>();
export function num(value: number, digits = 0): string {
  let format = numberCache.get(digits);
  if (!format) {
    format = new Intl.NumberFormat('es-ES', { maximumFractionDigits: digits, minimumFractionDigits: 0 });
    numberCache.set(digits, format);
  }
  return format.format(value);
}

export function pad2(value: number): string {
  return value < 10 ? `0${value}` : String(value);
}

/** 3 725 000 ms -> "1:02:05"; under an hour "02:05"; one day or more "3 d 04:12". */
export function countdownText(left: number): string {
  const total = Math.max(0, Math.ceil(left / 1000));
  const days = Math.floor(total / 86400);
  const hours = Math.floor((total % 86400) / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  if (days > 0) return `${days} d ${pad2(hours)}:${pad2(minutes)}`;
  if (hours > 0) return `${hours}:${pad2(minutes)}:${pad2(seconds)}`;
  return `${pad2(minutes)}:${pad2(seconds)}`;
}
