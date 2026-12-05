// Franja de juego: píldora de 340x30 que el shell monta en pantalla completa.
// CPU, RAM, GPU, red y hora. NO muestra FPS: Windows solo los ofrece mediante ETW o
// inyección en el juego, y no se inventan datos.
//
// Consumo: mientras está oculta no hay suscripción al evento `stats`, ni temporizadores,
// ni fotogramas de animación; el muestreador nativo se aparca al llegar el contador a 0.

import './strip.css';
import { animateIn, animateOut, duration, ease, motionEnabled, ms } from './motion';
import type { TabContext } from './tabs/types';

type Stats = {
  cpu: number;
  ram_percent: number;
  ram_used_mb: number;
  ram_total_mb: number;
  gpu: number | null;
  net_down_kbps: number;
  net_up_kbps: number;
};

const arrowDown = '<path d="M12 5v13"/><path d="m6.5 12.5 5.5 5.5 5.5-5.5"/>';
const arrowUp = '<path d="M12 19V6"/><path d="m6.5 11.5 5.5-5.5 5.5 5.5"/>';

const number = new Intl.NumberFormat('es-ES', { minimumFractionDigits: 1, maximumFractionDigits: 1, useGrouping: false });
const clock = new Intl.DateTimeFormat('es-ES', { hour: '2-digit', minute: '2-digit', hour12: false });

/** Anima un número de su valor visible al nuevo (ease-out) sin crear fotogramas en reposo. */
class Counter {
  private shown: number | null = null;
  private from = 0;
  private to = 0;
  private start = 0;
  private length = 0;
  private frame = 0;

  constructor(private readonly render: (value: number) => void) {}

  set(target: number): void {
    this.length = ms(duration.slow);
    if (this.shown === null || this.length === 0 || !motionEnabled()) {
      this.stop();
      this.shown = target;
      this.render(target);
      return;
    }
    this.from = this.shown;
    this.to = target;
    this.start = performance.now();
    if (!this.frame) this.frame = requestAnimationFrame(this.tick);
  }

  /** Cancela el movimiento; el valor mostrado se queda donde está. */
  stop(): void {
    if (this.frame) cancelAnimationFrame(this.frame);
    this.frame = 0;
  }

  /** Olvida el valor mostrado: el siguiente `set` aparece sin animar desde cero. */
  reset(): void {
    this.stop();
    this.shown = null;
  }

  private readonly tick = (now: number): void => {
    const progress = Math.min(1, (now - this.start) / this.length);
    const eased = 1 - (1 - progress) ** 3;
    this.shown = this.from + (this.to - this.from) * eased;
    this.render(this.shown);
    this.frame = progress < 1 ? requestAnimationFrame(this.tick) : 0;
  };
}

function element<K extends keyof HTMLElementTagNameMap>(tag: K, className: string, text?: string): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function setText(node: HTMLElement, text: string): void {
  if (node.textContent !== text) node.textContent = text;
}

function formatRate(kbps: number): { value: string; unit: string } {
  if (kbps < 1000) return { value: String(Math.max(0, Math.round(kbps))), unit: 'kb/s' };
  const mbps = kbps / 1000;
  return { value: mbps < 100 ? number.format(mbps) : String(Math.round(mbps)), unit: 'Mb/s' };
}

export default {
  mount(root: HTMLElement, context: TabContext): { show(): void; hide(): void } {
    const pill = element('div', 'st-pill');
    pill.hidden = true;
    pill.setAttribute('role', 'group');
    pill.setAttribute('aria-label', 'Rendimiento del sistema');

    const items: HTMLElement[] = [];
    const counters: Counter[] = [];

    /** Porcentaje con etiqueta, valor animado y barra fina. */
    const gauge = (kind: string, label: string, aria: string) => {
      const item = element('div', 'st-item');
      item.dataset.kind = kind;
      const value = element('span', 'st-val', '–');
      const fill = element('i', 'st-fill');
      const bar = element('i', 'st-bar');
      bar.append(fill);
      item.append(element('span', 'st-label', label), value, element('span', 'st-unit', '%'), bar);
      item.setAttribute('aria-label', aria);
      items.push(item);
      pill.append(item);
      const counter = new Counter((v) => setText(value, String(Math.round(v))));
      counters.push(counter);
      return { item, value, fill, counter };
    };

    /** Velocidad de red con flecha, valor animado y unidad. */
    const rate = (kind: string, arrow: string, aria: string) => {
      const item = element('div', 'st-item st-net');
      item.dataset.kind = kind;
      item.setAttribute('aria-label', aria);
      const icon = element('span', 'st-arrow');
      icon.innerHTML = context.icon(arrow);
      icon.setAttribute('aria-hidden', 'true');
      const value = element('span', 'st-val', '–');
      const unit = element('span', 'st-unit', 'kb/s');
      item.append(icon, value, unit);
      items.push(item);
      pill.append(item);
      const counter = new Counter((v) => {
        const text = formatRate(v);
        setText(value, text.value);
        setText(unit, text.unit);
      });
      counters.push(counter);
      return { counter };
    };

    const cpu = gauge('cpu', 'CPU', 'Uso de CPU');
    const ram = gauge('ram', 'RAM', 'Uso de memoria');
    const gpu = gauge('gpu', 'GPU', 'Uso de GPU');
    const down = rate('down', arrowDown, 'Velocidad de bajada');
    const up = rate('up', arrowUp, 'Velocidad de subida');
    const time = element('span', 'st-time', clock.format(new Date()));
    time.setAttribute('aria-label', 'Hora');
    items.push(time);
    pill.append(time);
    root.append(pill);

    const setLevel = (item: HTMLElement, fill: HTMLElement, percent: number | null): void => {
      const value = percent === null ? 0 : Math.min(100, Math.max(0, percent));
      fill.style.setProperty('--v', String(value / 100));
      item.dataset.level = value >= 90 ? 'high' : 'normal';
    };

    let live = false;
    let gpuAvailable: boolean | null = null;

    const apply = (stats: Stats): void => {
      if (!desired) return;
      live = true;
      cpu.counter.set(stats.cpu);
      setLevel(cpu.item, cpu.fill, stats.cpu);
      ram.counter.set(stats.ram_percent);
      setLevel(ram.item, ram.fill, stats.ram_percent);
      ram.item.title = `${number.format(stats.ram_used_mb / 1024)} de ${number.format(stats.ram_total_mb / 1024)} GB`;
      const available = stats.gpu !== null;
      if (available) {
        gpu.counter.set(stats.gpu as number);
        gpu.item.removeAttribute('title');
        gpu.item.setAttribute('aria-label', 'Uso de GPU');
      } else if (gpuAvailable !== false) {
        gpu.counter.reset();
        setText(gpu.value, '–');
        gpu.item.title = 'Windows no ofrece contadores de GPU en este equipo';
        gpu.item.setAttribute('aria-label', 'Uso de GPU no disponible');
      }
      gpuAvailable = available;
      gpu.item.dataset.unavailable = String(!available);
      setLevel(gpu.item, gpu.fill, stats.gpu);
      down.counter.set(stats.net_down_kbps);
      up.counter.set(stats.net_up_kbps);
    };

    // ---- ciclo de vida: suscripción y muestreo solo mientras la franja está visible ----
    let desired = false;
    let running = false;
    let syncing = false;
    let unlisten: (() => void) | null = null;
    let clockTimer = 0;

    const tickClock = (): void => {
      setText(time, clock.format(new Date()));
      clockTimer = window.setTimeout(tickClock, 60_000 - (Date.now() % 60_000) + 50);
    };

    // Un solo bucle serializa start/stop: show/hide rápidos terminan en el último estado pedido
    // y cada `stats_start` queda equilibrado por su `stats_stop`.
    const sync = async (): Promise<void> => {
      if (syncing) return;
      syncing = true;
      try {
        while (running !== desired) {
          if (desired) {
            try {
              unlisten = await context.listen<Stats>('stats', apply);
              await context.invoke('stats_start');
              running = true;
            } catch {
              unlisten?.();
              unlisten = null;
              if (context.native) context.showError('No se pudieron leer las estadísticas del sistema.');
              break;
            }
          } else {
            unlisten?.();
            unlisten = null;
            running = false;
            try {
              await context.invoke('stats_stop');
            } catch {
              if (context.native) context.showError('No se pudo detener la lectura de estadísticas del sistema.');
            }
          }
        }
      } finally {
        syncing = false;
      }
      if (running && desired && !live) {
        // Primera lectura inmediata: el evento periódico llega un segundo después.
        context.invoke<Stats>('stats_now').then((stats) => { if (!live) apply(stats); }, () => undefined);
      }
    };

    return {
      show(): void {
        desired = true;
        pill.hidden = false;
        void animateIn(pill, { y: -8, scale: .96 }, { duration: duration.base, easing: ease.spring });
        items.forEach((item, index) => {
          void animateIn(item, { y: 4 }, { duration: duration.base, delay: 40 + index * 28 });
        });
        pill.style.setProperty('--st-dur', `${ms(520)}ms`);
        window.clearTimeout(clockTimer);
        tickClock();
        void sync();
      },

      hide(): void {
        desired = false;
        live = false;
        window.clearTimeout(clockTimer);
        clockTimer = 0;
        counters.forEach((counter) => counter.reset());
        void sync();
        void animateOut(pill, { y: -6, scale: .97 }).then((done) => {
          if (done && !desired) pill.hidden = true;
        });
      },
    };
  },
};
