// Herramientas: captura de pantalla, recorte, grabación (Xbox Game Bar) y selector de color.
// Native side: src-tauri/src/capture.rs. Color picking prefers the WebView's EyeDropper API and
// falls back to a native full-screen picker when WebView2 rejects it (known WebView2 158 regression:
// open() aborts instantly), see pickColor().
import { animateIn, animateOut, duration, ease, keyedList, morphText, motionEnabled, ms, swapContent } from '../motion';
import type { TabContext, TabHandle, TabModule } from './types';
import './tools.css';

// ───────────── Icons (24x24 stroke) ─────────────
const icons = {
  tab: '<path d="M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94z"/>',
  capture: '<path d="M4 8V6a2 2 0 0 1 2-2h2"/><path d="M16 4h2a2 2 0 0 1 2 2v2"/><path d="M20 16v2a2 2 0 0 1-2 2h-2"/><path d="M8 20H6a2 2 0 0 1-2-2v-2"/><circle cx="12" cy="12" r="3"/>',
  snip: '<circle cx="6" cy="6.5" r="2.5"/><circle cx="6" cy="17.5" r="2.5"/><path d="M8.2 8 20 18"/><path d="M8.2 16 20 6"/>',
  record: '<circle cx="12" cy="12" r="8.5"/><circle cx="12" cy="12" r="3.2"/>',
  picker: '<path d="M20.5 3.5a2.1 2.1 0 0 0-3 0L14 7l-1.5-1.5-1.5 1.5 6 6 1.5-1.5L17 10l3.5-3.5a2.1 2.1 0 0 0 0-3z"/><path d="m13 9-8 8v3h3l8-8"/>',
  folder: '<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>',
  copy: '<rect x="9" y="9" width="11" height="11" rx="2.5"/><path d="M5 15V6.5A2.5 2.5 0 0 1 7.5 4H15"/>',
  check: '<path d="m5 12.5 4.5 4.5L19 7.5"/>',
  alert: '<circle cx="12" cy="12" r="9"/><path d="M12 7.5v5.5"/><path d="M12 16.5v.01"/>',
  trash: '<path d="M4 7h16"/><path d="M10 11v6"/><path d="M14 11v6"/><path d="M6 7l1 12a2 2 0 0 0 2 2h6a2 2 0 0 0 2-2l1-12"/><path d="M9 7V4h6v3"/>',
} as const;

// ───────────── Native contract ─────────────
type CaptureResult = {
  path: string; folder: string; file_name: string; width: number; height: number; bytes: number;
  thumbnail: string; clipboard: boolean; clipboard_error: string | null;
};
type GameBarOutcome = { target: string | null };
type PickSample = { x: number; y: number; hex: string | null; grid: string };
type PickEnd = { hex: string | null };
type EyeDropperConstructor = new () => { open(options?: { signal?: AbortSignal }): Promise<{ sRGBHex: string }> };

type CaptureSettings = { hidden: boolean };
let captureHidden = false;

function applyCaptureSettings(settings: CaptureSettings): void {
  captureHidden = settings.hidden;
  document.querySelectorAll<HTMLButtonElement>('.tl-capture-hidden').forEach((toggle) => {
    toggle.setAttribute('aria-checked', String(captureHidden));
  });
}
const COLORS_KEY = 'tools-colors';
const MAX_COLORS = 12;
const GRID = 11;
/** EyeDropper that rejects with AbortError this fast was not cancelled by a person (WebView2 158 bug). */
const INSTANT_ABORT_MS = 350;
const HEX_PATTERN = /^#[0-9A-F]{6}$/;

function messageOf(error: unknown): string {
  if (typeof error === 'string' && error) return error;
  if (error instanceof Error && error.message) return error.message;
  return 'Ha ocurrido un error inesperado.';
}

function el<K extends keyof HTMLElementTagNameMap>(tag: K, className = '', html = ''): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (html) node.innerHTML = html;
  return node;
}

function normalizeHex(value: string): string | null {
  const hex = value.trim().toUpperCase();
  return HEX_PATTERN.test(hex) ? hex : null;
}

function rgbOf(hex: string): [number, number, number] {
  const n = parseInt(hex.slice(1), 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}

function hslOf([r, g, b]: [number, number, number]): [number, number, number] {
  const rn = r / 255, gn = g / 255, bn = b / 255;
  const max = Math.max(rn, gn, bn), min = Math.min(rn, gn, bn);
  const l = (max + min) / 2;
  const d = max - min;
  if (d === 0) return [0, 0, Math.round(l * 100)];
  const s = d / (1 - Math.abs(2 * l - 1));
  let h = max === rn ? ((gn - bn) / d) % 6 : max === gn ? (bn - rn) / d + 2 : (rn - gn) / d + 4;
  h = Math.round(h * 60);
  if (h < 0) h += 360;
  return [h, Math.round(s * 100), Math.round(l * 100)];
}

function formats(hex: string): { hex: string; rgb: string; hsl: string; rgbCss: string; hslCss: string } {
  const rgb = rgbOf(hex);
  const [h, s, l] = hslOf(rgb);
  return {
    hex,
    rgb: rgb.join(', '),
    hsl: `${h}, ${s}%, ${l}%`,
    rgbCss: `rgb(${rgb.join(', ')})`,
    hslCss: `hsl(${h}, ${s}%, ${l}%)`,
  };
}

const sizeFormat = new Intl.NumberFormat('es-ES', { maximumFractionDigits: 1 });
function formatBytes(bytes: number): string {
  return bytes >= 1024 * 1024 ? `${sizeFormat.format(bytes / 1024 / 1024)} MB` : `${sizeFormat.format(Math.max(1, bytes / 1024))} KB`;
}

function loadColors(context: TabContext): string[] {
  const stored = context.load<unknown>(COLORS_KEY, []);
  if (!Array.isArray(stored)) return [];
  const seen = new Set<string>();
  for (const item of stored) {
    const hex = typeof item === 'string' ? normalizeHex(item) : null;
    if (hex) seen.add(hex);
  }
  return [...seen].slice(0, MAX_COLORS);
}

type Tool = 'capture' | 'snip' | 'record' | 'color';

const tools: TabModule = {
  id: 'tools',
  label: 'Herramientas',
  icon: icons.tab,
  order: 70,

  start(context) {
    if (!context.native) return;
    void (async () => {
      try {
        await context.listen<CaptureSettings>('capture-settings', applyCaptureSettings);
        applyCaptureSettings(await context.invoke<CaptureSettings>('capture_get_settings'));
      } catch (error) {
        context.showError(messageOf(error));
      }
    })();
  },

  settings(root, context) {
    root.innerHTML = `
      <div class="appearance-row tl-setting">
        <label id="tl-hide-label">Ocultar todas las islas en capturas <span class="wi-muted">Opción compartida · Windows 10 (2004) o posterior</span></label>
        <button class="wi-switch tl-capture-hidden" type="button" role="switch" aria-checked="false" aria-labelledby="tl-hide-label" aria-describedby="tl-hide-message"></button>
      </div>
      <div class="tl-set-message" id="tl-hide-message" role="status" aria-live="polite"></div>`;
    const toggle = root.querySelector<HTMLButtonElement>('.wi-switch')!;
    const message = root.querySelector<HTMLElement>('.tl-set-message')!;
    toggle.setAttribute('aria-checked', String(captureHidden));
    toggle.addEventListener('click', () => {
      const next = toggle.getAttribute('aria-checked') !== 'true';
      toggle.setAttribute('aria-checked', String(next));
      toggle.disabled = true;
      const request = context.native
        ? context.invoke('capture_hide_island', { hidden: next })
        : Promise.reject('Esta opción solo está disponible en la aplicación de Windows.');
      request.then(() => {
        swapContent(message, null);
      }, (error) => {
        toggle.setAttribute('aria-checked', String(captureHidden));
        const note = el('p', 'tl-set-error');
        note.textContent = messageOf(error);
        swapContent(message, note);
      }).finally(() => { toggle.disabled = false; });
    });
  },

  mount(root, context): TabHandle {
    root.classList.add('tab-root', 'tl-root');
    const icon = (name: keyof typeof icons, extra = ''): string => context.icon(icons[name], extra);

    async function call<T = void>(command: string, args?: Record<string, unknown>): Promise<T> {
      if (!context.native) throw 'Esta herramienta solo está disponible en la aplicación de Windows.';
      return context.invoke<T>(command, args);
    }

    // ───────────── Skeleton ─────────────
    const tiles = el('nav', 'tl-tiles');
    tiles.setAttribute('aria-label', 'Herramientas');
    const stage = el('section', 'tl-stage');
    stage.setAttribute('aria-label', 'Resultado de la herramienta');
    const toasts = el('div', 'tl-toasts');
    root.append(tiles, stage, toasts);

    const tileDefs: { tool: Tool; icon: keyof typeof icons; label: string }[] = [
      { tool: 'capture', icon: 'capture', label: 'Captura de pantalla' },
      { tool: 'snip', icon: 'snip', label: 'Recorte' },
      { tool: 'record', icon: 'record', label: 'Iniciar/detener grabación (Game Bar)' },
      { tool: 'color', icon: 'picker', label: 'Selector de color' },
    ];
    const tileButtons = new Map<Tool, HTMLButtonElement>();
    for (const def of tileDefs) {
      const button = el('button', 'wi-tile tl-tile', `<span class="tl-ico">${icon(def.icon)}</span><span class="tl-label">${def.label}</span>`);
      button.type = 'button';
      button.setAttribute('aria-pressed', 'false');
      button.dataset.tool = def.tool;
      tileButtons.set(def.tool, button);
      tiles.append(button);
    }
    const busy = (tool: Tool, on: boolean): void => {
      const button = tileButtons.get(tool)!;
      button.dataset.busy = String(on);
      button.setAttribute('aria-busy', String(on));
    };

    // ───────────── Toasts ─────────────
    const timers = new Set<number>();
    const later = (callback: () => void, delay: number): number => {
      const id = window.setTimeout(() => { timers.delete(id); callback(); }, delay);
      timers.add(id);
      return id;
    };
    function dismiss(toast: HTMLElement): void {
      if (toast.dataset.exiting) return;
      void animateOut(toast, { y: 8, scale: .96 }).then((done) => { if (done) toast.remove(); });
    }
    function toast(kind: 'ok' | 'error', text: string): void {
      for (const old of [...toasts.children] as HTMLElement[]) {
        if (!old.dataset.exiting && old.textContent === text) dismiss(old);
      }
      const live = [...toasts.children].filter((c) => !(c as HTMLElement).dataset.exiting);
      for (const old of live.slice(0, Math.max(0, live.length - 1))) dismiss(old as HTMLElement);
      const node = el('div', 'tl-toast', `${icon(kind === 'ok' ? 'check' : 'alert')}<span></span>`);
      node.dataset.kind = kind;
      node.setAttribute('role', kind === 'ok' ? 'status' : 'alert');
      node.querySelector('span')!.textContent = text;
      node.addEventListener('click', () => dismiss(node));
      toasts.append(node);
      void animateIn(node, { y: 12, scale: .94 }, { duration: duration.slow, easing: ease.spring });
      later(() => dismiss(node), kind === 'ok' ? 2600 : 5200);
    }
    const fail = (error: unknown): string => {
      const text = messageOf(error);
      toast('error', text);
      return text;
    };

    // ───────────── Stage views ─────────────
    const view = (name: string): HTMLElement => {
      const node = el('div', `tl-view tl-view-${name}`);
      return node;
    };
    const heading = (text: string): HTMLElement => el('h3', 'wi-title tl-heading', text);

    // Idle
    const idleView = view('idle');
    idleView.innerHTML = `<div class="wi-empty">${icon('tab')}<span>Elige una herramienta</span><span class="wi-muted">Captura, recorte, grabación o color</span></div>`;

    // Capture
    const captureView = view('capture');
    const captureBody = el('div', 'tl-body');
    captureView.append(heading('Captura de pantalla'), captureBody);

    const loadingCard = (): HTMLElement => {
      const node = el('div', 'tl-card tl-center');
      node.setAttribute('role', 'status');
      node.innerHTML = `<span class="tl-spinner" aria-hidden="true"></span><span class="wi-muted">Capturando…</span>`;
      return node;
    };
    const errorCard = (text: string, retry: () => void): HTMLElement => {
      const node = el('div', 'tl-card tl-center tl-error');
      node.innerHTML = `${icon('alert')}<strong class="wi-text">No se pudo completar</strong><span class="wi-muted tl-msg"></span>`;
      node.querySelector('.tl-msg')!.textContent = text;
      const button = el('button', 'wi-btn', 'Reintentar');
      button.type = 'button';
      button.addEventListener('click', retry);
      node.append(button);
      return node;
    };
    const resultCard = (result: CaptureResult): HTMLElement => {
      const node = el('div', 'tl-card tl-result');
      const frame = el('div', 'tl-thumb');
      const image = el('img');
      image.alt = `Miniatura de la captura ${result.file_name}`;
      image.decoding = 'async';
      image.src = result.thumbnail;
      frame.append(image);
      const info = el('div', 'tl-info');
      info.innerHTML = `<strong class="wi-text tl-saved">${icon('check')}Captura guardada</strong><span class="wi-muted wi-num"></span><span class="wi-muted tl-clip"></span>`;
      const [meta, clip] = info.querySelectorAll<HTMLElement>('.wi-muted');
      meta.textContent = `${result.width} × ${result.height} · ${formatBytes(result.bytes)}`;
      clip.textContent = result.clipboard ? 'Copiada al portapapeles' : `No se copió: ${result.clipboard_error ?? 'portapapeles no disponible'}`;
      clip.classList.toggle('tl-warn', !result.clipboard);
      const open = el('button', 'wi-btn tl-open', `${icon('folder')}Abrir carpeta`);
      open.type = 'button';
      open.title = result.path;
      open.addEventListener('click', () => {
        call('capture_open_folder').catch(fail);
      });
      node.append(frame, info, open);
      return node;
    };

    let capturing = false;
    async function capture(): Promise<void> {
      if (capturing) return;
      capturing = true;
      busy('capture', true);
      showTool('capture');
      swapContent(captureBody, loadingCard());
      try {
        const result = await call<CaptureResult>('capture_screen');
        const card = resultCard(result);
        swapContent(captureBody, card);
        const thumb = card.querySelector<HTMLElement>('.tl-thumb')!;
        if (motionEnabled()) {
          thumb.animate([{ transform: 'scale(.9)', opacity: .2 }, { transform: 'scale(1)', opacity: 1 }], { duration: ms(duration.slow + 80), easing: ease.spring });
        }
        if (result.clipboard_error) toast('error', `Captura guardada, pero no se copió: ${result.clipboard_error}`);
        else toast('ok', result.clipboard ? 'Captura guardada y copiada' : 'Captura guardada');
      } catch (error) {
        swapContent(captureBody, errorCard(fail(error), () => void capture()));
      } finally {
        capturing = false;
        busy('capture', false);
      }
    }

    // Snip
    const snipView = view('snip');
    const snipBody = el('div', 'tl-card tl-note');
    snipBody.innerHTML = `${icon('snip', 'tl-note-icon')}<p class="wi-text tl-status" role="status" aria-live="polite"></p><p class="wi-muted">Arrastra para elegir la zona. El resultado lo gestiona la Herramienta Recortes de Windows.</p>`;
    snipView.append(heading('Recorte'), snipBody);
    const snipStatus = snipBody.querySelector<HTMLElement>('.tl-status')!;
    async function snip(): Promise<void> {
      showTool('snip');
      snipStatus.classList.remove('tl-warn');
      morphText(snipStatus, 'Abriendo el recorte de Windows…');
      busy('snip', true);
      try {
        await call('snip_start');
        morphText(snipStatus, 'Recorte abierto: elige la zona en pantalla.');
      } catch (error) {
        morphText(snipStatus, fail(error));
        snipStatus.classList.add('tl-warn');
      } finally {
        busy('snip', false);
      }
    }

    // Record (Xbox Game Bar)
    const recordView = view('record');
    const recordBody = el('div', 'tl-card tl-note');
    recordBody.innerHTML = `${icon('record', 'tl-note-icon')}<p class="wi-text tl-status" role="status" aria-live="polite"></p>
      <p class="wi-muted">No puedo saber si Game Bar está grabando: pulsa de nuevo para detener.</p>
      <p class="wi-muted tl-hint">Graba la ventana activa. Si no ocurre nada, activa Xbox Game Bar en Configuración › Juegos.</p>`;
    recordView.append(heading('Grabación de pantalla'), recordBody);
    const recordStatus = recordBody.querySelector<HTMLElement>('.tl-status')!;
    async function record(): Promise<void> {
      showTool('record');
      recordStatus.classList.remove('tl-warn');
      morphText(recordStatus, 'Enviando Win+Alt+R…');
      busy('record', true);
      try {
        const outcome = await call<GameBarOutcome>('gamebar_toggle_record');
        const text = outcome.target ? `Atajo Win+Alt+R enviado a «${outcome.target}».` : 'Atajo Win+Alt+R enviado.';
        morphText(recordStatus, text);
        toast('ok', 'Atajo de grabación enviado');
      } catch (error) {
        morphText(recordStatus, fail(error));
        recordStatus.classList.add('tl-warn');
      } finally {
        busy('record', false);
      }
    }

    // Color
    let colors = loadColors(context);
    let current: string | null = colors[0] ?? null;
    let picking = false;
    let cancelPick: (() => void) | null = null;
    let eyedropperBroken = false;

    const colorView = view('color');
    const colorHead = el('div', 'tl-head');
    const clearButton = el('button', 'wi-icon-btn tl-clear', icon('trash'));
    clearButton.type = 'button';
    clearButton.title = 'Borrar historial de colores';
    clearButton.setAttribute('aria-label', 'Borrar historial de colores');
    colorHead.append(heading('Selector de color'), clearButton);
    const colorMain = el('div', 'tl-main');
    const historyWrap = el('div', 'tl-history-wrap');
    const historyInner = el('div', 'tl-history-inner');
    historyInner.innerHTML = '<span class="wi-title tl-recent">Recientes</span>';
    const historyGrid = el('div', 'tl-history');
    historyGrid.setAttribute('role', 'list');
    historyGrid.setAttribute('aria-label', 'Colores recientes');
    historyInner.append(historyGrid);
    historyWrap.append(historyInner);
    colorView.append(colorHead, colorMain, historyWrap);

    // Empty state
    const colorEmpty = el('div', 'tl-card tl-center tl-color-empty');
    colorEmpty.innerHTML = `${icon('picker')}<span class="wi-muted">Aún no has elegido ningún color</span>`;

    // Current color: animated swatch + HEX / RGB / HSL copy rows
    const colorCurrent = el('div', 'tl-current');
    const swatch = el('div', 'tl-swatch');
    swatch.setAttribute('role', 'img');
    const rows = el('div', 'tl-rows');
    type Row = { key: 'hex' | 'rgb' | 'hsl'; label: string };
    const rowDefs: Row[] = [{ key: 'hex', label: 'HEX' }, { key: 'rgb', label: 'RGB' }, { key: 'hsl', label: 'HSL' }];
    const rowEls = new Map<Row['key'], { button: HTMLButtonElement; value: HTMLElement }>();
    for (const def of rowDefs) {
      const button = el('button', 'wi-btn tl-copy', `<span class="tl-fmt">${def.label}</span><span class="tl-value wi-num"></span><span class="tl-copy-icon">${icon('copy', 'tl-i-copy')}${icon('check', 'tl-i-check')}</span>`);
      button.type = 'button';
      rowEls.set(def.key, { button, value: button.querySelector<HTMLElement>('.tl-value')! });
      rows.append(button);
    }
    colorCurrent.append(swatch, rows);

    // Picking panel: EyeDropper text, or live magnifier when the native picker is used
    const pickingPanel = el('div', 'tl-card tl-picking');
    pickingPanel.innerHTML = `
      <div class="tl-lens" hidden><canvas width="${GRID}" height="${GRID}" aria-hidden="true"></canvas><span class="tl-reticle" aria-hidden="true"></span></div>
      <div class="tl-pick-text">
        <strong class="wi-text tl-pick-title" role="status">Elige un color de la pantalla</strong>
        <span class="tl-live"><i class="tl-live-dot"></i><span class="wi-num tl-live-hex">—</span></span>
        <span class="wi-muted tl-pick-hint">Clic para elegir · Esc para cancelar</span>
      </div>`;
    const lens = pickingPanel.querySelector<HTMLElement>('.tl-lens')!;
    const lensCanvas = lens.querySelector('canvas')!;
    const lensContext = lensCanvas.getContext('2d')!;
    const lensImage = lensContext.createImageData(GRID, GRID);
    const liveHex = pickingPanel.querySelector<HTMLElement>('.tl-live-hex')!;
    const liveDot = pickingPanel.querySelector<HTMLElement>('.tl-live-dot')!;
    const pickHint = pickingPanel.querySelector<HTMLElement>('.tl-pick-hint')!;
    const live = pickingPanel.querySelector<HTMLElement>('.tl-live')!;

    const colorFeedback = new Map<Row['key'], number>();
    function paintCurrent(animate: boolean): void {
      if (!current) return;
      const f = formats(current);
      swatch.style.backgroundColor = current;
      swatch.setAttribute('aria-label', `Color seleccionado ${current}`);
      const values = { hex: f.hex, rgb: f.rgb, hsl: f.hsl };
      const labels = { hex: f.hex, rgb: f.rgbCss, hsl: f.hslCss };
      for (const [key, parts] of rowEls) {
        morphText(parts.value, values[key]);
        parts.button.setAttribute('aria-label', `Copiar ${key.toUpperCase()}: ${labels[key]}`);
        parts.button.dataset.copy = labels[key];
      }
      if (animate && motionEnabled()) {
        swatch.animate([{ transform: 'scale(.8)' }, { transform: 'scale(1)' }], { duration: ms(duration.slow + 120), easing: ease.spring });
      }
    }
    for (const [key, parts] of rowEls) {
      parts.button.addEventListener('click', () => {
        const text = parts.button.dataset.copy;
        if (!text) return;
        call('copy_text', { text }).then(() => {
          parts.button.dataset.copied = 'true';
          window.clearTimeout(colorFeedback.get(key));
          colorFeedback.set(key, later(() => { delete parts.button.dataset.copied; }, 1300));
          toast('ok', `${key.toUpperCase()} copiado: ${text}`);
        }, fail);
      });
    }

    const history = keyedList<string>(historyGrid, {
      key: (hex) => hex,
      mode: 'grid',
      create: (hex) => {
        const button = el('button', 'tl-dot');
        button.type = 'button';
        button.setAttribute('role', 'listitem');
        button.style.backgroundColor = hex;
        button.title = hex;
        button.setAttribute('aria-label', `Usar el color ${hex}`);
        button.setAttribute('aria-pressed', String(hex === current));
        button.addEventListener('click', () => select(hex, false));
        return button;
      },
      update: (node, hex) => node.setAttribute('aria-pressed', String(hex === current)),
    });

    function syncColors(): void {
      history.sync(colors);
      historyWrap.dataset.open = String(colors.length > 0);
      clearButton.disabled = colors.length === 0;
      clearButton.dataset.visible = String(colors.length > 0);
    }

    function showColorMain(): void {
      if (picking) swapContent(colorMain, pickingPanel);
      else swapContent(colorMain, current ? colorCurrent : colorEmpty);
    }

    function select(hex: string, remember: boolean): void {
      const changed = hex !== current;
      current = hex;
      if (remember) {
        colors = [hex, ...colors.filter((c) => c !== hex)].slice(0, MAX_COLORS);
        context.save(COLORS_KEY, colors);
      }
      paintCurrent(changed || remember);
      if (!picking) showColorMain();
      syncColors();
    }

    clearButton.addEventListener('click', () => {
      colors = [];
      context.save(COLORS_KEY, colors);
      syncColors();
    });

    function paintLens(sample: PickSample): void {
      const data = lensImage.data;
      for (let i = 0; i < GRID * GRID; i += 1) {
        const o = i * 6;
        data[i * 4] = parseInt(sample.grid.slice(o, o + 2), 16);
        data[i * 4 + 1] = parseInt(sample.grid.slice(o + 2, o + 4), 16);
        data[i * 4 + 2] = parseInt(sample.grid.slice(o + 4, o + 6), 16);
        data[i * 4 + 3] = 255;
      }
      lensContext.putImageData(lensImage, 0, 0);
      liveHex.textContent = sample.hex ?? '—';
      liveDot.style.backgroundColor = sample.hex ?? 'transparent';
    }

    async function nativePick(): Promise<string | null> {
      const { promise, resolve } = Promise.withResolvers<string | null>();
      const unlisten: (() => void)[] = [];
      const finish = (): void => { cancelPick = null; for (const stop of unlisten.splice(0)) stop(); };
      try {
        unlisten.push(await context.listen<PickSample>('color-pick-sample', paintLens));
        unlisten.push(await context.listen<PickEnd>('color-pick-end', (end) => {
          finish();
          resolve(end.hex ? normalizeHex(end.hex) : null);
        }));
        lens.hidden = false;
        live.hidden = false;
        pickHint.textContent = 'Clic o Intro: elegir · Esc o clic derecho: cancelar';
        cancelPick = () => { void call('color_pick_cancel').catch(() => undefined); };
        await call('color_pick_start');
      } catch (error) {
        finish();
        throw error;
      }
      return promise;
    }

    async function pickColor(): Promise<void> {
      showTool('color');
      if (picking) { cancelPick?.(); return; }
      picking = true;
      lens.hidden = true;
      live.hidden = true;
      pickHint.textContent = 'Clic para elegir · Esc para cancelar';
      showColorMain();
      busy('color', true);
      tileButtons.get('color')!.setAttribute('aria-pressed', 'true');
      context.holdOpen('eyedropper', true);
      try {
        let result: string | null | undefined;
        const eyeDropperApi: unknown = Reflect.get(window, 'EyeDropper'); // not in lib.dom
        const EyeDropper = typeof eyeDropperApi === 'function' ? (eyeDropperApi as EyeDropperConstructor) : null;
        if (EyeDropper && !eyedropperBroken) {
          const abort = new AbortController();
          cancelPick = () => abort.abort();
          const started = performance.now();
          try {
            const picked = await new EyeDropper().open({ signal: abort.signal });
            result = normalizeHex(picked.sRGBHex);
          } catch (error) {
            const aborted = error instanceof DOMException && error.name === 'AbortError';
            if (abort.signal.aborted || (aborted && performance.now() - started >= INSTANT_ABORT_MS)) result = null; // cancelled
            else if (context.native) eyedropperBroken = true; // rejected by the WebView: use the native picker
            else throw error;
          } finally {
            cancelPick = null;
          }
        }
        if (result === undefined) result = await nativePick();
        if (result) select(result, true);
      } catch (error) {
        fail(error);
      } finally {
        picking = false;
        cancelPick = null;
        busy('color', false);
        context.holdOpen('eyedropper', false);
        showColorMain();
      }
    }

    // ───────────── Stage switching ─────────────
    const views: Record<Tool | 'idle', HTMLElement> = { idle: idleView, capture: captureView, snip: snipView, record: recordView, color: colorView };
    function showTool(tool: Tool | 'idle'): void {
      for (const [id, button] of tileButtons) button.setAttribute('aria-pressed', String(id === tool));
      swapContent(stage, views[tool]);
    }

    tileButtons.get('capture')!.addEventListener('click', () => void capture());
    tileButtons.get('snip')!.addEventListener('click', () => void snip());
    tileButtons.get('record')!.addEventListener('click', () => void record());
    tileButtons.get('color')!.addEventListener('click', () => void pickColor());

    if (current) paintCurrent(false);
    syncColors();
    showColorMain();
    showTool(colors.length > 0 ? 'color' : 'idle');

    return {
      onHide() {
        if (picking) cancelPick?.();
        for (const node of [...toasts.children] as HTMLElement[]) dismiss(node);
      },
      dispose() {
        if (picking) cancelPick?.();
        for (const id of timers) window.clearTimeout(id);
        timers.clear();
      },
    };
  },
};

export default tools;
