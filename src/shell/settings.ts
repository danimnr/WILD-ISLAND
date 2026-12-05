// Ajustes: Aspecto · Tamaño · Comportamiento · Funciones. Pure UI: the island shell decides what
// preview/commit mean (native persistence, region, blur) through SettingsHost.
import { type Appearance, defaultAppearance, fonts, hex, presets } from '../appearance';
import { duration, ease, glide, release } from '../motion';
import { prefs, setPref, speedSteps } from '../prefs';
import type { TabContext, TabModule } from '../tabs/types';

export interface SettingsHost {
  appearance(): Appearance;
  /** Apply immediately (no persistence). */
  preview(patch: Partial<Appearance>): void;
  /** Persist the current preview natively. */
  commit(): void;
  attachRange(input: HTMLInputElement): void;
  attachPopup(input: HTMLElement): void;
  modules(): TabModule[];
  context: TabContext;
  tabsChanged(): void;
  /** Shell-level preference changed (accent/speed/clock): re-theme/re-render. */
  prefsChanged(): void;
}

export type SettingsPageId = 'aspecto' | 'tamano' | 'comportamiento' | 'funciones';
const pageList: ReadonlyArray<{ id: SettingsPageId; label: string }> = [
  { id: 'aspecto', label: 'Aspecto' },
  { id: 'tamano', label: 'Tamaño' },
  { id: 'comportamiento', label: 'Comportamiento' },
  { id: 'funciones', label: 'Funciones' },
];

type Sync = () => void;

function el<K extends keyof HTMLElementTagNameMap>(tag: K, className?: string, html?: string): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (html !== undefined) node.innerHTML = html;
  return node;
}

export interface Settings {
  back: HTMLButtonElement;
  message: HTMLElement;
  tabButton(id: SettingsPageId): HTMLButtonElement;
  currentPage(): SettingsPageId;
  selectPage(id: SettingsPageId, focus?: boolean, animate?: boolean): void;
  /** Re-read every control from the current appearance/preferences. */
  sync(): void;
  root: HTMLElement;
}

export function createSettings(root: HTMLElement, host: SettingsHost): Settings {
  const syncs: Sync[] = [];
  let seq = 0;
  const uid = (name: string): string => `ajuste-${name}-${seq++}`;

  const tabsBar = el('div', 'settings-tabs');
  tabsBar.setAttribute('role', 'tablist');
  tabsBar.setAttribute('aria-label', 'Secciones de ajustes');
  const pagesHost = el('div', 'settings-pages');
  const actions = el('div', 'settings-actions');
  const reset = el('button', 'wi-btn', 'Restablecer');
  reset.type = 'button';
  const message = el('p', 'settings-message');
  message.setAttribute('role', 'status');
  message.setAttribute('aria-live', 'polite');
  const back = el('button', 'wi-btn', 'Volver');
  back.type = 'button';
  back.classList.add('back-button');
  actions.append(reset, message, back);
  root.append(tabsBar, pagesHost, actions);

  // ---- control builders -------------------------------------------------------------
  const row = (label: string, control: HTMLElement, hint?: string): HTMLElement => {
    const wrapper = el('div', 'set-row');
    const text = el('div', 'set-label');
    const name = el('label', undefined, label);
    if (control.id) name.htmlFor = control.id;
    text.append(name);
    if (hint) text.append(el('small', undefined, hint));
    wrapper.append(text, control);
    return wrapper;
  };

  function toggle(label: string, read: () => boolean, write: (value: boolean) => void, hint?: string): HTMLElement {
    const button = el('button', 'wi-switch');
    button.type = 'button';
    button.id = uid('switch');
    button.setAttribute('role', 'switch');
    const paint = (): void => button.setAttribute('aria-checked', String(read()));
    button.addEventListener('click', () => { write(!read()); paint(); });
    syncs.push(paint);
    paint();
    return row(label, button, hint);
  }

  function segmented<T extends string | number>(label: string, options: ReadonlyArray<{ value: T; label: string }>, read: () => T, write: (value: T) => void, hint?: string): HTMLElement {
    const group = el('div', 'wi-segmented');
    group.setAttribute('role', 'group');
    group.setAttribute('aria-label', label);
    const buttons = options.map((option) => {
      const button = el('button', undefined, option.label);
      button.type = 'button';
      button.addEventListener('click', () => { write(option.value); paint(); });
      group.append(button);
      return [option.value, button] as const;
    });
    const paint = (): void => {
      const value = read();
      for (const [optionValue, button] of buttons) button.setAttribute('aria-pressed', String(optionValue === value));
    };
    syncs.push(paint);
    paint();
    return row(label, group, hint);
  }

  function range(label: string, min: number, max: number, step: number, read: () => number, write: (value: number, commit: boolean) => void, format: (value: number) => string): HTMLElement {
    const wrapper = el('div', 'set-row set-range');
    const input = el('input', 'wi-range');
    input.type = 'range';
    input.id = uid('range');
    input.min = String(min);
    input.max = String(max);
    input.step = String(step);
    const output = el('output', 'wi-num');
    output.htmlFor = input.id;
    const name = el('label', undefined, label);
    name.htmlFor = input.id;
    const head = el('div', 'set-range-head');
    head.append(name, output);
    const paint = (): void => {
      const value = read();
      input.value = String(value);
      output.value = format(value);
      input.style.setProperty('--fill', `${((value - min) / (max - min)) * 100}%`);
      input.setAttribute('aria-valuetext', format(value));
    };
    input.addEventListener('input', () => {
      write(Number(input.value), false);
      paint();
    });
    input.addEventListener('change', () => { write(Number(input.value), true); paint(); });
    host.attachRange(input);
    wrapper.append(head, input);
    syncs.push(paint);
    paint();
    return wrapper;
  }

  function color(label: string, read: () => number, write: (value: number, commit: boolean) => void, extra?: HTMLElement): HTMLElement {
    const control = el('div', 'color-control');
    const output = el('output', 'wi-num');
    const input = el('input');
    input.type = 'color';
    input.id = uid('color');
    output.htmlFor = input.id;
    input.addEventListener('input', () => write(Number.parseInt(input.value.slice(1), 16), false));
    input.addEventListener('change', () => write(Number.parseInt(input.value.slice(1), 16), true));
    host.attachPopup(input);
    control.append(...(extra ? [extra] : []), output, input);
    const paint = (): void => {
      const value = hex(read());
      input.value = value;
      output.value = value.toUpperCase();
    };
    syncs.push(paint);
    paint();
    return row(label, control);
  }

  const section = (title: string): HTMLElement => el('h3', 'set-section', title);

  // ---- pages ------------------------------------------------------------------------
  const pages = new Map<SettingsPageId, HTMLElement>();
  const makePage = (id: SettingsPageId): HTMLElement => {
    const page = el('div', 'settings-page scroll');
    page.id = `ajustes-${id}`;
    page.setAttribute('role', 'tabpanel');
    page.setAttribute('aria-labelledby', `pestana-${id}`);
    page.hidden = true;
    pages.set(id, page);
    pagesHost.append(page);
    return page;
  };

  // Aspecto
  {
    const page = makePage('aspecto');
    const swatches = el('div', 'preset-grid');
    swatches.setAttribute('role', 'group');
    swatches.setAttribute('aria-label', 'Temas');
    const swatchButtons = presets.map((preset) => {
      const button = el('button', 'preset');
      button.type = 'button';
      button.title = preset.label;
      button.setAttribute('aria-label', `Tema ${preset.label}`);
      button.style.setProperty('--swatch', hex(preset.color));
      button.style.setProperty('--swatch-accent', preset.accent === 'auto' ? '#b6e4bc' : preset.accent);
      button.innerHTML = '<span class="preset-dot"></span>';
      button.addEventListener('click', () => {
        host.preview({ color: preset.color });
        setPref('ui.accent', preset.accent === 'auto' ? null : preset.accent);
        host.prefsChanged();
        host.commit();
        syncAll();
      });
      swatches.append(button);
      return [preset, button] as const;
    });
    syncs.push(() => {
      for (const [preset, button] of swatchButtons) {
        const active = host.appearance().color === preset.color && (preset.accent === prefs.accent() || (preset.accent === 'auto' && prefs.accent() === 'auto'));
        button.setAttribute('aria-pressed', String(active));
      }
    });
    page.append(
      section('Tema'), swatches,
      color('Color de la barra', () => host.appearance().color, (value, commit) => { host.preview({ color: value }); if (commit) host.commit(); syncAll(); }),
    );
    const autoAccent = el('button', 'wi-btn', 'Auto');
    autoAccent.type = 'button';
    autoAccent.addEventListener('click', () => { setPref('ui.accent', null); host.prefsChanged(); syncAll(); });
    page.append(
      color('Acento', () => {
        const accent = prefs.accent();
        return accent === 'auto' ? Number.parseInt(getComputedStyle(root).getPropertyValue('--accent').trim().replace('#', '') || 'b6e4bc', 16) || 0xb6e4bc : Number.parseInt(accent.slice(1), 16);
      }, (value) => { setPref('ui.accent', hex(value)); host.prefsChanged(); }, autoAccent),
      toggle('Desenfoque del fondo', () => host.appearance().blur, (value) => { host.preview({ blur: value }); host.commit(); }, 'Cristal nativo de Windows'),
    );
    const fontGrid = el('div', 'font-grid');
    fontGrid.setAttribute('role', 'group');
    fontGrid.setAttribute('aria-label', 'Fuente');
    const fontButtons = fonts.map((font) => {
      const button = el('button', 'font-chip', `<span style="font-family:${font.family}">Aa</span><small>${font.label}</small>`);
      button.type = 'button';
      button.addEventListener('click', () => { host.preview({ font: font.id }); host.commit(); syncAll(); });
      fontGrid.append(button);
      return [font.id, button] as const;
    });
    syncs.push(() => { for (const [id, button] of fontButtons) button.setAttribute('aria-pressed', String(id === host.appearance().font)); });
    page.append(section('Fuente'), fontGrid);
    page.append(segmented('Animaciones', speedSteps.map((step) => ({ value: step.value, label: step.label })), () => {
      const speed = prefs.speed();
      return speedSteps.reduce((best, step) => Math.abs(step.value - speed) < Math.abs(best.value - speed) ? step : best).value;
    }, (value) => { setPref('ui.speed', value); host.prefsChanged(); }, 'Velocidad de todas las transiciones'));
  }

  // Tamaño
  {
    const page = makePage('tamano');
    page.append(
      range('Ancho', 280, 560, 1, () => host.appearance().width, (value, commit) => { host.preview({ width: value }); if (commit) host.commit(); }, (value) => `${value} px`),
      range('Alto', 32, 64, 1, () => host.appearance().height, (value, commit) => { host.preview({ height: value }); if (commit) host.commit(); }, (value) => `${value} px`),
    );
    const preview = el('div', 'size-preview-track');
    preview.setAttribute('aria-hidden', 'true');
    preview.title = 'Vista compacta a escala 25 %';
    preview.innerHTML = '<span class="size-preview"><span class="size-preview-surface"></span></span>';
    page.append(preview);
  }

  // Comportamiento
  {
    const page = makePage('comportamiento');
    page.append(
      toggle('Ocultar hasta pasar el ratón', () => host.appearance().auto_hide, (value) => { host.preview({ auto_hide: value }); host.commit(); }, 'La isla se esconde en el borde superior y reaparece al apoyar el ratón'),
      segmented('En pantalla completa', [{ value: 'hide' as const, label: 'Ocultar' }, { value: 'strip' as const, label: 'Tira de estado' }], () => host.appearance().fullscreen, (value) => { host.preview({ fullscreen: value }); host.commit(); }, 'La tira muestra CPU, RAM, GPU y red sobre juegos en ventana sin bordes'),
      range('Retardo al abrir', 0, 800, 20, () => prefs.openDelay(), (value) => { setPref('ui.openDelay', value); host.prefsChanged(); }, (value) => value === 0 ? 'Inmediato' : `${value} ms`),
      range('Retardo al cerrar', 60, 1500, 20, () => prefs.closeDelay(), (value) => { setPref('ui.closeDelay', value); host.prefsChanged(); }, (value) => `${value} ms`),
      range('Retardo al ocultar', 200, 3000, 50, () => prefs.hideDelay(), (value) => { setPref('ui.hideDelay', value); host.prefsChanged(); }, (value) => `${(value / 1000).toFixed(1)} s`),
      segmented('Formato de hora', [{ value: 'auto' as const, label: 'Auto' }, { value: '12' as const, label: '12 h' }, { value: '24' as const, label: '24 h' }], () => prefs.hour(), (value) => { setPref('ui.hour', value); host.prefsChanged(); }),
      toggle('Fecha en la cápsula', () => prefs.compactDate(), (value) => { setPref('ui.compactDate', value); host.prefsChanged(); }, 'Muestra el día junto a la hora'),
      segmented('Al abrir mostrar', [{ value: 'last' as const, label: 'Última sección' }, { value: 'home' as const, label: 'Inicio' }], () => prefs.startTab(), (value) => { setPref('ui.startTab', value); }),
    );
  }

  // Funciones
  const functions = makePage('funciones');
  const functionsSync = (): void => {
    functions.replaceChildren();
    functions.append(section('Secciones visibles'));
    const list = el('div', 'tab-toggles');
    for (const module of host.modules().filter((candidate) => !candidate.hidden && candidate.id !== 'home')) {
      const item = el('button', 'wi-chip tab-toggle', `<svg class="icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${module.icon}</svg>${module.label}`);
      item.type = 'button';
      const hidden = prefs.hiddenTabs().includes(module.id);
      item.setAttribute('aria-pressed', String(!hidden));
      item.addEventListener('click', () => {
        const current = prefs.hiddenTabs();
        setPref('ui.tabsHidden', current.includes(module.id) ? current.filter((id) => id !== module.id) : [...current, module.id]);
        host.tabsChanged();
        functionsSync();
      });
      list.append(item);
    }
    functions.append(list);
    for (const module of host.modules()) {
      if (!module.settings) continue;
      const block = el('div', 'module-settings');
      block.append(section(module.label));
      try { module.settings(block, host.context); } catch (error) { console.error(error); }
      functions.append(block);
    }
  };

  // ---- page switching (animated, interruptible) --------------------------------------
  let currentPage: SettingsPageId = 'aspecto';
  const tabButtons = pageList.map((page, index) => {
    const button = el('button', 'settings-tab', page.label);
    button.type = 'button';
    button.id = `pestana-${page.id}`;
    button.setAttribute('role', 'tab');
    button.setAttribute('aria-controls', `ajustes-${page.id}`);
    button.addEventListener('click', () => selectPage(page.id));
    tabsBar.append(button);
    return [page.id, button, index] as const;
  });

  function selectPage(id: SettingsPageId, focus = false, animate = true): void {
    const order = pageList.map((page) => page.id);
    const direction = order.indexOf(id) < order.indexOf(currentPage) ? -1 : 1;
    const previous = currentPage;
    currentPage = id;
    for (const [pageId, button] of tabButtons) {
      button.setAttribute('aria-selected', String(pageId === id));
      button.tabIndex = pageId === id ? 0 : -1;
      if (pageId === id && focus) button.focus({ preventScroll: true });
    }
    if (id === 'funciones') functionsSync();
    reset.hidden = id === 'funciones';
    reset.setAttribute('aria-label', id === 'aspecto' ? 'Restablecer aspecto' : id === 'tamano' ? 'Restablecer tamaño' : 'Restablecer comportamiento');
    syncAll();
    const next = pages.get(id)!;
    if (previous !== id) {
      const leaving = pages.get(previous)!;
      leaving.inert = true;
      const exit = animate ? glide(leaving, { opacity: 0, transform: `translateX(${-direction * 12}px)` }, { duration: duration.fast + 20, easing: ease.in }) : null;
      const hide = (): void => { if (currentPage !== previous) { leaving.hidden = true; release(leaving); } };
      if (exit) void exit.finished.then(hide, () => undefined); else hide();
    }
    const wasHidden = next.hidden;
    next.hidden = false;
    next.inert = false;
    if (animate && wasHidden) {
      Object.assign(next.style, { opacity: '0', transform: `translateX(${direction * 12}px)` });
      void next.offsetWidth;
    }
    const enter = glide(next, { opacity: 1, transform: 'none' }, { duration: duration.base, easing: ease.out, delay: animate && wasHidden ? 40 : 0 });
    if (enter) void enter.finished.then(() => { if (currentPage === id) release(next); }, () => undefined); else release(next);
  }

  tabsBar.addEventListener('keydown', (event) => {
    if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return;
    event.preventDefault();
    const order = pageList.map((page) => page.id);
    const index = order.indexOf(currentPage);
    const next = event.key === 'Home' ? 0 : event.key === 'End' ? order.length - 1
      : (index + (event.key === 'ArrowRight' ? 1 : -1) + order.length) % order.length;
    selectPage(order[next], true);
  });

  reset.addEventListener('click', () => {
    if (currentPage === 'aspecto') {
      host.preview({ color: defaultAppearance.color, blur: defaultAppearance.blur, font: defaultAppearance.font });
      setPref('ui.accent', null);
      setPref('ui.speed', null);
    } else if (currentPage === 'tamano') {
      host.preview({ width: defaultAppearance.width, height: defaultAppearance.height });
    } else {
      host.preview({ auto_hide: defaultAppearance.auto_hide, fullscreen: defaultAppearance.fullscreen });
      for (const key of ['ui.openDelay', 'ui.closeDelay', 'ui.hideDelay', 'ui.hour', 'ui.compactDate', 'ui.startTab']) setPref(key, null);
    }
    host.prefsChanged();
    host.commit();
    syncAll();
  });

  function syncAll(): void {
    for (const sync of syncs) sync();
  }

  return {
    back,
    message,
    tabButton: (id: SettingsPageId): HTMLButtonElement => tabButtons.find(([pageId]) => pageId === id)![1],
    currentPage: (): SettingsPageId => currentPage,
    selectPage,
    sync: syncAll,
    root,
  };
}
