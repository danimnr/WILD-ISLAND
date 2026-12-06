import './controls.css';
import { animateIn, duration, motionEnabled, morphText, ms } from '../motion';
import type { TabContext, TabHandle, TabModule } from './types';

// ---- Backend contract (src-tauri/src/controls.rs) ----
interface Volume { available: boolean; level: number; muted: boolean; device: string | null; reason: string | null }
interface Brightness { monitor_id: string; name: string; primary: boolean; available: boolean; level: number; reason: string | null; source: 'wmi' | 'ddc' | null }
interface BrightnessMonitor { id: string; name: string; primary: boolean }
interface RadioInfo { state: 'on' | 'off' | 'unavailable'; reason: string | null }
interface Radios { wifi: RadioInfo; bluetooth: RadioInfo }
type ModeId = 'efficiency' | 'balanced' | 'performance';
interface Power { available: boolean; mode: ModeId | 'other' | null; reason: string | null }
type RadioKind = 'wifi' | 'bluetooth';

interface Prefs { wheelStep: number; brightness: boolean; radios: boolean; power: boolean }
const PREFS_KEY = 'controls';
const PREFS_EVENT = 'wi-controls-prefs';
const DEFAULT_PREFS: Prefs = { wheelStep: 2, brightness: true, radios: true, power: true };
const WHEEL_STEPS = [1, 2, 5, 10];

const NBSP = '\u00a0';
const NOT_NATIVE = 'Solo disponible en la aplicación de Windows.';

const ICONS = {
  tab: '<path d="M4 6h9M17 6h3M4 12h3M11 12h9M4 18h11M19 18h1"/><circle cx="15" cy="6" r="2"/><circle cx="9" cy="12" r="2"/><circle cx="17" cy="18" r="2"/>',
  volume: '<path d="M4 9.5v5h3.5l4.5 4v-13l-4.5 4z"/><path class="ct-wave ct-w1" d="M15.6 9.4a3.7 3.7 0 0 1 0 5.2"/><path class="ct-wave ct-w2" d="M18.4 6.8a7.4 7.4 0 0 1 0 10.4"/><path class="ct-cross" d="m16 9.5 5 5m0-5-5 5"/>',
  brightness: '<circle cx="12" cy="12" r="4"/><path class="ct-rays" d="M12 2.8v2.2M12 19v2.2M2.8 12H5M19 12h2.2M5.5 5.5 7 7M17 17l1.5 1.5M5.5 18.5 7 17M17 7l1.5-1.5"/>',
  wifi: '<path d="M2.6 9.2a13.6 13.6 0 0 1 18.8 0"/><path d="M5.8 12.6a9.2 9.2 0 0 1 12.4 0"/><path d="M9 16a4.8 4.8 0 0 1 6 0"/><circle cx="12" cy="19.2" r=".9" class="filled"/>',
  bluetooth: '<path d="m7 7.5 10 9-5 4.5V3l5 4.5-10 9"/>',
  efficiency: '<path d="M5 19c0-8.5 5-13.5 14-14.5 0 9-5 14.5-13.5 14.5"/><path d="M5 19c2.5-4.5 5.5-7.5 9-9.5"/>',
  balanced: '<path d="M4 8h16M4 16h16"/><circle cx="9" cy="8" r="2.2"/><circle cx="15" cy="16" r="2.2"/>',
  performance: '<path d="M13 2.8 5.5 13.5H11l-1 7.7 8-11H12.6z"/>',
} as const;

const MODES: ReadonlyArray<{ id: ModeId; short: string; full: string }> = [
  { id: 'efficiency', short: 'Eficiencia', full: 'Mejor eficiencia' },
  { id: 'balanced', short: 'Equilibrado', full: 'Equilibrado' },
  { id: 'performance', short: 'Rendimiento', full: 'Máximo rendimiento' },
];

const clamp = (value: number, low: number, high: number): number => Math.min(high, Math.max(low, value));

function message(error: unknown, fallback: string): string {
  if (typeof error === 'string' && error) return error;
  if (error instanceof Error && error.message) return error.message;
  return fallback;
}

function loadPrefs(context: TabContext): Prefs {
  const stored = context.load<Partial<Prefs>>(PREFS_KEY, {});
  return {
    wheelStep: WHEEL_STEPS.includes(Number(stored.wheelStep)) ? Number(stored.wheelStep) : DEFAULT_PREFS.wheelStep,
    brightness: stored.brightness !== false,
    radios: stored.radios !== false,
    power: stored.power !== false,
  };
}

/** Small "no" shake for controls that cannot be used right now. */
function nudge(element: HTMLElement): void {
  const distance = motionEnabled() ? 4 : 0;
  element.animate(
    [{ transform: 'none' }, { transform: `translateX(${-distance}px)` }, { transform: `translateX(${distance}px)` }, { transform: 'none' }],
    { duration: ms(duration.base), easing: 'ease-in-out' },
  );
}

/**
 * Latest-wins sender: at most one request in flight and one pending job, spaced by `gap` ms, so
 * dragging a slider never floods the native side (DDC/CI answers in hundreds of ms).
 */
class Pump<P> {
  private pending: P | null = null;
  private busy = false;
  private timer = 0;
  private last = 0;

  constructor(
    private readonly gap: number,
    private readonly merge: (current: P | null, next: P) => P,
    private readonly send: (job: P) => Promise<void>,
  ) {}

  get hasPending(): boolean { return this.pending !== null; }
  get idle(): boolean { return !this.busy && this.pending === null; }

  push(part: P): void {
    this.pending = this.merge(this.pending, part);
    this.kick();
  }

  stop(): void {
    window.clearTimeout(this.timer);
    this.timer = 0;
    this.pending = null;
  }

  private kick(): void {
    if (this.busy || this.pending === null || this.timer) return;
    const wait = this.last + this.gap - performance.now();
    if (wait > 0) {
      this.timer = window.setTimeout(() => { this.timer = 0; this.kick(); }, wait);
      return;
    }
    const job = this.pending;
    this.pending = null;
    this.busy = true;
    this.last = performance.now();
    void this.send(job).catch(() => undefined).finally(() => { this.busy = false; this.kick(); });
  }
}

// ---- Slider tile (volume, brightness) ----
interface SliderConfig {
  id: string;
  label: string;
  icon: string;
  /** When set, the leading icon is a button (volume: mute). */
  button: string | null;
  min: number;
  wheelStep(): number;
  onInput(value: number): void;
  onButton?(): void;
  onPaint?(lead: HTMLElement, value: number): void;
}

class SliderTile {
  readonly el = document.createElement('section');
  readonly input: HTMLInputElement;
  readonly lead: HTMLElement;
  dragging = false;
  lastInput = 0;
  shown = 0;
  private ready = false;
  private raf = 0;
  private readonly sub: HTMLElement;
  private readonly valueEl: HTMLElement;

  constructor(private readonly config: SliderConfig, context: TabContext) {
    const { id, label } = config;
    this.el.className = 'wi-tile ct-slider';
    this.el.dataset.state = 'loading';
    this.el.setAttribute('role', 'group');
    this.el.setAttribute('aria-label', label);
    const lead = config.button
      ? `<button class="wi-icon-btn ct-lead" type="button" aria-pressed="false" aria-label="${config.button}" disabled>${context.icon(config.icon)}</button>`
      : `<span class="ct-lead ct-lead-static">${context.icon(config.icon)}</span>`;
    this.el.innerHTML = `${lead}
      <div class="ct-body">
        <div class="ct-head">
          <span class="wi-text ct-label">${label}</span>
          <span class="wi-muted wi-ellipsis ct-sub" id="${id}-sub">Consultando…</span>
          <span class="wi-num ct-value" aria-hidden="true">—</span>
        </div>
        <input class="wi-range" type="range" min="${config.min}" max="100" step="1" value="${config.min}" disabled aria-label="${label}" aria-describedby="${id}-sub">
      </div>`;
    this.lead = this.el.querySelector<HTMLElement>('.ct-lead')!;
    this.input = this.el.querySelector<HTMLInputElement>('input')!;
    this.sub = this.el.querySelector<HTMLElement>('.ct-sub')!;
    this.valueEl = this.el.querySelector<HTMLElement>('.ct-value')!;
    this.shown = config.min;
    this.paint(config.min);

    if (config.button) this.lead.addEventListener('click', () => config.onButton?.());
    this.input.addEventListener('pointerdown', () => {
      this.dragging = true;
      this.stop();
      window.addEventListener('pointerup', this.release, { once: true });
      window.addEventListener('pointercancel', this.release, { once: true });
    });
    this.input.addEventListener('change', this.release);
    this.input.addEventListener('input', () => {
      this.stop();
      this.lastInput = performance.now();
      this.paint(Number(this.input.value));
      config.onInput(this.shown);
    });
    this.el.addEventListener('wheel', (event) => {
      if (this.input.disabled) return;
      event.preventDefault();
      const next = clamp(this.shown + (event.deltaY < 0 ? 1 : -1) * config.wheelStep(), config.min, 100);
      if (next === this.shown) return;
      this.input.value = String(next);
      this.input.dispatchEvent(new Event('input', { bubbles: true }));
    }, { passive: false });
  }

  private readonly release = (): void => { this.dragging = false; };

  /** True while the user is driving the slider: backend pushes must not fight the thumb. */
  get interacting(): boolean {
    return this.dragging || performance.now() - this.lastInput < 300;
  }

  /** Cancel a running glide (user took over, tab hidden). */
  stop(): void {
    cancelAnimationFrame(this.raf);
    this.raf = 0;
  }

  dispose(): void {
    this.stop();
    window.removeEventListener('pointerup', this.release);
    window.removeEventListener('pointercancel', this.release);
  }

  setLabel(label: string): void {
    this.el.querySelector<HTMLElement>('.ct-label')!.textContent = label;
    this.el.querySelector<HTMLElement>('.ct-label')!.title = label;
    this.el.setAttribute('aria-label', label);
    this.input.setAttribute('aria-label', label);
  }

  setError(reason: string): void {
    this.el.dataset.error = 'true';
    this.setSub(reason);
    this.el.title = reason;
  }

  setLoading(): void {
    this.ready = false;
    this.el.dataset.state = 'loading';
    this.input.disabled = true;
    this.setLead(false);
    this.setSub('Consultando…');
  }

  setUnavailable(reason: string): void {
    this.stop();
    this.ready = false;
    this.dragging = false;
    this.el.dataset.state = 'off';
    this.input.disabled = true;
    this.setLead(false);
    this.setSub(reason);
    this.valueEl.textContent = '—';
    this.el.title = reason;
  }

  setReady(level: number, sub: string): void {
    const wasReady = this.ready;
    this.ready = true;
    delete this.el.dataset.error;
    this.el.dataset.state = 'ready';
    this.input.disabled = false;
    this.el.removeAttribute('title');
    this.setLead(true);
    this.setSub(sub);
    if (wasReady) this.glide(level);
    else this.paint(level);
  }

  /** Re-run the paint callback (e.g. mute state changed) without moving the thumb. */
  refreshLead(): void {
    this.config.onPaint?.(this.lead, this.shown);
  }

  private setLead(enabled: boolean): void {
    if (this.lead instanceof HTMLButtonElement) this.lead.disabled = !enabled;
  }

  private setSub(text: string): void {
    morphText(this.sub, text);
    this.sub.title = text;
  }

  private paint(value: number): void {
    const { min } = this.config;
    const v = clamp(Math.round(value), min, 100);
    this.shown = v;
    this.input.value = String(v);
    this.input.style.setProperty('--fill', `${((v - min) / (100 - min)) * 100}%`);
    this.input.setAttribute('aria-valuetext', `${v} %`);
    this.valueEl.textContent = `${v}${NBSP}%`;
    this.el.style.setProperty('--lv', String(v / 100));
    this.config.onPaint?.(this.lead, v);
  }

  /** Move the thumb smoothly to a value that changed outside (keyboard keys, other apps). */
  private glide(to: number): void {
    this.stop();
    const from = this.shown;
    const target = clamp(Math.round(to), this.config.min, 100);
    if (target === from) return;
    if (!motionEnabled() || document.hidden) {
      this.paint(target);
      return;
    }
    const started = performance.now();
    const length = ms(duration.base);
    const step = (now: number): void => {
      const progress = Math.min(1, (now - started) / length);
      this.paint(from + (target - from) * (1 - Math.pow(1 - progress, 3)));
      this.raf = progress < 1 ? requestAnimationFrame(step) : 0;
    };
    this.raf = requestAnimationFrame(step);
  }
}

// ---- Wi-Fi / Bluetooth tile ----
class ToggleTile {
  readonly el = document.createElement('button');
  real: 'loading' | 'on' | 'off' | 'unavailable' = 'loading';
  desired: boolean | null = null;
  private reason = '';
  private readonly sub: HTMLElement;
  private readonly track: HTMLElement;

  constructor(label: string, icon: string, context: TabContext, onToggle: (next: boolean) => void) {
    this.el.className = 'wi-tile ct-toggle';
    this.el.type = 'button';
    this.el.setAttribute('role', 'switch');
    this.el.setAttribute('aria-label', label);
    this.el.innerHTML = `
      <span class="ct-badge">${context.icon(icon)}</span>
      <span class="ct-toggle-text"><span class="wi-text ct-label">${label}</span><span class="wi-muted wi-ellipsis ct-sub">Consultando…</span></span>
      <span class="wi-switch ct-switch" aria-hidden="true" aria-checked="false"></span>`;
    this.sub = this.el.querySelector<HTMLElement>('.ct-sub')!;
    this.track = this.el.querySelector<HTMLElement>('.ct-switch')!;
    this.el.addEventListener('click', () => {
      if (this.real === 'loading' || this.real === 'unavailable') {
        nudge(this.el);
        return;
      }
      const next = !(this.desired ?? this.real === 'on');
      this.desired = next;
      this.render();
      onToggle(next);
    });
    this.render();
  }

  set(info: RadioInfo): void {
    this.real = info.state;
    this.reason = info.reason ?? 'No disponible';
    this.render();
  }

  setUnavailable(reason: string): void {
    this.real = 'unavailable';
    this.reason = reason;
    this.desired = null;
    this.render();
  }

  render(): void {
    const unavailable = this.real === 'unavailable';
    const loading = this.real === 'loading';
    const actual = this.real === 'on';
    const on = !unavailable && !loading && (this.desired ?? actual);
    const pending = this.desired !== null && this.desired !== actual;
    this.el.setAttribute('aria-checked', String(on));
    this.el.setAttribute('aria-disabled', String(unavailable || loading));
    this.el.setAttribute('aria-busy', String(pending));
    this.el.classList.toggle('on', on);
    this.el.dataset.state = loading ? 'loading' : unavailable ? 'off' : pending ? 'pending' : 'ready';
    this.track.setAttribute('aria-checked', String(on));
    const text = loading ? 'Consultando…' : unavailable ? this.reason : pending ? (on ? 'Activando…' : 'Desactivando…') : on ? 'Activado' : 'Desactivado';
    morphText(this.sub, text);
    this.sub.title = text;
    if (unavailable) this.el.title = this.reason;
    else this.el.removeAttribute('title');
  }
}

// ---- Power mode tile ----
class PowerTile {
  readonly el = document.createElement('section');
  real: ModeId | 'other' | 'unavailable' | 'loading' = 'loading';
  desired: ModeId | null = null;
  private reason = '';
  private readonly sub: HTMLElement;
  private readonly group: HTMLElement;
  private readonly buttons: HTMLButtonElement[];

  constructor(context: TabContext, onPick: (mode: ModeId) => void) {
    this.el.className = 'wi-tile ct-power';
    this.el.setAttribute('role', 'group');
    this.el.setAttribute('aria-label', 'Modo de energía');
    this.el.innerHTML = `
      <div class="ct-power-head"><span class="wi-title">Modo de energía</span><span class="wi-muted wi-ellipsis ct-sub">Consultando…</span></div>
      <div class="ct-seg" role="radiogroup" aria-label="Modo de energía">
        <span class="ct-pill" aria-hidden="true"></span>
        ${MODES.map((mode) => `<button class="ct-seg-btn" type="button" role="radio" aria-checked="false" data-mode="${mode.id}" aria-label="${mode.full}" title="${mode.full}">${context.icon(ICONS[mode.id])}<span>${mode.short}</span></button>`).join('')}
      </div>`;
    this.sub = this.el.querySelector<HTMLElement>('.ct-sub')!;
    this.group = this.el.querySelector<HTMLElement>('.ct-seg')!;
    this.buttons = [...this.el.querySelectorAll<HTMLButtonElement>('.ct-seg-btn')];

    this.buttons.forEach((button, index) => {
      button.addEventListener('click', () => {
        if (this.real === 'loading' || this.real === 'unavailable') {
          nudge(this.group);
          return;
        }
        const mode = MODES[index].id;
        if ((this.desired ?? this.real) === mode) return;
        this.desired = mode;
        this.render();
        onPick(mode);
      });
      button.addEventListener('keydown', (event) => {
        const last = this.buttons.length - 1;
        const target = event.key === 'ArrowRight' || event.key === 'ArrowDown' ? Math.min(last, index + 1)
          : event.key === 'ArrowLeft' || event.key === 'ArrowUp' ? Math.max(0, index - 1)
            : event.key === 'Home' ? 0 : event.key === 'End' ? last : -1;
        if (target < 0) return;
        event.preventDefault();
        this.buttons[target].focus();
        this.buttons[target].click();
      });
    });
    this.render();
  }

  set(state: Power): void {
    if (!state.available || state.mode === null) {
      this.setUnavailable(state.reason ?? 'No disponible');
      return;
    }
    this.real = state.mode;
    this.render();
  }

  setUnavailable(reason: string): void {
    this.real = 'unavailable';
    this.reason = reason;
    this.desired = null;
    this.render();
  }

  render(): void {
    const unavailable = this.real === 'unavailable';
    const loading = this.real === 'loading';
    const actual = MODES.find((mode) => mode.id === this.real)?.id ?? null;
    const selected: ModeId | null = unavailable || loading ? null : this.desired ?? actual;
    const index = MODES.findIndex((mode) => mode.id === selected);
    this.el.dataset.state = loading ? 'loading' : unavailable ? 'off' : 'ready';
    this.group.style.setProperty('--idx', String(Math.max(0, index)));
    this.group.dataset.selected = String(index >= 0);
    this.group.setAttribute('aria-disabled', String(unavailable || loading));
    this.buttons.forEach((button, i) => {
      button.setAttribute('aria-checked', String(i === index));
      button.tabIndex = i === Math.max(0, index) ? 0 : -1;
    });
    const pending = this.desired !== null && this.desired !== this.real;
    const text = loading ? 'Consultando…'
      : unavailable ? this.reason
        : pending ? 'Aplicando…'
          : this.real === 'other' ? 'Modo personalizado del equipo'
            : MODES[index]?.full ?? '';
    morphText(this.sub, text);
    this.sub.title = text;
    if (unavailable) this.el.title = this.reason;
    else this.el.removeAttribute('title');
  }
}

// ---- Tab ----
function mount(root: HTMLElement, context: TabContext): TabHandle {
  let prefs = loadPrefs(context);
  let visible = false;
  let disposed = false;
  let errorShown = false;
  let session = 0;
  let unsubscribers: Array<() => void> = [];
  let watching: Promise<unknown> = Promise.resolve();

  const fail = (text: string): void => { errorShown = true; context.showError(text); };
  const clearError = (): void => { if (errorShown) { errorShown = false; context.showError(''); } };

  // -- Volume --
  let volumeMuted = false;
  const volumeIcon = (level: number): 'mute' | 'low' | 'high' => (volumeMuted || level === 0 ? 'mute' : level < 50 ? 'low' : 'high');
  const volumeTile = new SliderTile({
    id: 'ct-volume',
    label: 'Volumen',
    icon: ICONS.volume,
    button: 'Silenciar',
    min: 0,
    wheelStep: () => prefs.wheelStep,
    onInput: (level) => {
      const wasMuted = volumeMuted;
      if (level > 0) volumeMuted = false;
      volumePump.push({ level, muted: wasMuted && level > 0 ? false : null });
    },
    onButton: () => {
      volumeMuted = !volumeMuted;
      volumeTile.refreshLead();
      volumePump.push({ level: null, muted: volumeMuted });
    },
    onPaint: (lead, level) => {
      lead.dataset.level = volumeIcon(level);
      lead.setAttribute('aria-pressed', String(volumeMuted));
    },
  }, context);

  const applyVolume = (state: Volume): void => {
    if (!state.available) {
      volumeTile.setUnavailable(state.reason ?? 'No disponible');
      return;
    }
    volumeMuted = state.muted;
    volumeTile.setReady(state.level, state.device ?? 'Salida predeterminada');
    volumeTile.refreshLead();
  };

  type VolumeJob = { level: number | null; muted: boolean | null };
  const volumePump: Pump<VolumeJob> = new Pump<VolumeJob>(
    40,
    (current, next) => ({ level: next.level ?? current?.level ?? null, muted: next.muted ?? current?.muted ?? null }),
    async (job) => {
      let latest: Volume | null = null;
      try {
        // Level first: the backend unmutes when raising from silence, then the explicit mute wins.
        if (job.level !== null) latest = await context.invoke<Volume>('controls_volume_set', { level: Math.round(job.level) });
        if (job.muted !== null) latest = await context.invoke<Volume>('controls_mute_set', { muted: job.muted });
        clearError();
      } catch (error) {
        fail(message(error, 'No se pudo cambiar el volumen.'));
        latest = await context.invoke<Volume>('controls_volume').catch(() => null);
      }
      if (latest && !volumePump.hasPending && !volumeTile.dragging) applyVolume(latest);
    },
  );

  const refreshVolume = async (): Promise<void> => {
    try {
      const state = await context.invoke<Volume>('controls_volume');
      if (!volumeTile.interacting && volumePump.idle) applyVolume(state);
    } catch (error) {
      volumeTile.setUnavailable(message(error, 'No disponible'));
    }
  };

  // -- Brightness: one independent queue and state for every physical display --
  const brightnessList = document.createElement('div');
  brightnessList.className = 'ct-brightness-list';
  const brightnessStatus = document.createElement('p');
  brightnessStatus.className = 'wi-muted ct-brightness-status';
  brightnessStatus.textContent = context.native ? 'Consultando pantallas…' : NOT_NATIVE;
  brightnessList.append(brightnessStatus);
  type BrightnessEntry = { tile: SliderTile; pump: Pump<number> };
  const brightnessEntries = new Map<string, BrightnessEntry>();
  let brightnessGeneration = 0;
  let brightnessSequence = 0;

  const applyBrightness = (entry: BrightnessEntry, state: Brightness): void => {
    entry.tile.setLabel(`Brillo · ${state.name}${state.primary ? ' · Principal' : ''}`);
    if (!state.available) {
      entry.tile.setUnavailable(state.reason ?? 'No compatible con este monitor');
    } else {
      entry.tile.setReady(state.level, state.source === 'wmi' ? 'Pantalla integrada' : 'Monitor externo (DDC/CI)');
    }
  };

  const reconcileBrightness = (monitors: BrightnessMonitor[]): void => {
    const connected = new Set(monitors.map((monitor) => monitor.id));
    for (const [id, entry] of brightnessEntries) {
      if (connected.has(id)) continue;
      entry.pump.stop();
      entry.tile.dispose();
      entry.tile.el.remove();
      brightnessEntries.delete(id);
    }
    for (const monitor of monitors) {
      let entry = brightnessEntries.get(monitor.id);
      if (!entry) {
        const id = monitor.id;
        const tile = new SliderTile({
          id: `ct-brightness-${++brightnessSequence}`,
          label: 'Brillo',
          icon: ICONS.brightness,
          button: null,
          min: 1,
          wheelStep: () => prefs.wheelStep,
          onInput: (level) => brightnessEntries.get(id)?.pump.push(level),
        }, context);
        tile.el.classList.add('ct-monitor-brightness');
        const pump = new Pump<number>(120, (_current, next) => next, async (level) => {
          try {
            const state = await context.invoke<Brightness>('controls_brightness_set', { monitorId: id, level: Math.round(level) });
            const current = brightnessEntries.get(id);
            if (disposed || !visible || current?.pump !== pump || pump.hasPending || tile.dragging) return;
            applyBrightness(current, state);
          } catch (error) {
            if (disposed || !visible || brightnessEntries.get(id)?.pump !== pump) return;
            tile.setError(message(error, 'No se pudo cambiar el brillo de esta pantalla.'));
          }
        });
        entry = { tile, pump };
        brightnessEntries.set(id, entry);
      }
      entry.tile.setLabel(`Brillo · ${monitor.name}${monitor.primary ? ' · Principal' : ''}`);
      brightnessList.append(entry.tile.el);
    }
    brightnessStatus.hidden = monitors.length > 0;
    if (monitors.length === 0) brightnessStatus.textContent = 'No hay pantallas conectadas.';
  };

  const refreshBrightness = async (): Promise<void> => {
    const generation = ++brightnessGeneration;
    const current = (): boolean => !disposed && visible && generation === brightnessGeneration;
    try {
      const monitors = await context.invoke<BrightnessMonitor[]>('get_monitors');
      if (!current()) return;
      reconcileBrightness(monitors);
      const states = await context.invoke<Brightness[]>('controls_brightness');
      if (!current()) return;
      reconcileBrightness(states.map((state) => ({ id: state.monitor_id, name: state.name, primary: state.primary })));
      for (const state of states) {
        const entry = brightnessEntries.get(state.monitor_id);
        if (entry && !entry.tile.interacting && entry.pump.idle) applyBrightness(entry, state);
      }
    } catch (error) {
      if (!current()) return;
      const reason = message(error, 'No se pudo consultar el brillo.');
      if (brightnessEntries.size === 0) brightnessStatus.textContent = reason;
      for (const entry of brightnessEntries.values()) {
        if (!entry.tile.interacting && entry.pump.idle) entry.tile.setUnavailable(reason);
      }
    }
  };

  // -- Wi-Fi / Bluetooth --
  const radioBusy: Record<RadioKind, boolean> = { wifi: false, bluetooth: false };
  const names: Record<RadioKind, string> = { wifi: 'Wi-Fi', bluetooth: 'Bluetooth' };
  const tiles: Record<RadioKind, ToggleTile> = {
    wifi: new ToggleTile('Wi-Fi', ICONS.wifi, context, () => void pumpRadio('wifi')),
    bluetooth: new ToggleTile('Bluetooth', ICONS.bluetooth, context, () => void pumpRadio('bluetooth')),
  };

  const applyRadios = (state: Radios): void => {
    tiles.wifi.set(state.wifi);
    tiles.bluetooth.set(state.bluetooth);
  };

  const refreshRadios = async (): Promise<void> => {
    try {
      applyRadios(await context.invoke<Radios>('controls_radios'));
    } catch (error) {
      const reason = message(error, 'No disponible');
      tiles.wifi.setUnavailable(reason);
      tiles.bluetooth.setUnavailable(reason);
    }
  };

  async function pumpRadio(kind: RadioKind): Promise<void> {
    if (radioBusy[kind]) return;
    radioBusy[kind] = true;
    const tile = tiles[kind];
    try {
      let wanted = tile.desired;
      while (wanted !== null && !disposed) {
        try {
          applyRadios(await context.invoke<Radios>('controls_radio_set', { target: kind, on: wanted }));
          if ((tile.real === 'on') !== wanted && tile.desired === wanted) {
            fail(`Windows no cambió el estado de ${names[kind]}.`);
          } else {
            clearError();
          }
        } catch (error) {
          fail(message(error, `No se pudo cambiar ${names[kind]}.`));
          if (tile.desired === wanted) tile.desired = null;
          await refreshRadios();
        }
        if (tile.desired === wanted) tile.desired = null;
        tile.render();
        wanted = tile.desired;
      }
    } finally {
      radioBusy[kind] = false;
      tile.desired = null;
      tile.render();
    }
  }

  // -- Power mode --
  let powerBusy = false;
  const powerTile = new PowerTile(context, () => void pumpPower());

  const refreshPower = async (): Promise<void> => {
    try {
      const state = await context.invoke<Power>('controls_power');
      if (!powerBusy) powerTile.set(state);
    } catch (error) {
      powerTile.setUnavailable(message(error, 'No disponible'));
    }
  };

  async function pumpPower(): Promise<void> {
    if (powerBusy) return;
    powerBusy = true;
    try {
      let wanted = powerTile.desired;
      while (wanted !== null && !disposed) {
        try {
          const state = await context.invoke<Power>('controls_power_set', { mode: wanted });
          powerTile.set(state);
          if (state.mode !== wanted && powerTile.desired === wanted) {
            fail('Windows no aplicó el modo de energía (puede estar limitado por el ahorro de batería o la directiva del equipo).');
          } else {
            clearError();
          }
        } catch (error) {
          fail(message(error, 'No se pudo cambiar el modo de energía.'));
          if (powerTile.desired === wanted) powerTile.desired = null;
          await refreshPower();
        }
        if (powerTile.desired === wanted) powerTile.desired = null;
        powerTile.render();
        wanted = powerTile.desired;
      }
    } finally {
      powerBusy = false;
      powerTile.desired = null;
      powerTile.render();
    }
  }

  // -- Layout --
  const fold = (child: HTMLElement): HTMLElement => {
    const wrapper = document.createElement('div');
    wrapper.className = 'ct-fold';
    const inner = document.createElement('div');
    inner.className = 'ct-fold-inner';
    inner.append(child);
    wrapper.append(inner);
    return wrapper;
  };
  const toggles = document.createElement('div');
  toggles.className = 'ct-toggles';
  toggles.append(tiles.wifi.el, tiles.bluetooth.el);

  const blocks = {
    volume: fold(volumeTile.el),
    brightness: fold(brightnessList),
    radios: fold(toggles),
    power: fold(powerTile.el),
  };
  root.classList.add('tab-root', 'ct-root', 'scroll');
  root.append(blocks.volume, blocks.brightness, blocks.radios, blocks.power);

  const applyPrefs = (): void => {
    for (const key of ['brightness', 'radios', 'power'] as const) {
      const folded = !prefs[key];
      blocks[key].dataset.folded = String(folded);
      blocks[key].inert = folded;
      blocks[key].setAttribute('aria-hidden', String(folded));
    }
  };
  applyPrefs();
  const onPrefs = (): void => { prefs = loadPrefs(context); applyPrefs(); };
  window.addEventListener(PREFS_EVENT, onPrefs);

  // -- Lifecycle --
  const setWatch = (on: boolean): void => {
    watching = watching.then(() => context.invoke('controls_watch', { on })).catch(() => undefined);
  };

  const unavailableEverywhere = (reason: string): void => {
    volumeTile.setUnavailable(reason);
    tiles.wifi.setUnavailable(reason);
    tiles.bluetooth.setUnavailable(reason);
    powerTile.setUnavailable(reason);
  };
  if (!context.native) unavailableEverywhere(NOT_NATIVE);

  const subscribe = (): void => {
    const mine = session;
    const keep = (pending: Promise<() => void>): void => {
      void pending.then((unlisten) => {
        if (session === mine && visible) unsubscribers.push(unlisten);
        else unlisten();
      }).catch(() => undefined);
    };
    keep(context.listen<Volume>('controls-volume', (state) => {
      if (!volumeTile.interacting && volumePump.idle) applyVolume(state);
    }));
    keep(context.listen<Radios>('controls-radios', (state) => applyRadios(state)));
    keep(context.listen('monitors-changed', () => void refreshBrightness()));
  };

  const unsubscribe = (): void => {
    for (const unlisten of unsubscribers) unlisten();
    unsubscribers = [];
  };

  return {
    onShow(): void {
      visible = true;
      session += 1;
      const entering = [blocks.volume, blocks.brightness, blocks.radios, blocks.power].filter((block) => block.dataset.folded !== 'true');
      entering.forEach((block, index) => {
        void animateIn(block, { y: 7 }, { delay: ms(index * 32) });
      });
      if (!context.native) return;
      subscribe();
      setWatch(true);
      void refreshVolume();
      void refreshBrightness();
      void refreshRadios();
      void refreshPower();
    },
    onHide(): void {
      visible = false;
      session += 1;
      volumeTile.stop();
      brightnessGeneration += 1;
      for (const entry of brightnessEntries.values()) {
        entry.pump.stop();
        entry.tile.stop();
      }
      unsubscribe();
      if (context.native) setWatch(false);
    },
    dispose(): void {
      disposed = true;
      visible = false;
      session += 1;
      volumePump.stop();
      brightnessGeneration += 1;
      volumeTile.dispose();
      for (const entry of brightnessEntries.values()) {
        entry.pump.stop();
        entry.tile.dispose();
      }
      brightnessEntries.clear();
      unsubscribe();
      window.removeEventListener(PREFS_EVENT, onPrefs);
      if (context.native) setWatch(false);
    },
  };
}

// ---- Settings (Ajustes > Funciones) ----
function settings(root: HTMLElement, context: TabContext): void {
  const prefs = loadPrefs(context);
  const save = (): void => {
    context.save(PREFS_KEY, prefs);
    window.dispatchEvent(new CustomEvent(PREFS_EVENT));
  };
  const switches: Array<[keyof Pick<Prefs, 'brightness' | 'radios' | 'power'>, string]> = [
    ['brightness', 'Mostrar Brillo'],
    ['radios', 'Mostrar Wi-Fi y Bluetooth'],
    ['power', 'Mostrar Modo de energía'],
  ];
  root.innerHTML = `
    <div class="appearance-row">
      <span id="ct-wheel-label">Paso de la rueda del ratón <span class="wi-muted">sobre volumen y brillo</span></span>
      <div class="wi-segmented" role="group" aria-labelledby="ct-wheel-label">
        ${WHEEL_STEPS.map((step) => `<button type="button" data-step="${step}" aria-pressed="${prefs.wheelStep === step}">${step} %</button>`).join('')}
      </div>
    </div>
    ${switches.map(([key, label]) => `
    <div class="appearance-row">
      <label id="ct-set-${key}-label" for="ct-set-${key}">${label}</label>
      <button class="wi-switch" id="ct-set-${key}" type="button" role="switch" aria-checked="${prefs[key]}"></button>
    </div>`).join('')}`;

  root.querySelectorAll<HTMLButtonElement>('[data-step]').forEach((button) => {
    button.addEventListener('click', () => {
      prefs.wheelStep = Number(button.dataset.step);
      root.querySelectorAll<HTMLButtonElement>('[data-step]').forEach((other) => other.setAttribute('aria-pressed', String(other === button)));
      save();
    });
  });
  for (const [key] of switches) {
    const toggle = root.querySelector<HTMLButtonElement>(`#ct-set-${key}`)!;
    toggle.addEventListener('click', () => {
      prefs[key] = !prefs[key];
      toggle.setAttribute('aria-checked', String(prefs[key]));
      save();
    });
  }
}

const controls: TabModule = {
  id: 'controls',
  label: 'Controles rápidos',
  icon: ICONS.tab,
  order: 60,
  mount,
  settings,
};

export default controls;
