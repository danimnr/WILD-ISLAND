// Time widgets: Reloj, Reloj mundial, Calendario, Progreso del día/año.
import { animateIn, animateOut, keyedList, morphText } from '../../motion';
import { I, dtf, flip, h, num, pad2, prefs, pulse, ticker, timeParts, use12h, zoneFields } from './core';
import type { Def, Runtime } from './core';

const capitalize = (text: string): string => text.charAt(0).toUpperCase() + text.slice(1);

// ================================================================= Reloj
interface ClockData { style: 'analog' | 'digital' }

class Hand {
  private cum = Number.NaN;
  constructor(private readonly el: SVGElement) {}
  set(deg: number, snap: boolean): void {
    if (Number.isNaN(this.cum)) {
      this.cum = deg;
      snap = true;
    } else {
      let delta = (((deg - this.cum) % 360) + 360) % 360;
      if (delta > 350) delta = 0; // float noise, never spin backwards
      this.cum += delta;
    }
    if (snap) this.el.style.transition = 'none';
    this.el.style.transform = `rotate(${this.cum}deg)`;
    if (snap) {
      void this.el.getBoundingClientRect();
      this.el.style.transition = '';
    }
  }
}

const TICKS = Array.from({ length: 12 }, (_, index) => {
  const major = index % 3 === 0;
  return `<line class="wg-tick${major ? ' major' : ''}" x1="50" y1="${major ? 7.5 : 9}" x2="50" y2="${major ? 13.5 : 12}" transform="rotate(${index * 30} 50 50)"/>`;
}).join('');

export const clockDef: Def<ClockData> = {
  kind: 'clock',
  name: 'Reloj',
  desc: 'Analógico o digital',
  icon: I.clock,
  sizes: [1, 2],
  fix: (raw) => ({ style: (raw as Partial<ClockData> | null)?.style === 'digital' ? 'digital' : 'analog' }),
  mount(env): Runtime {
    const { data } = env;
    const root = h('button', 'wg-clock', { type: 'button' });
    root.dataset.style = data.style;
    root.innerHTML = `
      <svg class="wg-face" viewBox="0 0 100 100" aria-hidden="true">
        <circle class="wg-face-ring" cx="50" cy="50" r="46"/>${TICKS}
        <g class="wg-hand hour"><line x1="50" y1="55" x2="50" y2="30"/></g>
        <g class="wg-hand min"><line x1="50" y1="57" x2="50" y2="18"/></g>
        <g class="wg-hand sec"><line x1="50" y1="62" x2="50" y2="12"/></g>
        <circle class="wg-face-pin" cx="50" cy="50" r="3"/>
      </svg>
      <span class="wg-digital">
        <span class="wg-time wi-num"><span class="wg-hm"></span><span class="wg-secs"></span><span class="wg-period"></span></span>
        <span class="wg-date wi-ellipsis"></span>
      </span>`;
    const q = <T extends Element>(selector: string): T => root.querySelector<T>(selector)!;
    const hands = {
      hour: new Hand(q('.wg-hand.hour')),
      min: new Hand(q('.wg-hand.min')),
      sec: new Hand(q('.wg-hand.sec')),
    };
    const digital = q<HTMLElement>('.wg-digital');
    const hm = q<HTMLElement>('.wg-hm');
    const secs = q<HTMLElement>('.wg-secs');
    const period = q<HTMLElement>('.wg-period');
    const date = q<HTMLElement>('.wg-date');
    let last = 0;
    let label = '';

    const labelFor = (): string => `Reloj, ${label}. Pulsa para cambiar a estilo ${data.style === 'analog' ? 'digital' : 'analógico'}`;

    const tick = (at: number): void => {
      const snap = at - last > 1500;
      last = at;
      const now = new Date(at);
      const s = now.getSeconds();
      const m = now.getMinutes();
      hands.sec.set(s * 6, snap);
      hands.min.set((m + s / 60) * 6, snap);
      hands.hour.set(((now.getHours() % 12) + m / 60) * 30, snap);
      const parts = timeParts(at);
      morphText(hm, `${parts.h}:${parts.m}`);
      secs.textContent = `:${parts.s}`;
      period.textContent = parts.period;
      morphText(date, capitalize(dtf({ weekday: 'long', day: 'numeric', month: 'long' }).format(at)));
      const next = `${parts.h}:${parts.m} ${parts.period}`.trim();
      if (next !== label) {
        label = next;
        root.setAttribute('aria-label', labelFor());
      }
    };
    root.setAttribute('aria-label', 'Reloj');
    const sub = ticker.add(tick);
    const stopPrefs = env.onPrefs(() => tick(Date.now()));

    root.addEventListener('click', () => {
      flip(digital, () => {
        data.style = data.style === 'analog' ? 'digital' : 'analog';
        root.dataset.style = data.style;
      });
      root.setAttribute('aria-label', labelFor());
      env.announce(data.style === 'analog' ? 'Reloj analógico' : 'Reloj digital');
      void env.save();
    });

    return { el: root, dispose() { sub.remove(); stopPrefs(); } };
  },
};

// ================================================================= Reloj mundial
export const ZONES: ReadonlyArray<{ id: string; name: string }> = [
  { id: 'Europe/Madrid', name: 'Madrid' },
  { id: 'Atlantic/Canary', name: 'Canarias' },
  { id: 'Europe/London', name: 'Londres' },
  { id: 'Europe/Lisbon', name: 'Lisboa' },
  { id: 'Europe/Paris', name: 'París' },
  { id: 'Europe/Berlin', name: 'Berlín' },
  { id: 'Europe/Rome', name: 'Roma' },
  { id: 'Europe/Athens', name: 'Atenas' },
  { id: 'Europe/Istanbul', name: 'Estambul' },
  { id: 'Europe/Moscow', name: 'Moscú' },
  { id: 'Africa/Cairo', name: 'El Cairo' },
  { id: 'Africa/Lagos', name: 'Lagos' },
  { id: 'Africa/Nairobi', name: 'Nairobi' },
  { id: 'Africa/Johannesburg', name: 'Johannesburgo' },
  { id: 'Asia/Dubai', name: 'Dubái' },
  { id: 'Asia/Karachi', name: 'Karachi' },
  { id: 'Asia/Kolkata', name: 'Delhi' },
  { id: 'Asia/Bangkok', name: 'Bangkok' },
  { id: 'Asia/Singapore', name: 'Singapur' },
  { id: 'Asia/Hong_Kong', name: 'Hong Kong' },
  { id: 'Asia/Shanghai', name: 'Shanghái' },
  { id: 'Asia/Seoul', name: 'Seúl' },
  { id: 'Asia/Tokyo', name: 'Tokio' },
  { id: 'Australia/Sydney', name: 'Sídney' },
  { id: 'Pacific/Auckland', name: 'Auckland' },
  { id: 'Pacific/Honolulu', name: 'Honolulu' },
  { id: 'America/Los_Angeles', name: 'Los Ángeles' },
  { id: 'America/Denver', name: 'Denver' },
  { id: 'America/Chicago', name: 'Chicago' },
  { id: 'America/Mexico_City', name: 'Ciudad de México' },
  { id: 'America/New_York', name: 'Nueva York' },
  { id: 'America/Toronto', name: 'Toronto' },
  { id: 'America/Bogota', name: 'Bogotá' },
  { id: 'America/Lima', name: 'Lima' },
  { id: 'America/Santiago', name: 'Santiago de Chile' },
  { id: 'America/Argentina/Buenos_Aires', name: 'Buenos Aires' },
  { id: 'America/Sao_Paulo', name: 'São Paulo' },
  { id: 'UTC', name: 'UTC' },
];
const zoneName = new Map(ZONES.map((zone) => [zone.id, zone.name]));
const MAX_ZONES = 3;

function supported(zone: string): boolean {
  try { dtf({ timeZone: zone }); return true; } catch { return false; }
}

interface WorldData { zones: string[] }

function relativeOffset(at: number, zone: string): { day: number; offset: number; hour: number } {
  const f = zoneFields(at, zone);
  const local = new Date(at);
  const day = Math.round((Date.UTC(f.y, f.mo - 1, f.d) - Date.UTC(local.getFullYear(), local.getMonth(), local.getDate())) / 86400000);
  const zoneOffset = Math.round((Date.UTC(f.y, f.mo - 1, f.d, f.h, f.mi, f.s) - Math.floor(at / 1000) * 1000) / 60000);
  return { day, offset: zoneOffset + local.getTimezoneOffset(), hour: f.h };
}

function offsetText(minutes: number): string {
  if (minutes === 0) return 'Misma hora';
  const abs = Math.abs(minutes);
  const rest = abs % 60;
  return `${minutes > 0 ? '+' : '−'}${Math.floor(abs / 60)}${rest ? `:${pad2(rest)}` : ''} h`;
}

export const worldDef: Def<WorldData> = {
  kind: 'world',
  name: 'Reloj mundial',
  desc: 'Hasta 3 ciudades',
  icon: I.world,
  sizes: [2, 1],
  fix(raw) {
    const zones = (raw as Partial<WorldData> | null)?.zones;
    if (!Array.isArray(zones)) return { zones: ['America/New_York', 'Europe/London', 'Asia/Tokyo'].filter(supported) };
    return { zones: [...new Set(zones.filter((zone): zone is string => typeof zone === 'string' && zoneName.has(zone) && supported(zone)))].slice(0, MAX_ZONES) };
  },
  mount(env): Runtime {
    const { ctx, data } = env;
    const root = h('div', 'wg-world');
    root.innerHTML = `
      <button class="wi-icon-btn wg-world-cfg" type="button" aria-label="Elegir ciudades" title="Elegir ciudades">${ctx.icon(I.tune)}</button>
      <div class="wg-world-list" role="list" aria-label="Horas del mundo"></div>
      <p class="wg-world-empty wi-muted">Elige hasta 3 ciudades con el botón de ajustes.</p>`;
    const list = root.querySelector<HTMLElement>('.wg-world-list')!;
    const cfg = root.querySelector<HTMLButtonElement>('.wg-world-cfg')!;
    const refs = new Map<string, { time: HTMLElement; sub: HTMLElement; icon: HTMLElement; day: string }>();

    const rows = keyedList<string>(list, {
      mode: 'list',
      key: (zone) => zone,
      create(zone) {
        const row = h('div', 'wg-city', { role: 'listitem' });
        const icon = h('span', 'wg-city-icon');
        const name = h('span', 'wg-city-name wi-ellipsis', {}, zoneName.get(zone) ?? zone);
        const time = h('span', 'wg-city-time wi-num');
        const sub = h('span', 'wg-city-sub wi-ellipsis');
        row.append(icon, name, time, sub);
        refs.set(zone, { time, sub, icon, day: '' });
        return row;
      },
    });

    const paint = (at: number): void => {
      for (const zone of data.zones) {
        const ref = refs.get(zone);
        if (!ref) continue;
        try {
          const parts = timeParts(at, zone);
          const rel = relativeOffset(at, zone);
          morphText(ref.time, use12h() ? `${parts.h}:${parts.m} ${parts.period}` : `${parts.h}:${parts.m}`);
          const dayText = rel.day === 0 ? 'Hoy' : rel.day === 1 ? 'Mañana' : rel.day === -1 ? 'Ayer' : `${rel.day > 0 ? '+' : '−'}${Math.abs(rel.day)} d`;
          const sub = `${dayText} · ${offsetText(rel.offset)}`;
          if (ref.sub.textContent !== sub) ref.sub.textContent = sub;
          const daylight = rel.hour >= 7 && rel.hour < 20 ? 'sun' : 'moon';
          if (ref.day !== daylight) {
            ref.day = daylight;
            ref.icon.innerHTML = ctx.icon(daylight === 'sun' ? I.sun : I.moon);
            ref.icon.dataset.day = daylight;
            pulse(ref.icon, 'wg-swap');
          }
        } catch {
          ref.time.textContent = '--:--';
          ref.sub.textContent = 'No disponible';
        }
      }
    };

    const render = (): void => {
      root.dataset.empty = String(data.zones.length === 0);
      rows.sync(data.zones);
      for (const zone of [...refs.keys()]) if (!data.zones.includes(zone)) refs.delete(zone);
      paint(Date.now());
    };
    render();

    const sub = ticker.add(paint);
    const stopPrefs = env.onPrefs(() => paint(Date.now()));

    cfg.addEventListener('click', () => {
      env.sheet.open(`Ciudades (máx. ${MAX_ZONES})`, (close) => {
        const wrap = h('div', 'wg-cities');
        const info = h('p', 'wg-cities-info wi-muted', { role: 'status' });
        const listEl = h('div', 'wg-cities-list scroll', { role: 'group', 'aria-label': 'Ciudades disponibles' });
        const buttons = new Map<string, HTMLButtonElement>();
        const refresh = (): void => {
          info.textContent = `${data.zones.length} de ${MAX_ZONES} elegidas`;
          for (const [zone, button] of buttons) {
            const on = data.zones.includes(zone);
            button.setAttribute('aria-checked', String(on));
            button.classList.toggle('is-locked', !on && data.zones.length >= MAX_ZONES);
          }
        };
        for (const zone of ZONES) {
          if (!supported(zone.id)) continue;
          const button = h('button', 'wg-city-pick', { type: 'button', role: 'checkbox', 'aria-checked': 'false' });
          button.innerHTML = `<span class="wg-city-pick-name wi-ellipsis"></span><span class="wg-check">${ctx.icon(I.check)}</span>`;
          button.querySelector('.wg-city-pick-name')!.textContent = zone.name;
          button.title = zone.id.replace(/_/g, ' ');
          button.addEventListener('click', () => {
            const index = data.zones.indexOf(zone.id);
            if (index >= 0) data.zones.splice(index, 1);
            else if (data.zones.length >= MAX_ZONES) {
              pulse(button, 'wg-shake');
              env.announce(`Máximo ${MAX_ZONES} ciudades. Quita una para añadir otra.`);
              return;
            } else data.zones.push(zone.id);
            refresh();
            render();
            void env.save();
          });
          buttons.set(zone.id, button);
          listEl.append(button);
        }
        const done = h('button', 'wi-btn primary wg-cities-done', { type: 'button' }, 'Listo');
        done.addEventListener('click', close);
        wrap.append(h('div', 'wg-cities-bar', {}, info, done), listEl);
        refresh();
        return wrap;
      });
    });

    return { el: root, dispose() { sub.remove(); stopPrefs(); rows.clear(); } };
  },
};

// ================================================================= Calendario
interface CalendarData { unused?: never }

export const calendarDef: Def<CalendarData> = {
  kind: 'calendar',
  name: 'Calendario',
  desc: 'Mes con el día de hoy',
  icon: I.calendar,
  sizes: [2],
  fix: () => ({}),
  mount(env): Runtime {
    const { ctx } = env;
    const root = h('div', 'wg-cal');
    root.innerHTML = `
      <div class="wg-cal-side">
        <div class="wg-cal-title">
          <span class="wg-cal-month"></span>
          <span class="wg-cal-year wi-muted wi-num"></span>
        </div>
        <div class="wg-cal-nav">
          <button class="wi-icon-btn" type="button" data-nav="-1" aria-label="Mes anterior">${ctx.icon(I.prev)}</button>
          <button class="wi-icon-btn" type="button" data-nav="1" aria-label="Mes siguiente">${ctx.icon(I.next)}</button>
          <button class="wi-chip wg-cal-today" type="button" data-nav="0" aria-label="Volver al mes actual">Hoy</button>
        </div>
      </div>
      <div class="wg-cal-main">
        <div class="wg-cal-weekdays" aria-hidden="true"></div>
        <div class="wg-cal-stage"></div>
      </div>`;
    const monthEl = root.querySelector<HTMLElement>('.wg-cal-month')!;
    const yearEl = root.querySelector<HTMLElement>('.wg-cal-year')!;
    const weekdays = root.querySelector<HTMLElement>('.wg-cal-weekdays')!;
    const stage = root.querySelector<HTMLElement>('.wg-cal-stage')!;
    const todayChip = root.querySelector<HTMLButtonElement>('.wg-cal-today')!;
    const start = new Date();
    let year = start.getFullYear();
    let month = start.getMonth();
    let todayKey = '';
    let grid: HTMLElement | null = null;
    let renderedWeekStart = -1;

    const keyOf = (date: Date): string => `${date.getFullYear()}-${date.getMonth()}-${date.getDate()}`;
    const full = dtf({ day: 'numeric', month: 'long', year: 'numeric' });

    const buildGrid = (): HTMLElement => {
      const element = h('div', 'wg-cal-grid', { role: 'grid', 'aria-label': capitalize(dtf({ month: 'long', year: 'numeric' }).format(new Date(year, month, 1))) });
      const first = new Date(year, month, 1);
      const offset = (first.getDay() - prefs.weekStart + 7) % 7;
      for (let index = 0; index < 42; index++) {
        const date = new Date(year, month, 1 - offset + index);
        const cell = h('span', 'wg-day wi-num', { role: 'gridcell', 'aria-label': full.format(date) }, String(date.getDate()));
        if (date.getMonth() !== month) cell.classList.add('out');
        if (keyOf(date) === todayKey) {
          cell.classList.add('today');
          cell.setAttribute('aria-current', 'date');
        }
        element.append(cell);
      }
      return element;
    };

    const buildWeekdays = (): void => {
      weekdays.replaceChildren();
      renderedWeekStart = prefs.weekStart;
      for (let index = 0; index < 7; index++) {
        // 2024-01-07 is a Sunday.
        const date = new Date(2024, 0, 7 + ((prefs.weekStart + index) % 7));
        weekdays.append(h('span', '', {}, dtf({ weekday: 'narrow' }).format(date).toUpperCase()));
      }
    };

    const render = (direction: -1 | 0 | 1): void => {
      const now = new Date();
      todayKey = keyOf(now);
      const shown = new Date(year, month, 1);
      morphText(monthEl, capitalize(dtf({ month: 'long' }).format(shown)));
      morphText(yearEl, String(year));
      root.dataset.away = String(year !== now.getFullYear() || month !== now.getMonth());
      todayChip.inert = root.dataset.away !== 'true';
      if (renderedWeekStart !== prefs.weekStart) buildWeekdays();
      const next = buildGrid();
      const old = grid;
      grid = next;
      stage.append(next);
      void animateIn(next, { x: direction * 14, y: direction === 0 ? 3 : 0 });
      if (old) void animateOut(old, { x: -direction * 14 }, { duration: 200 }).then((done) => { if (done) old.remove(); });
    };

    root.addEventListener('click', (event) => {
      const button = (event.target as Element).closest<HTMLElement>('[data-nav]');
      if (!button) return;
      const step = Number(button.dataset.nav);
      if (step === 0) {
        const now = new Date();
        const direction = (year * 12 + month) > (now.getFullYear() * 12 + now.getMonth()) ? -1 : 1;
        year = now.getFullYear();
        month = now.getMonth();
        render(direction);
        return;
      }
      month += step;
      if (month < 0) { month = 11; year--; } else if (month > 11) { month = 0; year++; }
      render(step < 0 ? -1 : 1);
    });

    // The calendar only needs to notice midnight; the shared ticker costs nothing extra.
    todayKey = keyOf(new Date());
    render(0);
    const sub = ticker.add((at) => {
      const key = keyOf(new Date(at));
      if (key !== todayKey) render(0);
    });
    const stopPrefs = env.onPrefs(() => render(0));

    return { el: root, dispose() { sub.remove(); stopPrefs(); } };
  },
};

// ================================================================= Progreso
interface ProgressData { unused?: never }

type Span = (now: Date) => [number, number];
const PROGRESS: ReadonlyArray<{ id: string; label: string; span: Span }> = [
  { id: 'day', label: 'Día', span: (n) => [new Date(n.getFullYear(), n.getMonth(), n.getDate()).getTime(), new Date(n.getFullYear(), n.getMonth(), n.getDate() + 1).getTime()] },
  { id: 'week', label: 'Semana', span: (n) => {
    const back = (n.getDay() - prefs.weekStart + 7) % 7;
    return [new Date(n.getFullYear(), n.getMonth(), n.getDate() - back).getTime(), new Date(n.getFullYear(), n.getMonth(), n.getDate() - back + 7).getTime()];
  } },
  { id: 'month', label: 'Mes', span: (n) => [new Date(n.getFullYear(), n.getMonth(), 1).getTime(), new Date(n.getFullYear(), n.getMonth() + 1, 1).getTime()] },
  { id: 'year', label: 'Año', span: (n) => [new Date(n.getFullYear(), 0, 1).getTime(), new Date(n.getFullYear() + 1, 0, 1).getTime()] },
];

function remainingText(left: number): string {
  const minutes = Math.max(0, Math.floor(left / 60000));
  const days = Math.floor(minutes / 1440);
  if (days >= 2) return `quedan ${days} d`;
  const hours = Math.floor(minutes / 60);
  if (hours >= 1) return `quedan ${hours + days * 24} h ${pad2(minutes % 60)} min`;
  return `quedan ${minutes} min`;
}

export const progressDef: Def<ProgressData> = {
  kind: 'progress',
  name: 'Progreso',
  desc: 'Día, semana, mes y año',
  icon: I.progress,
  sizes: [2, 1],
  fix: () => ({}),
  mount(env): Runtime {
    const root = h('div', 'wg-prog');
    const refs = PROGRESS.map((row) => {
      const element = h('div', 'wg-prog-row', { 'data-id': row.id });
      element.innerHTML = `
        <span class="wg-prog-label">${row.label}</span>
        <span class="wg-prog-detail wi-muted wi-ellipsis"></span>
        <span class="wg-prog-value wi-num"></span>
        <span class="wg-prog-track" role="progressbar" aria-label="Progreso del ${row.label.toLowerCase()}" aria-valuemin="0" aria-valuemax="100"><span class="wg-prog-fill"></span></span>`;
      root.append(element);
      return {
        row,
        value: element.querySelector<HTMLElement>('.wg-prog-value')!,
        detail: element.querySelector<HTMLElement>('.wg-prog-detail')!,
        track: element.querySelector<HTMLElement>('.wg-prog-track')!,
        fill: element.querySelector<HTMLElement>('.wg-prog-fill')!,
      };
    });
    const tick = (at: number): void => {
      const now = new Date(at);
      for (const ref of refs) {
        const [from, to] = ref.row.span(now);
        const fraction = Math.min(1, Math.max(0, (at - from) / (to - from)));
        const text = `${num(fraction * 100, 1)} %`;
        if (ref.value.textContent !== text) ref.value.textContent = text;
        const detail = remainingText(to - at);
        if (ref.detail.textContent !== detail) ref.detail.textContent = detail;
        ref.fill.style.transform = `scaleX(${fraction.toFixed(4)})`;
        ref.track.setAttribute('aria-valuenow', String(Math.round(fraction * 100)));
      }
    };
    const sub = ticker.add(tick);
    const stopPrefs = env.onPrefs(() => tick(Date.now()));
    return { el: root, dispose() { sub.remove(); stopPrefs(); } };
  },
};
