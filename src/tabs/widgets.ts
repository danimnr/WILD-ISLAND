// Widgets tab: an editable 2-column grid of local widgets (no network).
// Frontend only. Widgets live in ./wg/*; this file owns the grid, edit mode, drag-reorder,
// the add-picker / sheet overlay, persistence and the visibility lifecycle.
import './widgets.css';
import { animateIn, animateOut, duration, ease, keyedList, morphText, ms, swapContent } from '../motion';
import type { TabContext, TabHandle, TabModule } from './types';
import { I, StatsHub, h, loadPrefs, onPrefs, prefs, pulse, setPrefs, ticker, uid } from './wg/core';
import type { Def, Env, Kind, Prefs, Runtime, SheetApi, Size } from './wg/core';
import { calendarDef, clockDef, progressDef, worldDef } from './wg/clocks';
import { batteryDef, perfDef } from './wg/system';
import { calcDef, noteDef, stopwatchDef, timerDef, todoDef } from './wg/tools';

const CATALOG: ReadonlyArray<Def<any>> = [clockDef, worldDef, calendarDef, todoDef, noteDef, timerDef, stopwatchDef, calcDef, progressDef, perfDef, batteryDef];
const defOf = (kind: Kind): Def<unknown> | undefined => CATALOG.find((def) => def.kind === kind);

interface Instance { id: string; kind: Kind; size: Size; data: unknown }
interface Mounted { inst: Instance; rt: Runtime; tile: HTMLElement; card: HTMLElement; content: HTMLElement; edit: HTMLElement; grip: HTMLButtonElement; resize: HTMLButtonElement | null }

const DEFAULT_LAYOUT: ReadonlyArray<[Kind, Size]> = [['clock', 1], ['progress', 1], ['calendar', 2], ['world', 2], ['perf', 2]];
const MAX_WIDGETS = 40;

const isObject = (value: unknown): value is Record<string, unknown> => typeof value === 'object' && value !== null;

function freshInstance(kind: Kind, size?: Size): Instance {
  const def = defOf(kind)!;
  return { id: uid(), kind, size: size && def.sizes.includes(size) ? size : def.sizes[0], data: def.fix(null) };
}

function loadLayout(ctx: TabContext): Instance[] {
  const raw = ctx.load<unknown>('widgets.layout', null);
  if (!isObject(raw) || !Array.isArray(raw.items)) return DEFAULT_LAYOUT.map(([kind, size]) => freshInstance(kind, size));
  const seen = new Set<string>();
  const items: Instance[] = [];
  for (const entry of raw.items.slice(0, MAX_WIDGETS)) {
    if (!isObject(entry) || typeof entry.id !== 'string' || typeof entry.kind !== 'string' || seen.has(entry.id)) continue;
    const def = defOf(entry.kind as Kind);
    if (!def) continue;
    seen.add(entry.id);
    items.push({ id: entry.id, kind: def.kind, size: def.sizes.includes(entry.size as Size) ? entry.size as Size : def.sizes[0], data: def.fix(entry.data) });
  }
  return items;
}

interface Drag {
  id: string;
  tile: HTMLElement;
  card: HTMLElement;
  pointerId: number;
  sx: number; sy: number; px: number; py: number;
  gx: number; gy: number;
  active: boolean;
  blocked: string | null;
  raf: number;
}

const widgets: TabModule = {
  id: 'widgets',
  label: 'Widgets',
  icon: I.widgets,
  order: 50,

  mount(root, ctx): TabHandle {
    loadPrefs(ctx);
    const items = loadLayout(ctx);
    const stats = new StatsHub(ctx);
    const mounted = new Map<string, Mounted>();
    let visible = false;
    let editing = false;
    let drag: Drag | null = null;

    // ------------------------------------------------------------ persistence
    let saveTimer = 0;
    let waiters: Array<() => void> = [];
    const flush = (): void => {
      clearTimeout(saveTimer);
      saveTimer = 0;
      ctx.save('widgets.layout', { v: 1, items });
      const done = waiters;
      waiters = [];
      for (const resolve of done) resolve();
    };
    const save = (): Promise<void> => {
      const { promise, resolve } = Promise.withResolvers<void>();
      waiters.push(resolve);
      clearTimeout(saveTimer);
      saveTimer = window.setTimeout(flush, 300);
      return promise;
    };

    // ------------------------------------------------------------ skeleton
    const wrap = h('div', 'tab-root wg');
    wrap.innerHTML = `
      <div class="wg-main">
        <header class="wg-head">
          <h2 class="wi-title">Widgets</h2>
          <div class="wg-head-actions">
            <button class="wi-btn wg-add" type="button" aria-label="Añadir widget">${ctx.icon(I.plus)}<span>Añadir</span></button>
            <button class="wi-btn wg-edit-toggle" type="button" aria-pressed="false" aria-label="Editar widgets">
              <span class="wg-edit-icons">${ctx.icon(I.edit, 'is-off')}${ctx.icon(I.check, 'is-on')}</span><span class="wg-edit-label">Editar</span>
            </button>
          </div>
        </header>
        <div class="wg-body">
          <div class="scroll wg-scroll"><div class="wg-grid" role="list" aria-label="Widgets"></div></div>
          <div class="wg-empty-host"></div>
        </div>
      </div>
      <div class="wg-sheet" role="dialog" aria-modal="true" aria-labelledby="wg-sheet-title" hidden>
        <div class="wg-sheet-head">
          <h3 class="wi-title" id="wg-sheet-title"></h3>
          <button class="wi-icon-btn wg-sheet-close" type="button" aria-label="Cerrar">${ctx.icon(I.close)}</button>
        </div>
        <div class="wg-sheet-body"></div>
      </div>
      <p class="sr-only wg-live" role="status" aria-live="polite" aria-atomic="true"></p>`;
    root.append(wrap);

    const q = <T extends HTMLElement>(selector: string): T => wrap.querySelector<T>(selector)!;
    const main = q('.wg-main');
    const grid = q('.wg-grid');
    const scroller = q('.wg-scroll');
    const emptyHost = q('.wg-empty-host');
    const addButton = q<HTMLButtonElement>('.wg-add');
    const editToggle = q<HTMLButtonElement>('.wg-edit-toggle');
    const editLabel = q('.wg-edit-label');
    const sheetEl = q('.wg-sheet');
    const sheetTitle = q('#wg-sheet-title');
    const sheetBody = q('.wg-sheet-body');
    const sheetClose = q<HTMLButtonElement>('.wg-sheet-close');
    const live = q('.wg-live');

    const announce = (message: string): void => {
      live.textContent = '';
      requestAnimationFrame(() => { live.textContent = message; });
    };

    const emptyEl = h('div', 'wi-empty wg-empty');
    emptyEl.innerHTML = `${ctx.icon(I.widgets)}<span>Aún no tienes widgets.</span><button class="wi-btn primary" type="button">${ctx.icon(I.plus)}Añadir widget</button>`;
    emptyEl.querySelector('button')!.addEventListener('click', () => openPicker());

    // ------------------------------------------------------------ sheet overlay
    let sheetOpen = false;
    let opener: HTMLElement | null = null;
    const sheet: SheetApi = {
      open(title, build) {
        if (!sheetOpen) opener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
        sheetOpen = true;
        sheetTitle.textContent = title;
        sheetBody.replaceChildren(build(() => sheet.close()));
        main.inert = true;
        sheetEl.hidden = false;
        void animateIn(sheetEl, { y: 12, scale: .98 });
        requestAnimationFrame(() => {
          (sheetBody.querySelector<HTMLElement>('input, button:not([disabled])') ?? sheetClose).focus({ preventScroll: true });
        });
      },
      close() {
        if (!sheetOpen) return;
        sheetOpen = false;
        main.inert = false;
        ctx.holdOpen('widgets-date', false);
        void animateOut(sheetEl, { y: 8, scale: .98 }).then((done) => {
          if (done) { sheetEl.hidden = true; sheetBody.replaceChildren(); }
        });
        opener?.focus({ preventScroll: true });
        opener = null;
      },
    };
    sheetClose.addEventListener('click', () => sheet.close());

    // ------------------------------------------------------------ tiles
    const makeEnv = (inst: Instance): Env<unknown> => ({ ctx, data: inst.data, save, stats, sheet, announce, onPrefs });

    const createTile = (inst: Instance): HTMLElement => {
      const def = defOf(inst.kind)!;
      const tile = h('div', 'wg-tile', { role: 'listitem' });
      tile.dataset.id = inst.id;
      tile.dataset.kind = inst.kind;
      tile.dataset.size = String(inst.size);
      const card = h('div', 'wg-card');
      const content = h('div', 'wg-content');
      content.inert = editing;
      let rt: Runtime;
      try {
        rt = def.mount(makeEnv(inst));
      } catch (error) {
        console.error(`Widget ${inst.kind}`, error);
        rt = { el: h('p', 'wg-broken wi-muted', {}, 'No disponible. Quita este widget y vuelve a añadirlo.') };
      }
      content.append(rt.el);

      const edit = h('div', 'wg-edit');
      edit.inert = !editing;
      const canResize = def.sizes.length > 1;
      edit.innerHTML = `
        <button class="wg-ctl wg-grip" type="button" title="Arrastra para mover. Con teclado: flechas.">${ctx.icon(I.grip)}</button>
        <span class="wg-edit-name"></span>
        ${canResize ? `<button class="wg-ctl wg-resize" type="button">${ctx.icon(I.resize)}</button>` : ''}
        <button class="wg-ctl wg-remove" type="button" aria-label="Quitar ${def.name}" title="Quitar">${ctx.icon(I.close)}</button>`;
      edit.querySelector('.wg-edit-name')!.textContent = def.name;
      const grip = edit.querySelector<HTMLButtonElement>('.wg-grip')!;
      grip.setAttribute('aria-label', `Mover ${def.name}`);
      const resize = edit.querySelector<HTMLButtonElement>('.wg-resize');

      card.append(content, edit);
      tile.append(card);
      const record: Mounted = { inst, rt, tile, card, content, edit, grip, resize };
      mounted.set(inst.id, record);
      patchTile(tile, inst);
      if (visible) rt.show?.();
      return tile;
    };

    function patchTile(tile: HTMLElement, inst: Instance): void {
      const record = mounted.get(inst.id);
      if (!record) return;
      const def = defOf(inst.kind)!;
      if (tile.dataset.size !== String(inst.size)) {
        tile.dataset.size = String(inst.size);
        void animateIn(record.card, { scale: .94 }, { duration: duration.fast + 80 });
      }
      record.resize?.setAttribute('aria-label', `${inst.size === 1 ? 'Ampliar' : 'Reducir'} ${def.name}`);
      record.resize?.setAttribute('title', inst.size === 1 ? 'Ampliar' : 'Reducir');
    }

    const list = keyedList<Instance>(grid, { mode: 'grid', key: (inst) => inst.id, create: createTile, update: patchTile });

    const updateEmpty = (): void => {
      swapContent(emptyHost, items.length === 0 ? emptyEl : null);
      emptyHost.classList.toggle('is-active', items.length === 0);
      editToggle.disabled = items.length === 0 && !editing;
    };

    const sync = (): void => {
      list.sync(items);
      updateEmpty();
    };

    // ------------------------------------------------------------ add / remove / resize / move
    const addWidget = (kind: Kind): void => {
      if (items.length >= MAX_WIDGETS) {
        announce(`Máximo ${MAX_WIDGETS} widgets.`);
        return;
      }
      const inst = freshInstance(kind);
      items.push(inst);
      sync();
      void save();
      const record = mounted.get(inst.id);
      if (record) {
        record.tile.scrollIntoView({ block: 'nearest' });
        pulse(record.card, 'wg-highlight');
      }
      announce(`Widget añadido: ${defOf(kind)!.name}`);
    };

    const removeWidget = (id: string): void => {
      const index = items.findIndex((inst) => inst.id === id);
      const record = mounted.get(id);
      if (index < 0 || !record) return;
      items.splice(index, 1);
      record.rt.dispose?.();
      mounted.delete(id);
      sync();
      void save();
      const next = items[Math.min(index, items.length - 1)];
      (next ? mounted.get(next.id)?.grip : editToggle)?.focus({ preventScroll: true });
      announce(`Widget quitado: ${defOf(record.inst.kind)!.name}`);
    };

    const resizeWidget = (id: string): void => {
      const record = mounted.get(id);
      if (!record) return;
      const def = defOf(record.inst.kind)!;
      record.inst.size = def.sizes.find((size) => size !== record.inst.size) ?? record.inst.size;
      sync();
      void save();
      announce(`${def.name}: tamaño ${record.inst.size === 2 ? 'grande' : 'pequeño'}`);
    };

    const moveTo = (id: string, to: number): boolean => {
      const from = items.findIndex((inst) => inst.id === id);
      if (from < 0 || to < 0 || to >= items.length || from === to) return false;
      const [moved] = items.splice(from, 1);
      items.splice(to, 0, moved);
      list.sync(items);
      void save();
      return true;
    };

    grid.addEventListener('click', (event) => {
      const control = (event.target as Element).closest<HTMLElement>('.wg-ctl');
      const id = control?.closest<HTMLElement>('.wg-tile')?.dataset.id;
      if (!control || !id) return;
      if (control.classList.contains('wg-remove')) removeWidget(id);
      else if (control.classList.contains('wg-resize')) resizeWidget(id);
    });

    grid.addEventListener('keydown', (event) => {
      const grip = (event.target as Element).closest<HTMLElement>('.wg-grip');
      const id = grip?.closest<HTMLElement>('.wg-tile')?.dataset.id;
      if (!grip || !id) return;
      const index = items.findIndex((inst) => inst.id === id);
      const target = event.key === 'ArrowLeft' || event.key === 'ArrowUp' ? index - 1
        : event.key === 'ArrowRight' || event.key === 'ArrowDown' ? index + 1
        : event.key === 'Home' ? 0 : event.key === 'End' ? items.length - 1 : -1;
      if (target < 0) return;
      event.preventDefault();
      if (moveTo(id, target)) {
        const record = mounted.get(id);
        record?.grip.focus({ preventScroll: true });
        record?.tile.scrollIntoView({ block: 'nearest' });
        announce(`${defOf(record!.inst.kind)!.name}: posición ${target + 1} de ${items.length}`);
      }
    });

    // ------------------------------------------------------------ edit mode
    const setEditing = (on: boolean): void => {
      if (editing === on) return;
      editing = on;
      if (!on) endDrag();
      grid.dataset.editing = String(on);
      wrap.dataset.editing = String(on);
      for (const record of mounted.values()) {
        record.edit.inert = !on;
        record.content.inert = on;
      }
      editToggle.setAttribute('aria-pressed', String(on));
      editToggle.setAttribute('aria-label', on ? 'Terminar edición' : 'Editar widgets');
      morphText(editLabel, on ? 'Listo' : 'Editar');
      editToggle.disabled = items.length === 0 && !on;
      announce(on ? 'Modo edición: mueve, cambia el tamaño o quita cada widget.' : 'Edición terminada.');
    };
    editToggle.addEventListener('click', () => setEditing(!editing));

    // ------------------------------------------------------------ add picker
    function openPicker(): void {
      sheet.open('Añadir widget', (close) => {
        const pick = h('div', 'wg-picker scroll');
        for (const def of CATALOG) {
          const count = items.filter((inst) => inst.kind === def.kind).length;
          const button = h('button', 'wg-pick', { type: 'button' });
          button.innerHTML = `<span class="wg-pick-icon">${ctx.icon(def.icon)}</span>
            <span class="wg-pick-text"><span class="wg-pick-name"></span><span class="wg-pick-desc wi-muted"></span></span>
            ${count > 0 ? `<span class="wi-chip wg-pick-count wi-num" title="Ya añadidos">×${count}</span>` : ''}`;
          button.querySelector('.wg-pick-name')!.textContent = def.name;
          button.querySelector('.wg-pick-desc')!.textContent = def.desc;
          button.addEventListener('click', () => { close(); addWidget(def.kind); });
          pick.append(button);
        }
        return pick;
      });
      sheetBody.querySelectorAll<HTMLElement>('.wg-pick').forEach((button, index) => {
        void animateIn(button, { y: 8, scale: .96 }, { delay: 40 + Math.min(index, 10) * 24 });
      });
    }
    addButton.addEventListener('click', openPicker);

    // ------------------------------------------------------------ drag to reorder (pointer events + FLIP)
    const frame = (): void => {
      const d = drag;
      if (!d?.active) return;
      const bounds = scroller.getBoundingClientRect();
      const edge = 26;
      if (d.py < bounds.top + edge) scroller.scrollBy({ top: -Math.ceil((bounds.top + edge - d.py) / 3), behavior: 'instant' });
      else if (d.py > bounds.bottom - edge) scroller.scrollBy({ top: Math.ceil((d.py - (bounds.bottom - edge)) / 3), behavior: 'instant' });

      const rect = d.tile.getBoundingClientRect();
      d.card.style.transform = `translate(${d.px - d.gx - rect.left}px, ${d.py - d.gy - rect.top}px) scale(1.04)`;

      // Hit-test against LAYOUT boxes (offset*): stable while siblings glide.
      const origin = grid.getBoundingClientRect();
      const x = d.px - origin.left;
      const y = d.py - origin.top;
      const inside = (tile: HTMLElement): boolean => x >= tile.offsetLeft && x < tile.offsetLeft + tile.offsetWidth && y >= tile.offsetTop && y < tile.offsetTop + tile.offsetHeight;
      if (inside(d.tile)) {
        d.blocked = null;
      } else {
        for (const child of grid.children) {
          if (!(child instanceof HTMLElement) || child === d.tile || child.dataset.exiting || !inside(child)) continue;
          const id = child.dataset.id!;
          // After a swap the pointer still rests on the tile we just passed: wait until it settles in the new slot.
          if (id !== d.blocked && moveTo(d.id, items.findIndex((inst) => inst.id === id))) d.blocked = id;
          break;
        }
      }
      d.raf = requestAnimationFrame(frame);
    };

    const beginDrag = (d: Drag): void => {
      d.active = true;
      grid.setPointerCapture(d.pointerId);
      d.card.classList.add('is-dragging');
      d.tile.style.zIndex = '6';
      grid.dataset.dragging = 'true';
      scroller.style.scrollBehavior = 'auto';
      d.raf = requestAnimationFrame(frame);
    };

    function endDrag(): void {
      const d = drag;
      if (!d) return;
      drag = null;
      cancelAnimationFrame(d.raf);
      if (!d.active) return;
      if (grid.hasPointerCapture(d.pointerId)) grid.releasePointerCapture(d.pointerId);
      const from = d.card.style.transform;
      d.card.classList.remove('is-dragging');
      d.card.style.transform = '';
      const time = ms(duration.base);
      if (time > 0 && from) {
        d.card.animate([{ transform: from }, { transform: 'none' }], { duration: time, easing: ease.out })
          .finished.then(() => { d.tile.style.zIndex = ''; }, () => { d.tile.style.zIndex = ''; });
      } else {
        d.tile.style.zIndex = '';
      }
      delete grid.dataset.dragging;
      scroller.style.scrollBehavior = '';
      const index = items.findIndex((inst) => inst.id === d.id);
      const record = mounted.get(d.id);
      if (record) announce(`${defOf(record.inst.kind)!.name}: posición ${index + 1} de ${items.length}`);
    }

    grid.addEventListener('pointerdown', (event) => {
      if (!editing || event.button !== 0 || drag) return;
      const target = event.target as Element;
      const tile = target.closest<HTMLElement>('.wg-tile');
      if (!tile || tile.dataset.exiting || !tile.dataset.id) return;
      const control = target.closest('button');
      if (control && !control.classList.contains('wg-grip')) return;
      const rect = tile.getBoundingClientRect();
      drag = {
        id: tile.dataset.id, tile, card: tile.querySelector<HTMLElement>('.wg-card')!, pointerId: event.pointerId,
        sx: event.clientX, sy: event.clientY, px: event.clientX, py: event.clientY,
        gx: event.clientX - rect.left, gy: event.clientY - rect.top, active: false, blocked: null, raf: 0,
      };
    });
    grid.addEventListener('pointermove', (event) => {
      const d = drag;
      if (!d || event.pointerId !== d.pointerId) return;
      d.px = event.clientX;
      d.py = event.clientY;
      if (!d.active && Math.hypot(d.px - d.sx, d.py - d.sy) > 5) beginDrag(d);
    });
    for (const type of ['pointerup', 'pointercancel', 'lostpointercapture'] as const) {
      grid.addEventListener(type, (event) => { if (drag && event.pointerId === drag.pointerId) endDrag(); });
    }

    // ------------------------------------------------------------ keyboard
    wrap.addEventListener('keydown', (event) => {
      if (event.key !== 'Escape' || event.defaultPrevented) return;
      if (sheetOpen) sheet.close();
      else if (editing) setEditing(false);
      else return;
      event.preventDefault();
      event.stopPropagation();
    });

    // ------------------------------------------------------------ first paint: staggered entrance
    sync();
    [...grid.children].forEach((child, index) => {
      if (!(child instanceof HTMLElement)) return;
      for (const animation of child.getAnimations()) animation.effect?.updateTiming({ delay: Math.min(index, 8) * 45 });
    });

    return {
      onShow() {
        visible = true;
        for (const record of mounted.values()) record.rt.show?.();
        stats.setVisible(true);
        ticker.start();
      },
      onHide() {
        visible = false;
        ticker.stop();
        endDrag();
        for (const record of mounted.values()) record.rt.hide?.();
        stats.setVisible(false);
        sheet.close();
        if (saveTimer) flush();
      },
      dispose() {
        visible = false;
        ticker.stop();
        endDrag();
        stats.setVisible(false);
        for (const record of mounted.values()) record.rt.dispose?.();
        mounted.clear();
        if (saveTimer) flush();
      },
    };
  },

  settings(root, ctx): void {
    loadPrefs(ctx);
    const row = <V extends Prefs[keyof Prefs]>(label: string, hint: string, options: ReadonlyArray<readonly [V, string]>, read: () => V, write: (value: V) => void): HTMLElement => {
      const element = h('div', 'appearance-row');
      element.append(h('label', '', {}, label));
      const group = h('div', 'wi-segmented', { role: 'group', 'aria-label': label, title: hint });
      const buttons = options.map(([value, text]) => {
        const button = h('button', '', { type: 'button' }, text);
        button.addEventListener('click', () => { write(value); paint(); });
        group.append(button);
        return [value, button] as const;
      });
      const paint = (): void => { for (const [value, button] of buttons) button.setAttribute('aria-pressed', String(read() === value)); };
      paint();
      element.append(group);
      return element;
    };
    root.append(
      row('Formato de hora', 'Auto sigue el formato general de Ajustes', [['auto', 'Auto'], ['12', '12 h'], ['24', '24 h']] as const, () => prefs.hour, (hour) => setPrefs(ctx, { hour })),
      row('Primer día de la semana', 'Calendario y progreso semanal', [[1, 'Lunes'], [6, 'Sábado'], [0, 'Domingo']] as const, () => prefs.weekStart, (weekStart) => setPrefs(ctx, { weekStart })),
    );
  },
};

export default widgets;
