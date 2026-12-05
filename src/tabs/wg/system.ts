// System widgets: Batería (snapshot) and Rendimiento PC (backend 'stats' event).
import { I, h, num } from './core';
import type { Def, Runtime, Stats } from './core';

// ================================================================= Batería
interface BatteryData { unused?: never }

export const batteryDef: Def<BatteryData> = {
  kind: 'battery',
  name: 'Batería',
  desc: 'Nivel y estado de carga',
  icon: I.battery,
  sizes: [1],
  fix: () => ({}),
  mount(env): Runtime {
    const { ctx } = env;
    const root = h('div', 'wg-battery');
    root.innerHTML = `
      <div class="wg-bat-main">
        <div class="wg-bat-gauge">
          <svg viewBox="0 0 64 30" aria-hidden="true">
            <rect class="wg-bat-body" x="1.5" y="1.5" width="53" height="27" rx="7"/>
            <path class="wg-bat-cap" d="M58.5 10.5v9"/>
            <rect class="wg-bat-fill" x="5.5" y="5.5" width="45" height="19" rx="4"/>
          </svg>
          <span class="wg-bat-bolt" aria-hidden="true">${ctx.icon(I.bolt)}</span>
        </div>
        <span class="wg-bat-percent wi-num"></span>
        <span class="wg-bat-state wi-muted"></span>
      </div>
      <p class="wg-bat-none wi-muted">${ctx.icon(I.battery)}<span>Este equipo no informa de batería.</span></p>`;
    const fill = root.querySelector<SVGElement>('.wg-bat-fill')!;
    const percentEl = root.querySelector<HTMLElement>('.wg-bat-percent')!;
    const stateEl = root.querySelector<HTMLElement>('.wg-bat-state')!;
    let unsubscribe: (() => void) | null = null;

    const render = (battery: { percent: number; charging: boolean } | null): void => {
      root.dataset.none = String(battery === null);
      if (!battery) {
        root.removeAttribute('aria-label');
        return;
      }
      const percent = Math.max(0, Math.min(100, Math.round(battery.percent)));
      fill.style.transform = `scaleX(${Math.max(percent / 100, .04)})`;
      root.dataset.charging = String(battery.charging);
      root.dataset.low = String(percent <= 20 && !battery.charging);
      percentEl.textContent = `${percent} %`;
      stateEl.textContent = battery.charging ? 'Cargando' : percent <= 20 ? 'Nivel bajo' : 'Con batería';
      root.setAttribute('role', 'img');
      root.setAttribute('aria-label', `Batería al ${percent} por ciento, ${battery.charging ? 'cargando' : 'sin cargar'}`);
    };

    render(ctx.snapshot().battery);
    return {
      el: root,
      show() {
        unsubscribe?.();
        unsubscribe = ctx.onSnapshot((snapshot) => render(snapshot.battery));
        render(ctx.snapshot().battery);
      },
      hide() { unsubscribe?.(); unsubscribe = null; },
      dispose() { unsubscribe?.(); unsubscribe = null; },
    };
  },
};

// ================================================================= Rendimiento PC
interface PerfData { unused?: never }
const SAMPLES = 30;
const W = 100;
const H = 24;

const rate = (kbps: number): string => (kbps >= 1000 ? `${num(kbps / 1000, 1)} Mb/s` : `${num(kbps)} kb/s`);

/** Sparkline path for the series; values are scaled by `max` (percent series use 100). */
function sparkPath(series: readonly (number | null)[], max: number): { line: string; area: string } {
  const points: string[] = [];
  let firstX = 0;
  let lastX = 0;
  series.forEach((value, index) => {
    if (value === null) return;
    const x = (index * W) / (SAMPLES - 1);
    const y = H - 1.5 - (Math.min(max, Math.max(0, value)) / max) * (H - 3);
    if (points.length === 0) firstX = x;
    lastX = x;
    points.push(`${x.toFixed(1)} ${y.toFixed(1)}`);
  });
  if (points.length === 0) return { line: '', area: '' };
  if (points.length === 1) points.push(points[0].replace(/^[\d.]+/, (x) => String(Number(x) + .01)));
  const line = `M${points.join(' L')}`;
  return { line, area: `${line} L${lastX.toFixed(1)} ${H} L${firstX.toFixed(1)} ${H} Z` };
}

export const perfDef: Def<PerfData> = {
  kind: 'perf',
  name: 'Rendimiento PC',
  desc: 'CPU, RAM, GPU y red en vivo',
  icon: I.perf,
  sizes: [2, 1],
  fix: () => ({}),
  mount(env): Runtime {
    const { ctx } = env;
    const root = h('div', 'wg-perf');
    const metrics = [
      { id: 'cpu', label: 'CPU' },
      { id: 'ram', label: 'RAM' },
      { id: 'gpu', label: 'GPU' },
      { id: 'net', label: 'Red' },
    ] as const;
    root.innerHTML = `${metrics.map((metric) => `
      <div class="wg-metric" data-m="${metric.id}">
        <div class="wg-metric-head"><span class="wg-metric-label">${metric.label}</span><span class="wg-metric-value wi-num">—</span></div>
        <svg class="wg-spark" viewBox="0 0 ${W} ${H}" preserveAspectRatio="none" aria-hidden="true"><path class="area"/><path class="line"/></svg>
      </div>`).join('')}
      <p class="wg-perf-msg">${ctx.icon(I.warn)}<span>No disponible. No se pudieron leer las estadísticas del sistema.</span></p>`;
    root.dataset.state = 'loading';
    const refs = Object.fromEntries(metrics.map((metric) => {
      const element = root.querySelector<HTMLElement>(`[data-m="${metric.id}"]`)!;
      return [metric.id, {
        element,
        value: element.querySelector<HTMLElement>('.wg-metric-value')!,
        line: element.querySelector<SVGPathElement>('.line')!,
        area: element.querySelector<SVGPathElement>('.area')!,
      }];
    }));
    const series: Record<'cpu' | 'ram' | 'gpu' | 'net', (number | null)[]> = { cpu: [], ram: [], gpu: [], net: [] };
    let unsubscribe: (() => void) | null = null;

    const draw = (id: keyof typeof series, max: number): void => {
      const { line, area } = sparkPath(series[id], max);
      const ref = refs[id];
      ref.line.setAttribute('d', line);
      ref.area.setAttribute('d', area);
      ref.line.style.setProperty('d', line ? `path("${line}")` : 'none');
      ref.area.style.setProperty('d', area ? `path("${area}")` : 'none');
    };

    const push = (id: keyof typeof series, value: number | null): void => {
      const list = series[id];
      list.push(value);
      if (list.length > SAMPLES) list.shift();
    };

    const clear = (): void => {
      for (const id of Object.keys(series) as Array<keyof typeof series>) {
        series[id].length = 0;
        draw(id, 100);
        refs[id].value.textContent = '—';
      }
    };

    const paint = (stats: Stats | null, failed: boolean): void => {
      if (failed) {
        root.dataset.state = 'error';
        return;
      }
      if (!stats) {
        root.dataset.state = 'loading';
        clear();
        return;
      }
      root.dataset.state = 'ok';
      push('cpu', stats.cpu);
      push('ram', stats.ram_percent);
      push('gpu', stats.gpu);
      push('net', stats.net_down_kbps);
      draw('cpu', 100);
      draw('ram', 100);
      draw('gpu', 100);
      draw('net', Math.max(1000, ...series.net.map((value) => value ?? 0)));
      refs.cpu.value.textContent = `${num(stats.cpu)} %`;
      refs.ram.value.textContent = `${num(stats.ram_percent)} %`;
      refs.ram.element.title = `${num(stats.ram_used_mb / 1024, 1)} de ${num(stats.ram_total_mb / 1024, 1)} GB`;
      refs.gpu.value.textContent = stats.gpu === null ? 'n/d' : `${num(stats.gpu)} %`;
      refs.gpu.element.dataset.na = String(stats.gpu === null);
      refs.gpu.element.title = stats.gpu === null ? 'Windows no ofrece contadores de GPU en este equipo' : '';
      refs.net.value.textContent = `↓ ${rate(stats.net_down_kbps)}  ↑ ${rate(stats.net_up_kbps)}`;
    };

    return {
      el: root,
      show() {
        unsubscribe?.();
        clear();
        unsubscribe = env.stats.add(paint);
      },
      hide() { unsubscribe?.(); unsubscribe = null; },
      dispose() { unsubscribe?.(); unsubscribe = null; },
    };
  },
};
