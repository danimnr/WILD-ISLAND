// Estantería: suelta archivos sobre la isla, quedan guardados como referencias y se pueden
// volver a arrastrar a cualquier aplicación. Lógica nativa en src-tauri/src/shelf.rs.
//
// El estado vive a nivel de módulo (start() lo arranca) para que soltar funcione aunque la pestaña
// aún no se haya abierto; mount() solo pinta ese estado.
import { animateIn, animateOut, duration, keyedList, morphText, swapContent } from '../motion';
import type { TabContext, TabHandle, TabModule } from './types';
import './shelf.css';

type Item = {
  id: string; path: string; name: string; kind: string;
  size: number; mtime: number; missing: boolean; copied: boolean;
};
type DragPayload = { phase: 'enter' | 'leave' | 'drop'; count: number; names: string[] };
type Added = { added: number; duplicates: number; failed: number; limited: number; error: string | null };
type DragResult = { effect: 'none' | 'copy' | 'move' | 'link'; removed: string[] };
type Settings = { copy_to_shelf: boolean; remove_on_drag_out: boolean };

const TAB_ID = 'shelf';
const DRAG_THRESHOLD = 6;
const LEAVE_GRACE_MS = 350;
const DONE_GRACE_MS = 800;
const SAFETY_MS = 30_000;

const icons = {
  tab: '<path d="M3 17h18M5 17v3M19 17v3"/><rect x="5" y="4" width="4" height="13" rx="1"/><path d="M5 8h4M12 5l4-1 3 12-4 1z"/>',
  file: '<path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5"/>',
  document: '<path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5M9 13h6M9 17h6"/>',
  folder: '<path d="M3 7a2 2 0 0 1 2-2h4l2 2.5h8a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>',
  image: '<rect x="3.5" y="4.5" width="17" height="15" rx="2.5"/><circle cx="9" cy="10" r="1.6"/><path d="m4 17 5-4.5 3.5 3 3-2.5L20 17"/>',
  video: '<rect x="3" y="5.5" width="18" height="13" rx="3"/><path d="m10 9.5 5 2.5-5 2.5z"/>',
  audio: '<path d="M9 18V6l10-2v12"/><circle cx="6.5" cy="18" r="2.5"/><circle cx="16.5" cy="16" r="2.5"/>',
  archive: '<rect x="4" y="3.5" width="16" height="17" rx="2.5"/><path d="M12 3.5v4M12 10v2M12 14v2"/>',
  code: '<path d="m8.5 8-4 4 4 4M15.5 8l4 4-4 4"/>',
  app: '<rect x="3.5" y="4.5" width="17" height="15" rx="2.5"/><path d="M3.5 9h17"/>',
  open: '<path d="M7 17 17 7M8 7h9v9"/>',
  reveal: '<path d="M3 7a2 2 0 0 1 2-2h4l2 2.5h8a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/><path d="M12 11v5M9.8 13.8 12 16l2.2-2.2"/>',
  copy: '<rect x="8.5" y="8.5" width="11" height="11" rx="2"/><path d="M15.5 8.5V6.5a2 2 0 0 0-2-2h-7a2 2 0 0 0-2 2v7a2 2 0 0 0 2 2h2"/>',
  close: '<path d="M7 7l10 10M17 7 7 17"/>',
  check: '<path d="m6 12.5 4 4 8-9"/>',
  trash: '<path d="M5 7h14M10 7V5h4v2M7 7l1 12h8l1-12"/>',
} as const;
type KindIcon = 'file' | 'document' | 'folder' | 'image' | 'video' | 'audio' | 'archive' | 'code' | 'app';

// ---------------------------------------------------------------- estado compartido

const state = {
  items: [] as Item[],
  loaded: false,
  error: '',
  selected: new Set<string>(),
  anchor: null as string | null,
  active: null as string | null,
  fresh: new Set<string>(),
  drag: { active: false, adding: false, done: false, count: 0, names: [] as string[] },
  dragOut: false,
};
let ctx: TabContext | null = null;
let view: View | null = null;
let dragTimer = 0;
let safetyTimer = 0;

interface View {
  render(): void;
  renderDrop(): void;
  renderSelection(): void;
  markDragging(ids: string[], on: boolean): void;
  toast(text: string): void;
  focusTile(id: string): void;
}

const plural = (n: number, one: string, many: string): string => `${n} ${n === 1 ? one : many}`;

function fail(error: unknown): void {
  const message = typeof error === 'string' ? error : error instanceof Error ? error.message : String(error);
  ctx?.showError(message);
}

function boot(context: TabContext): void {
  if (ctx) return;
  ctx = context;
  if (!context.native) {
    state.error = 'La estantería solo está disponible dentro de la aplicación de Windows.';
    state.loaded = true;
    return;
  }
  void context.listen<Item[]>('shelf-items', setItems).catch(fail);
  void context.listen<DragPayload>('shelf-drag', onDrag).catch(fail);
  void context.listen<Added>('shelf-added', onAdded).catch(fail);
  void refresh();
}

function refresh(): Promise<void> {
  if (!ctx?.native) return Promise.resolve();
  return ctx.invoke<Item[]>('shelf_list').then(setItems).catch((error) => {
    state.error = typeof error === 'string' ? error : 'No se pudo leer la estantería.';
    state.loaded = true;
    view?.render();
    fail(error);
  });
}

function setItems(items: Item[]): void {
  const known = new Set(state.items.map((item) => item.id));
  if (state.loaded) for (const item of items) if (!known.has(item.id)) state.fresh.add(item.id);
  state.items = items;
  state.loaded = true;
  state.error = '';
  const ids = new Set(items.map((item) => item.id));
  for (const id of [...state.selected]) if (!ids.has(id)) state.selected.delete(id);
  if (state.anchor && !ids.has(state.anchor)) state.anchor = null;
  if (!state.active || !ids.has(state.active)) state.active = items[0]?.id ?? null;
  ctx?.setBadge(TAB_ID, items.length ? String(items.length) : null);
  view?.render();
}

// ---------------------------------------------------------------- soltar (arrastre del SO hacia la isla)

function endDrag(): void {
  window.clearTimeout(dragTimer);
  window.clearTimeout(safetyTimer);
  state.drag.active = false;
  state.drag.adding = false;
  state.drag.done = false;
  ctx?.holdOpen('shelf-drag', false);
  view?.renderDrop();
}

function onDrag(payload: DragPayload): void {
  if (!ctx) return;
  window.clearTimeout(dragTimer);
  if (payload.phase === 'leave') {
    dragTimer = window.setTimeout(endDrag, LEAVE_GRACE_MS);
    return;
  }
  window.clearTimeout(safetyTimer);
  safetyTimer = window.setTimeout(endDrag, SAFETY_MS);
  const drop = payload.phase === 'drop';
  state.drag = {
    active: true,
    adding: drop,
    done: false,
    count: payload.count || state.drag.count,
    names: drop ? state.drag.names : payload.names,
  };
  // El shell no recibe eventos de puntero durante un arrastre del SO: abrir y mantener abierta.
  ctx.expand(TAB_ID);
  ctx.holdOpen('shelf-drag', true);
  view?.renderDrop();
}

function onAdded(result: Added): void {
  if (!ctx) return;
  state.drag.adding = false;
  state.drag.done = result.added > 0;
  const parts: string[] = [];
  if (result.added > 0) parts.push(plural(result.added, 'elemento añadido', 'elementos añadidos'));
  if (result.duplicates > 0) {
    parts.push(result.added > 0
      ? `${result.duplicates} ya ${result.duplicates === 1 ? 'estaba' : 'estaban'}`
      : result.duplicates === 1 ? 'Ya estaba en la estantería' : `Ya estaban en la estantería (${result.duplicates})`);
  }
  if (parts.length) view?.toast(parts.join(' · '));
  if (result.error) ctx.showError(result.error);
  window.clearTimeout(dragTimer);
  view?.renderDrop();
  dragTimer = window.setTimeout(endDrag, DONE_GRACE_MS);
}

// ---------------------------------------------------------------- arrastrar fuera

async function dragOut(ids: string[]): Promise<void> {
  if (!ctx || state.dragOut || ids.length === 0) return;
  state.dragOut = true;
  ctx.holdOpen('shelf-out', true);
  view?.markDragging(ids, true);
  try {
    const result = await ctx.invoke<DragResult>('shelf_drag_out', { ids });
    const text = { copy: 'Copiado fuera', move: 'Movido fuera', link: 'Acceso directo creado', none: '' }[result.effect];
    if (text) view?.toast(result.removed.length ? `${text} · quitado de la estantería` : text);
  } catch (error) {
    fail(error);
  } finally {
    state.dragOut = false;
    ctx.holdOpen('shelf-out', false);
    view?.markDragging(ids, false);
  }
}

// ---------------------------------------------------------------- utilidades

const sizeFormat = new Intl.NumberFormat('es-ES', { maximumFractionDigits: 1 });
function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  const units = ['KB', 'MB', 'GB', 'TB'];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) { value /= 1024; unit++; }
  return `${sizeFormat.format(value)} ${units[unit]}`;
}

function metaOf(item: Item): string {
  if (item.missing) return 'No encontrado';
  return item.kind === 'folder' ? 'Carpeta' : formatSize(item.size);
}

async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    const area = document.createElement('textarea');
    area.value = text;
    area.setAttribute('readonly', '');
    area.style.cssText = 'position:fixed;opacity:0;pointer-events:none';
    document.body.append(area);
    area.select();
    const ok = document.execCommand('copy');
    area.remove();
    return ok;
  }
}

function show(element: HTMLElement, on: boolean): void {
  if (on) {
    if (element.hidden || element.dataset.exiting) {
      element.hidden = false;
      void animateIn(element, { scale: .9, y: 0 }, { duration: duration.fast });
    }
  } else if (!element.hidden && !element.dataset.exiting) {
    void animateOut(element, { scale: .9, y: 0 }, { duration: duration.fast }).then((done) => { if (done) element.hidden = true; });
  }
}

// ---------------------------------------------------------------- vista

function mountView(root: HTMLElement, context: TabContext): { view: View; dispose: () => void } {
  const icon = (name: keyof typeof icons, extra = ''): string => context.icon(icons[name], extra);
  root.classList.add('sh-root');
  root.innerHTML = `
    <header class="sh-head">
      <h3 class="wi-title">Estantería</h3>
      <span class="wi-chip sh-count" aria-live="polite">0</span>
      <span class="sh-spacer"></span>
      <button type="button" class="sh-btn sh-selectall" hidden>Seleccionar todo</button>
      <button type="button" class="wi-icon-btn sh-removesel" aria-label="Quitar los seleccionados de la estantería" title="Quitar seleccionados" hidden>${icon('trash')}</button>
      <button type="button" class="sh-btn sh-clear" hidden>Vaciar</button>
    </header>
    <div class="sh-stage">
      <div class="sh-body"></div>
      <div class="sh-drop" hidden aria-hidden="true">
        <div class="sh-drop-inner">
          <span class="sh-drop-icon">${icon('tab')}<span class="sh-spin"></span></span>
          <strong class="sh-drop-title">Suelta aquí</strong>
          <span class="sh-drop-count wi-muted"></span>
          <div class="sh-drop-names"></div>
        </div>
      </div>
      <div class="sh-toast" role="status" aria-live="polite"></div>
    </div>`;

  const q = <T extends HTMLElement>(selector: string): T => root.querySelector<T>(selector)!;
  const count = q('.sh-count');
  const selectAll = q<HTMLButtonElement>('.sh-selectall');
  const removeSel = q<HTMLButtonElement>('.sh-removesel');
  const clearButton = q<HTMLButtonElement>('.sh-clear');
  const body = q('.sh-body');
  const drop = q('.sh-drop');
  const dropIcon = q('.sh-drop-icon');
  const dropTitle = q('.sh-drop-title');
  const dropCount = q('.sh-drop-count');
  const dropNames = q('.sh-drop-names');
  const toastHost = q('.sh-toast');

  // --- lista
  const grid = document.createElement('div');
  grid.className = 'sh-grid';
  grid.setAttribute('role', 'listbox');
  grid.setAttribute('aria-multiselectable', 'true');
  grid.setAttribute('aria-label', 'Archivos en la estantería');

  const empty = document.createElement('div');
  empty.className = 'wi-empty sh-empty';

  const thumbs = { queue: [] as HTMLElement[], inflight: 0 };
  const pumpThumbs = (): void => {
    while (thumbs.inflight < 3 && thumbs.queue.length) {
      const tile = thumbs.queue.shift()!;
      const id = tile.dataset.id!;
      const key = tile.dataset.thumbWant!;
      if (!tile.isConnected || tile.dataset.thumbHave === key) continue;
      thumbs.inflight++;
      context.invoke<string | null>('shelf_thumbnail', { id }).then((url) => {
        if (!url || tile.dataset.thumbWant !== key) return;
        const image = tile.querySelector<HTMLImageElement>('.sh-thumb img')!;
        image.onload = () => { tile.dataset.thumbHave = key; tile.classList.add('has-img'); };
        image.src = url;
      }).catch(() => undefined).finally(() => { thumbs.inflight--; pumpThumbs(); });
    }
  };
  const wantThumb = (tile: HTMLElement): void => {
    if (tile.dataset.visible !== '1' || tile.classList.contains('missing')) return;
    if (tile.dataset.thumbHave === tile.dataset.thumbWant || thumbs.queue.includes(tile)) return;
    thumbs.queue.push(tile);
    pumpThumbs();
  };
  const observer = new IntersectionObserver((entries) => {
    for (const entry of entries) {
      const tile = entry.target as HTMLElement;
      tile.dataset.visible = entry.isIntersecting ? '1' : '0';
      if (entry.isIntersecting) wantThumb(tile);
    }
  }, { root: body, rootMargin: '48px' });

  const list = keyedList<Item>(grid, {
    mode: 'grid',
    key: (item) => item.id,
    create(item) {
      const tile = document.createElement('div');
      tile.className = 'sh-tile';
      tile.setAttribute('role', 'option');
      tile.dataset.id = item.id;
      tile.tabIndex = -1;
      tile.innerHTML = `
        <span class="sh-check" aria-hidden="true">${icon('check')}</span>
        <button type="button" class="wi-icon-btn sh-x" data-act="remove" tabindex="-1" aria-label="Quitar de la estantería" title="Quitar de la estantería">${icon('close')}</button>
        <span class="sh-thumb" aria-hidden="true"><span class="sh-glyph"></span><img alt="" draggable="false" /></span>
        <span class="sh-name wi-ellipsis"></span>
        <span class="sh-meta wi-ellipsis"></span>
        <span class="sh-actions">
          <button type="button" class="wi-icon-btn" data-act="open" tabindex="-1" aria-label="Abrir" title="Abrir">${icon('open')}</button>
          <button type="button" class="wi-icon-btn" data-act="reveal" tabindex="-1" aria-label="Mostrar en carpeta" title="Mostrar en carpeta">${icon('reveal')}</button>
          <button type="button" class="wi-icon-btn" data-act="copy" tabindex="-1" aria-label="Copiar ruta" title="Copiar ruta">${icon('copy')}</button>
        </span>`;
      if (state.fresh.delete(item.id)) {
        tile.classList.add('fresh');
        tile.addEventListener('animationend', () => tile.classList.remove('fresh'), { once: true });
      }
      observer.observe(tile);
      return tile;
    },
    update(tile, item) {
      const glyph = (item.kind in icons ? item.kind : 'file') as KindIcon;
      if (tile.dataset.kind !== glyph) {
        tile.dataset.kind = glyph;
        tile.querySelector('.sh-glyph')!.innerHTML = context.icon(icons[glyph]);
      }
      tile.classList.toggle('missing', item.missing);
      tile.querySelector<HTMLElement>('[data-act="open"]')!.toggleAttribute('disabled', item.missing);
      tile.querySelector<HTMLElement>('.sh-name')!.textContent = item.name;
      const meta = tile.querySelector<HTMLElement>('.sh-meta')!;
      if (meta.textContent !== metaOf(item)) morphText(meta, metaOf(item));
      tile.title = item.missing ? `${item.path}\nNo se encuentra en su ubicación original` : item.path;
      tile.setAttribute('aria-label', `${item.name}, ${item.kind === 'folder' ? 'carpeta' : formatSize(item.size)}${item.missing ? ', no encontrado' : ''}`);
      tile.dataset.thumbWant = `${item.id}:${item.mtime}:${item.size}`;
      if (tile.dataset.thumbHave && tile.dataset.thumbHave !== tile.dataset.thumbWant) {
        tile.classList.remove('has-img');
        delete tile.dataset.thumbHave;
      }
      wantThumb(tile);
    },
  });

  const tiles = (): HTMLElement[] => [...grid.children].filter((el): el is HTMLElement => el instanceof HTMLElement && !el.dataset.exiting);
  const itemById = (id: string): Item | undefined => state.items.find((item) => item.id === id);
  const tileOf = (target: EventTarget | null): HTMLElement | null =>
    target instanceof Element ? target.closest<HTMLElement>('.sh-tile') : null;

  // --- encabezado / selección
  let confirmTimer = 0;
  const resetConfirm = (): void => {
    window.clearTimeout(confirmTimer);
    if (clearButton.dataset.confirm) {
      delete clearButton.dataset.confirm;
      clearButton.classList.remove('danger-on');
      morphText(clearButton, 'Vaciar');
    }
  };

  const renderSelection = (): void => {
    const total = state.items.length;
    const selected = state.selected.size;
    for (const tile of tiles()) {
      const on = state.selected.has(tile.dataset.id!);
      if (tile.getAttribute('aria-selected') !== String(on)) tile.setAttribute('aria-selected', String(on));
    }
    morphText(count, selected ? `${selected} de ${total}` : String(total));
    count.setAttribute('aria-label', selected ? `${selected} de ${total} seleccionados` : plural(total, 'elemento', 'elementos'));
    show(removeSel, selected > 0);
    morphText(selectAll, selected > 0 && selected === total ? 'Ninguno' : 'Seleccionar todo');
  };

  const render = (): void => {
    const total = state.items.length;
    list.sync(state.items);
    for (const tile of tiles()) tile.tabIndex = tile.dataset.id === state.active ? 0 : -1;
    show(selectAll, total > 0);
    show(clearButton, total > 0);
    if (!total) resetConfirm();
    if (total > 0) {
      swapContent(body, grid);
    } else {
      const failed = Boolean(state.error);
      const message = failed ? state.error
        : !state.loaded ? 'Cargando…' : 'Arrastra archivos o carpetas hasta la isla y suéltalos. Después arrástralos a donde quieras.';
      empty.innerHTML = `${icon(failed ? 'close' : 'tab')}<strong class="wi-text">${failed ? 'Estantería no disponible' : 'La estantería está vacía'}</strong><span class="sh-empty-text">${message}</span>`;
      empty.classList.toggle('error', failed);
      swapContent(body, empty);
    }
    renderSelection();
  };

  let toastTimer = 0;
  const toast = (text: string): void => {
    const node = document.createElement('div');
    node.className = 'sh-toast-item';
    node.textContent = text;
    swapContent(toastHost, node);
    window.clearTimeout(toastTimer);
    toastTimer = window.setTimeout(() => swapContent(toastHost, null), 2400);
  };

  // --- zona de soltar
  const names = keyedList<{ key: string; label: string }>(dropNames, {
    mode: 'grid',
    key: (entry) => entry.key,
    create(entry) {
      const chip = document.createElement('span');
      chip.className = 'wi-chip sh-drop-chip wi-ellipsis';
      chip.textContent = entry.label;
      return chip;
    },
  });
  const renderDrop = (): void => {
    const { active, adding, done, count: n, names: preview } = state.drag;
    root.classList.toggle('is-dropping', active);
    root.classList.toggle('is-adding', active && adding);
    show(drop, active);
    if (!active) { names.sync([]); return; }
    morphText(dropTitle, adding ? 'Añadiendo…' : done ? '¡Listo!' : 'Suelta aquí');
    morphText(dropCount, n ? plural(n, 'elemento', 'elementos') : '');
    const entries = adding || done ? [] : preview.map((label, index) => ({ key: `${index}:${label}`, label }));
    if (!adding && !done && n > preview.length && preview.length) entries.push({ key: 'more', label: `+${n - preview.length} más` });
    names.sync(entries);
    dropIcon.classList.toggle('done', done);
  };
  // La zona de soltar es un overlay: no debe interceptar el puntero (el SO gestiona el arrastre).
  drop.style.pointerEvents = 'none';

  // --- acciones
  const removeIds = (ids: string[]): void => {
    if (!ids.length) return;
    context.invoke('shelf_remove', { ids }).catch(fail);
  };
  const pathsOf = (ids: string[]): string => ids.map((id) => itemById(id)?.path).filter(Boolean).join('\n');
  const runAction = (act: string, id: string): void => {
    const item = itemById(id);
    if (!item) return;
    if (act === 'remove') removeIds([id]);
    else if (act === 'open') context.invoke('shelf_open', { id }).catch(fail);
    else if (act === 'reveal') context.invoke('shelf_reveal', { id }).catch(fail);
    else if (act === 'copy') {
      void copyText(item.path).then((ok) => ok ? toast('Ruta copiada') : fail('No se pudo copiar la ruta al portapapeles.'));
    }
  };
  const setSelected = (id: string, on: boolean): void => {
    if (on) state.selected.add(id); else state.selected.delete(id);
  };
  const toggleSelect = (id: string, shift: boolean): void => {
    const ids = state.items.map((item) => item.id);
    if (shift && state.anchor && ids.includes(state.anchor)) {
      const [from, to] = [ids.indexOf(state.anchor), ids.indexOf(id)].sort((a, b) => a - b);
      for (const other of ids.slice(from, to + 1)) state.selected.add(other);
    } else {
      setSelected(id, !state.selected.has(id));
      state.anchor = id;
    }
    state.active = id;
    for (const tile of tiles()) tile.tabIndex = tile.dataset.id === id ? 0 : -1;
    renderSelection();
  };

  // --- puntero: clic = seleccionar, arrastrar con umbral = sacar los archivos
  let press: { id: string; x: number; y: number; pointerId: number } | null = null;
  const endPress = (): void => {
    press = null;
    window.removeEventListener('pointermove', onMove, true);
    window.removeEventListener('pointerup', onUp, true);
    window.removeEventListener('pointercancel', endPress, true);
  };
  function onMove(event: PointerEvent): void {
    if (!press || event.pointerId !== press.pointerId) return;
    if (Math.hypot(event.clientX - press.x, event.clientY - press.y) < DRAG_THRESHOLD) return;
    const id = press.id;
    endPress();
    const item = itemById(id);
    if (!item) return;
    const ids = state.selected.has(id)
      ? state.items.filter((entry) => state.selected.has(entry.id)).map((entry) => entry.id)
      : [id];
    if (!ids.some((candidate) => !itemById(candidate)?.missing)) {
      fail(ids.length === 1 ? `«${item.name}» ya no existe en su ubicación.` : 'Los archivos seleccionados ya no existen en su ubicación.');
      return;
    }
    void dragOut(ids);
  }
  function onUp(event: PointerEvent): void {
    if (!press || event.pointerId !== press.pointerId) return;
    const id = press.id;
    const tile = tileOf(document.elementFromPoint(event.clientX, event.clientY));
    endPress();
    if (tile?.dataset.id === id) toggleSelect(id, event.shiftKey);
  }
  grid.addEventListener('pointerdown', (event) => {
    if (event.button !== 0 || state.dragOut) return;
    const tile = tileOf(event.target);
    if (!tile || (event.target as Element).closest('button')) return;
    press = { id: tile.dataset.id!, x: event.clientX, y: event.clientY, pointerId: event.pointerId };
    window.addEventListener('pointermove', onMove, true);
    window.addEventListener('pointerup', onUp, true);
    window.addEventListener('pointercancel', endPress, true);
  });
  grid.addEventListener('dragstart', (event) => event.preventDefault());
  grid.addEventListener('click', (event) => {
    const button = (event.target as Element).closest<HTMLElement>('[data-act]');
    const tile = tileOf(event.target);
    if (button && tile) {
      event.stopPropagation();
      runAction(button.dataset.act!, tile.dataset.id!);
    }
  });
  grid.addEventListener('dblclick', (event) => {
    const tile = tileOf(event.target);
    if (tile && !(event.target as Element).closest('button')) runAction('open', tile.dataset.id!);
  });
  grid.addEventListener('focusin', (event) => {
    const tile = tileOf(event.target);
    if (!tile || (event.target as Element).closest('button')) return;
    state.active = tile.dataset.id!;
    for (const other of tiles()) other.tabIndex = other === tile ? 0 : -1;
  });

  // --- teclado
  const columns = (): number => {
    const all = tiles();
    if (!all.length) return 1;
    const top = all[0].offsetTop;
    return Math.max(1, all.filter((tile) => tile.offsetTop === top).length);
  };
  const focusTile = (id: string): void => {
    const tile = tiles().find((candidate) => candidate.dataset.id === id);
    if (!tile) return;
    state.active = id;
    for (const other of tiles()) other.tabIndex = other === tile ? 0 : -1;
    tile.focus({ preventScroll: false });
    tile.scrollIntoView({ block: 'nearest' });
  };
  grid.addEventListener('keydown', (event) => {
    const tile = tileOf(event.target);
    if (!tile || event.target !== tile) return;
    const all = tiles();
    const index = all.indexOf(tile);
    const id = tile.dataset.id!;
    const go = (to: number): void => {
      event.preventDefault();
      const target = all[Math.max(0, Math.min(all.length - 1, to))];
      if (target) focusTile(target.dataset.id!);
    };
    switch (event.key) {
      case 'ArrowRight': go(index + 1); break;
      case 'ArrowLeft': go(index - 1); break;
      case 'ArrowDown': go(index + columns()); break;
      case 'ArrowUp': go(index - columns()); break;
      case 'Home': go(0); break;
      case 'End': go(all.length - 1); break;
      case ' ': event.preventDefault(); toggleSelect(id, event.shiftKey); break;
      case 'Enter': event.preventDefault(); runAction('open', id); break;
      case 'Delete': case 'Backspace': {
        event.preventDefault();
        const ids = state.selected.has(id) ? [...state.selected] : [id];
        const next = all.find((candidate, i) => i > index && !ids.includes(candidate.dataset.id!)) ?? all.slice(0, index).reverse().find((candidate) => !ids.includes(candidate.dataset.id!));
        removeIds(ids);
        if (next) focusTile(next.dataset.id!);
        break;
      }
      case 'a': case 'A':
        if (event.ctrlKey || event.metaKey) { event.preventDefault(); for (const item of state.items) state.selected.add(item.id); renderSelection(); }
        break;
      case 'c': case 'C':
        if (event.ctrlKey || event.metaKey) {
          event.preventDefault();
          const ids = state.selected.size ? state.items.filter((item) => state.selected.has(item.id)).map((item) => item.id) : [id];
          void copyText(pathsOf(ids)).then((ok) => ok ? toast(ids.length === 1 ? 'Ruta copiada' : 'Rutas copiadas') : fail('No se pudo copiar al portapapeles.'));
        }
        break;
      case 'Escape':
        // Solo consume Escape si hay selección; si no, la isla se pliega como siempre.
        if (state.selected.size) { event.preventDefault(); event.stopPropagation(); state.selected.clear(); renderSelection(); }
        break;
      default:
    }
  });

  selectAll.addEventListener('click', () => {
    if (state.selected.size === state.items.length) state.selected.clear();
    else for (const item of state.items) state.selected.add(item.id);
    renderSelection();
  });
  removeSel.addEventListener('click', () => removeIds([...state.selected]));
  clearButton.addEventListener('click', () => {
    if (!clearButton.dataset.confirm) {
      clearButton.dataset.confirm = '1';
      clearButton.classList.add('danger-on');
      morphText(clearButton, '¿Vaciar todo?');
      confirmTimer = window.setTimeout(resetConfirm, 2600);
      return;
    }
    resetConfirm();
    context.invoke('shelf_clear').catch(fail);
  });

  const dispose = (): void => {
    endPress();
    observer.disconnect();
    window.clearTimeout(toastTimer);
    window.clearTimeout(confirmTimer);
  };

  const instance: View = {
    render,
    renderDrop,
    renderSelection,
    markDragging(ids, on) {
      for (const id of ids) list.element(id)?.classList.toggle('is-dragging', on);
    },
    toast,
    focusTile,
  };
  return { view: instance, dispose };
}

// ---------------------------------------------------------------- ajustes

function settingRow(label: string, hint: string, id: string, on: boolean, onChange: (value: boolean) => void): HTMLElement {
  const row = document.createElement('div');
  row.className = 'appearance-row sh-setting';
  const text = document.createElement('label');
  text.id = `${id}-label`;
  text.textContent = label;
  text.title = hint;
  const toggle = document.createElement('button');
  toggle.type = 'button';
  toggle.id = id;
  toggle.className = 'wi-switch';
  toggle.setAttribute('role', 'switch');
  toggle.setAttribute('aria-checked', String(on));
  toggle.setAttribute('aria-labelledby', text.id);
  toggle.title = hint;
  text.addEventListener('click', () => toggle.click());
  toggle.addEventListener('click', () => {
    const next = toggle.getAttribute('aria-checked') !== 'true';
    toggle.setAttribute('aria-checked', String(next));
    onChange(next);
  });
  row.append(text, toggle);
  return row;
}

const module_: TabModule = {
  id: TAB_ID,
  label: 'Estantería',
  icon: icons.tab,
  order: 30,
  start(context) {
    boot(context);
  },
  mount(root, context): TabHandle {
    boot(context);
    const mounted = mountView(root, context);
    view = mounted.view;
    view.render();
    view.renderDrop();
    return {
      onShow() { void refresh(); },
      dispose() { mounted.dispose(); view = null; },
    };
  },
  settings(root, context) {
    boot(context);
    root.classList.add('sh-settings');
    if (!context.native) return;
    let current: Settings = { copy_to_shelf: false, remove_on_drag_out: false };
    const save = (change: Partial<Settings>): void => {
      const previous = current;
      current = { ...current, ...change };
      context.invoke('shelf_set_settings', { settings: current }).catch((error) => {
        current = previous;
        fail(error);
      });
    };
    context.invoke<Settings>('shelf_get_settings').then((loaded) => {
      current = loaded;
      root.replaceChildren(
        settingRow('Copiar a la estantería', 'Guarda una copia de cada archivo soltado en lugar de apuntar al original.', 'sh-set-copy', loaded.copy_to_shelf, (value) => save({ copy_to_shelf: value })),
        settingRow('Quitar al arrastrar fuera', 'Al soltar un archivo en otra aplicación deja de estar en la estantería.', 'sh-set-remove', loaded.remove_on_drag_out, (value) => save({ remove_on_drag_out: value })),
      );
    }).catch(fail);
  },
};

export default module_;
