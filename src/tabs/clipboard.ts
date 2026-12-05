import './clipboard.css';
import { animateIn, animateOut, duration, ease, keyedList, ms, morphText, swapContent } from '../motion';
import type { TabContext, TabHandle, TabModule } from './types';

type Kind = 'text' | 'link' | 'image' | 'files';
type Filter = 'all' | 'text' | 'link' | 'image' | 'files';

interface Item {
  id: number;
  kind: Kind;
  pinned: boolean;
  time: number;
  preview: string;
  lines: number;
  truncated: boolean;
  files: Array<{ name: string; dir: string }>;
  file_count: number;
  image: { width: number; height: number } | null;
}

interface Listing { items: Item[]; total: number; pinned: number; limit: number; paused: boolean }
interface Settings { limit: number; paused: boolean; max_text_kb: number }

const ICONS = {
  tab: '<rect x="5" y="4.5" width="14" height="16.5" rx="3"/><path d="M9 4.5V4a1.5 1.5 0 0 1 1.5-1.5h3A1.5 1.5 0 0 1 15 4v.5"/><path d="M9 11h6M9 15h4"/>',
  text: '<path d="M5 7h14M5 12h14M5 17h9"/>',
  link: '<path d="M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1"/><path d="M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1"/>',
  image: '<rect x="3.5" y="4.5" width="17" height="15" rx="3"/><circle cx="9" cy="10" r="1.6"/><path d="m4 17 5-4.5 4 3.5 3-2.5 4 3.5"/>',
  files: '<path d="M13 3H7.5A2.5 2.5 0 0 0 5 5.5v13A2.5 2.5 0 0 0 7.5 21h9a2.5 2.5 0 0 0 2.5-2.5V9z"/><path d="M13 3v6h6"/>',
  pin: '<path d="M12 16.5V22"/><path d="M9 3h6l-1 6 3 3.5v1H7v-1L10 9z"/>',
  trash: '<path d="M4.5 7h15M10 7V4.5h4V7M6.5 7l.8 12.5h9.4L17.5 7M10.5 11v5M13.5 11v5"/>',
  search: '<circle cx="11" cy="11" r="6"/><path d="m20 20-4.2-4.2"/>',
  close: '<path d="m7 7 10 10M17 7 7 17"/>',
  pause: '<path d="M9 5.5v13M15 5.5v13"/>',
  play: '<path d="M8 5.5v13l11-6.5z"/>',
  check: '<path d="m5 12.5 4.5 4.5L19 7.5"/>',
  alert: '<circle cx="12" cy="12" r="9"/><path d="M12 7.5v5.5M12 16.2v.1"/>',
} as const;

const FILTERS: Array<[Filter, string]> = [['all', 'Todo'], ['text', 'Texto'], ['link', 'Enlaces'], ['image', 'Imágenes'], ['files', 'Archivos']];
const KIND_LABEL: Record<Kind, string> = { text: 'Texto', link: 'Enlace', image: 'Imagen', files: 'Archivos' };
const LIMITS = [25, 50, 100];
const SEARCH_DEBOUNCE = 140;
const CLOCK_REFRESH = 30_000;
const CONFIRM_RESET = 2600;
const COPIED_HOLD = 1100;
const THUMB_CACHE = 40;

const KEYS_HINT = 'Flechas para moverte, Intro para copiar, P para fijar o desfijar, Supr para eliminar.';

const message = (error: unknown, native: boolean): string => {
  if (!native) return 'El historial del portapapeles solo funciona en la aplicación de Windows.';
  if (typeof error === 'string' && error) return error;
  if (error instanceof Error && error.message) return error.message;
  return 'Error desconocido del portapapeles.';
};

function relativeTime(time: number, now = Date.now()): string {
  const seconds = Math.max(0, (now - time) / 1000);
  if (seconds < 45) return 'ahora';
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `hace ${minutes} min`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `hace ${hours} h`;
  const days = Math.round(hours / 24);
  if (days < 7) return `hace ${days} ${days === 1 ? 'día' : 'días'}`;
  return new Date(time).toLocaleDateString('es-ES', { day: 'numeric', month: 'short' });
}

function detail(item: Item): string {
  switch (item.kind) {
    case 'text': return `Texto${item.lines > 1 ? ` · ${item.lines} líneas` : ''}${item.truncated ? ' · recortado' : ''}`;
    case 'link': return item.truncated ? 'Enlace · recortado' : 'Enlace';
    case 'image': return item.image ? `Imagen · ${item.image.width}×${item.image.height}` : 'Imagen';
    case 'files': return item.file_count === 1 ? `Archivo · ${item.files[0]?.dir || 'sin carpeta'}` : `${item.file_count}${item.truncated ? '+' : ''} archivos`;
  }
}

function headline(item: Item): string {
  if (item.kind !== 'files') return item.preview;
  if (item.file_count === 1) return item.files[0]?.name ?? '';
  const names = item.files.map((file) => file.name).join(', ');
  return item.file_count > item.files.length ? `${names} y ${item.file_count - item.files.length} más` : names;
}

// Thumbnail data URLs are cached (bounded) so reordering/filtering never re-reads the disk.
const thumbs = new Map<number, string>();
function rememberThumb(id: number, url: string): void {
  thumbs.delete(id);
  thumbs.set(id, url);
  if (thumbs.size > THUMB_CACHE) thumbs.delete(thumbs.keys().next().value as number);
}

function mount(root: HTMLElement, context: TabContext): TabHandle {
  const icon = (name: keyof typeof ICONS, extra = ''): string => context.icon(ICONS[name], extra);

  root.innerHTML = `
    <div class="cb">
      <div class="cb-bar">
        <label class="cb-search">
          ${icon('search')}
          <input class="wi-input cb-input" type="search" placeholder="Buscar en el historial" aria-label="Buscar en el historial del portapapeles" autocomplete="off" spellcheck="false" />
          <button class="wi-icon-btn cb-clear-search" type="button" aria-label="Borrar búsqueda" tabindex="-1">${icon('close')}</button>
        </label>
        <button class="wi-icon-btn cb-pause" type="button" aria-pressed="false" aria-label="Pausar captura" title="Pausar captura">${icon('pause')}</button>
        <button class="wi-btn danger cb-wipe" type="button" title="Vaciar el historial (conserva los fijados)" disabled><span class="cb-wipe-label">Vaciar</span></button>
      </div>
      <div class="wi-segmented cb-filters" role="tablist" aria-label="Filtrar por tipo">
        ${FILTERS.map(([key, label], index) => `<button type="button" role="tab" data-filter="${key}" aria-selected="${index === 0}" tabindex="${index === 0 ? 0 : -1}" aria-controls="cb-list">${label}</button>`).join('')}
      </div>
      <div class="cb-body">
        <div class="scroll cb-list" id="cb-list" role="listbox" aria-label="Historial del portapapeles" aria-describedby="cb-keys" aria-busy="true"></div>
        <div class="cb-state"></div>
      </div>
      <span class="sr-only" id="cb-keys">${KEYS_HINT}</span>
      <span class="sr-only" role="status" aria-live="polite"></span>
    </div>`;

  const query = root.querySelector<HTMLInputElement>('.cb-input')!;
  const clearSearch = root.querySelector<HTMLButtonElement>('.cb-clear-search')!;
  const pauseButton = root.querySelector<HTMLButtonElement>('.cb-pause')!;
  const wipe = root.querySelector<HTMLButtonElement>('.cb-wipe')!;
  const wipeLabel = root.querySelector<HTMLElement>('.cb-wipe-label')!;
  const filterBar = root.querySelector<HTMLElement>('.cb-filters')!;
  const filterButtons = [...filterBar.querySelectorAll<HTMLButtonElement>('[data-filter]')];
  const list = root.querySelector<HTMLElement>('.cb-list')!;
  const stateHost = root.querySelector<HTMLElement>('.cb-state')!;
  const live = root.querySelector<HTMLElement>('[role="status"]')!;

  let filter: Filter = 'all';
  let listing: Listing | null = null;
  let failure: string | null = null;
  let visible = false;
  let dirty = false;
  let disposed = false;
  let sequence = 0;
  let frame = 0;
  let searchTimer: number | undefined;
  let clockTimer: number | undefined;
  let wipeTimer: number | undefined;
  let focusId: number | null = null;
  let unlisten: (() => void) | undefined;
  const items = new Map<number, Item>();

  const announce = (text: string): void => {
    live.textContent = '';
    window.setTimeout(() => { live.textContent = text; }, 30);
  };

  // ---- rows ---------------------------------------------------------------------------------

  const paintRow = (row: HTMLElement, item: Item, fresh: boolean): void => {
    const previous = items.get(item.id);
    items.set(item.id, item);
    row.dataset.pinned = String(item.pinned);
    row.setAttribute('aria-label', `${KIND_LABEL[item.kind]}: ${headline(item)}${item.pinned ? ', fijado' : ''}`);
    row.dataset.time = String(item.time);
    const time = row.querySelector<HTMLElement>('.cb-time')!;
    const label = relativeTime(item.time);
    if (fresh) time.textContent = label; else morphText(time, label);
    const pin = row.querySelector<HTMLButtonElement>('.cb-pin')!;
    pin.setAttribute('aria-pressed', String(item.pinned));
    pin.setAttribute('aria-label', item.pinned ? 'Desfijar' : 'Fijar');
    pin.title = item.pinned ? 'Desfijar (P)' : 'Fijar arriba (P)';
    if (previous && previous.pinned !== item.pinned) {
      const glyph = pin.firstElementChild as Element | null;
      glyph?.animate(
        [{ transform: `scale(.55) rotate(${item.pinned ? -35 : 35}deg)` }, { transform: 'scale(1) rotate(0deg)' }],
        { duration: ms(duration.slow), easing: ease.spring },
      );
    }
  };

  const loadThumb = (row: HTMLElement, item: Item): void => {
    const slot = row.querySelector<HTMLElement>('.cb-thumb')!;
    const show = (url: string): void => {
      const image = new Image();
      image.alt = '';
      image.decoding = 'async';
      image.draggable = false;
      image.onload = () => {
        if (!slot.isConnected && !row.isConnected) return;
        slot.append(image);
        slot.classList.add('loaded');
        void animateIn(image, { scale: 1.04, y: 0 }, { duration: duration.base });
      };
      image.src = url;
    };
    const cached = thumbs.get(item.id);
    if (cached) { show(cached); return; }
    context.invoke<string>('clipboard_image', { id: item.id }).then((url) => {
      rememberThumb(item.id, url);
      if (!disposed) show(url);
    }).catch(() => { slot.classList.add('missing'); slot.title = 'Miniatura no disponible'; });
  };

  const createRow = (item: Item): HTMLElement => {
    const row = document.createElement('div');
    row.className = 'cb-row wi-row';
    row.setAttribute('role', 'option');
    row.tabIndex = -1;
    row.dataset.id = String(item.id);
    row.dataset.kind = item.kind;
    const lead = item.kind === 'image'
      ? `<span class="cb-thumb" aria-hidden="true">${icon('image')}</span>`
      : `<span class="cb-lead" aria-hidden="true">${icon(item.kind)}</span>`;
    row.innerHTML = `
      ${lead}
      <div class="cb-main">
        <div class="cb-head"></div>
        <div class="cb-meta"><span class="cb-detail wi-ellipsis"></span><span class="cb-time wi-num"></span></div>
      </div>
      <div class="cb-actions">
        <button class="wi-icon-btn cb-pin" type="button" tabindex="-1" aria-pressed="false">${icon('pin')}</button>
        <button class="wi-icon-btn cb-del" type="button" tabindex="-1" aria-label="Eliminar" title="Eliminar (Supr)">${icon('trash')}</button>
      </div>`;
    const head = row.querySelector<HTMLElement>('.cb-head')!;
    head.textContent = headline(item);
    if (item.kind === 'link') { head.classList.add('cb-link'); row.title = item.preview; }
    if (item.kind === 'files') row.title = item.files.map((file) => `${file.dir}\\${file.name}`).join('\n');
    row.querySelector<HTMLElement>('.cb-detail')!.textContent = detail(item);
    paintRow(row, item, true);
    if (item.kind === 'image') loadThumb(row, item);
    return row;
  };

  const rows = (): HTMLElement[] =>
    [...list.children].filter((el): el is HTMLElement => el instanceof HTMLElement && !el.dataset.exiting);

  const syncTabStop = (): void => {
    const all = rows();
    const stop = all.find((row) => Number(row.dataset.id) === focusId) ?? all[0];
    for (const row of all) row.tabIndex = row === stop ? 0 : -1;
  };

  const rowsList = keyedList<Item>(list, {
    key: (item) => String(item.id),
    create: createRow,
    update: (row, item) => {
      const head = row.querySelector<HTMLElement>('.cb-head')!;
      const text = headline(item);
      if (head.textContent !== text) head.textContent = text;
      paintRow(row, item, false);
    },
  });

  // ---- empty / error states -----------------------------------------------------------------

  const states = new Map<string, HTMLElement>();
  const stateNode = (variant: 'empty' | 'paused' | 'nomatch' | 'error', body: string): HTMLElement => {
    let node = states.get(variant);
    if (!node) {
      node = document.createElement('div');
      node.className = 'wi-empty cb-empty';
      const glyph = { empty: 'tab', paused: 'pause', nomatch: 'search', error: 'alert' }[variant] as keyof typeof ICONS;
      const title = {
        empty: 'Tu portapapeles está vacío',
        paused: 'Captura en pausa',
        nomatch: 'Sin resultados',
        error: 'No se pudo cargar el historial',
      }[variant];
      node.innerHTML = `${icon(glyph)}<strong class="cb-empty-title"></strong><span class="wi-muted cb-empty-body"></span>`;
      node.querySelector('.cb-empty-title')!.textContent = title;
      if (variant === 'error') {
        const retry = document.createElement('button');
        retry.type = 'button';
        retry.className = 'wi-btn cb-retry';
        retry.textContent = 'Reintentar';
        retry.addEventListener('click', () => void refresh());
        node.append(retry);
        node.setAttribute('role', 'alert');
      }
      states.set(variant, node);
    }
    node.querySelector<HTMLElement>('.cb-empty-body')!.textContent = body;
    return node;
  };

  // ---- rendering ----------------------------------------------------------------------------

  const render = (): void => {
    const data = listing;
    list.setAttribute('aria-busy', String(!data && !failure));
    if (failure) {
      swapContent(stateHost, stateNode('error', failure));
    } else if (data) {
      let next: HTMLElement | null = null;
      if (data.items.length === 0) {
        if (data.total === 0) {
          next = data.paused
            ? stateNode('paused', 'Reanúdala con el botón de pausa o en Ajustes.')
            : stateNode('empty', 'Copia texto, enlaces, imágenes o archivos y aparecerán aquí.');
        } else {
          const text = query.value.trim();
          next = stateNode('nomatch', text ? `Nada coincide con «${text.length > 28 ? `${text.slice(0, 28)}…` : text}».` : 'No hay elementos de este tipo.');
        }
      }
      swapContent(stateHost, next);
    }
    if (data) {
      const present = new Set(data.items.map((item) => item.id));
      rowsList.sync(data.items);
      for (const id of [...items.keys()]) if (!present.has(id)) items.delete(id);
      syncTabStop();
      pauseButton.classList.toggle('on', data.paused);
      pauseButton.setAttribute('aria-pressed', String(data.paused));
      const label = data.paused ? 'Reanudar captura' : 'Pausar captura';
      pauseButton.setAttribute('aria-label', label);
      pauseButton.title = label;
      pauseButton.innerHTML = icon(data.paused ? 'play' : 'pause');
      wipe.disabled = data.total - data.pinned === 0;
      if (wipe.disabled) resetWipe();
    }
  };

  const refresh = async (): Promise<void> => {
    const mine = ++sequence;
    try {
      const result = await context.invoke<Listing>('clipboard_list', { filter, query: query.value });
      if (mine !== sequence || disposed) return;
      listing = result;
      failure = null;
    } catch (error) {
      if (mine !== sequence || disposed) return;
      failure = message(error, context.native);
    }
    render();
  };

  // Several events in one frame (copy bursts, bump + pin) collapse into one query.
  const requestRefresh = (): void => {
    if (!visible) { dirty = true; return; }
    if (frame) return;
    frame = requestAnimationFrame(() => { frame = 0; void refresh(); });
  };

  const refreshClock = (): void => {
    const now = Date.now();
    for (const row of rows()) {
      const time = row.querySelector<HTMLElement>('.cb-time');
      if (time) morphText(time, relativeTime(Number(row.dataset.time), now));
    }
  };

  // ---- actions ------------------------------------------------------------------------------

  const flashCopied = (row: HTMLElement, item: Item): void => {
    const previous = row.querySelector<HTMLElement>('.cb-copied');
    if (previous) { window.clearTimeout(Number(previous.dataset.timer)); previous.remove(); }
    const text = item.kind === 'image' ? 'Miniatura copiada' : item.truncated && item.kind !== 'files' ? 'Copiado (recortado)' : 'Copiado';
    const badge = document.createElement('span');
    badge.className = 'cb-copied';
    badge.setAttribute('aria-hidden', 'true');
    badge.innerHTML = `${icon('check')}<span></span>`;
    badge.lastElementChild!.textContent = text;
    row.append(badge);
    void animateIn(badge, { x: 8, scale: .92 }, { duration: duration.base, easing: ease.spring });
    row.animate(
      [{ backgroundColor: 'color-mix(in srgb, var(--accent) 24%, transparent)' }, { backgroundColor: 'transparent' }],
      { duration: ms(duration.slow + 200), easing: ease.out },
    );
    badge.dataset.timer = String(window.setTimeout(() => {
      void animateOut(badge, { x: 6, scale: .96 }, { duration: duration.base }).then((done) => { if (done) badge.remove(); });
    }, COPIED_HOLD));
    announce(text);
  };

  const shake = (row: HTMLElement): void => {
    row.animate(
      [{ transform: 'translateX(0)' }, { transform: 'translateX(-5px)' }, { transform: 'translateX(4px)' }, { transform: 'translateX(-2px)' }, { transform: 'translateX(0)' }],
      { duration: ms(duration.slow), easing: ease.out },
    );
  };

  const copyRow = async (row: HTMLElement): Promise<void> => {
    const item = items.get(Number(row.dataset.id));
    if (!item || row.dataset.busy) return;
    row.dataset.busy = 'true';
    try {
      await context.invoke('clipboard_copy', { id: item.id });
      flashCopied(row, item);
    } catch (error) {
      shake(row);
      context.showError(message(error, context.native));
    } finally {
      delete row.dataset.busy;
    }
  };

  const neighbor = (row: HTMLElement): HTMLElement | null => {
    const all = rows();
    const index = all.indexOf(row);
    return all[index + 1] ?? all[index - 1] ?? null;
  };

  const removeRow = async (row: HTMLElement): Promise<void> => {
    const id = Number(row.dataset.id);
    if (!items.has(id)) return;
    const hadFocus = row.contains(document.activeElement);
    const next = neighbor(row);
    if (hadFocus) {
      if (next) { focusId = Number(next.dataset.id); next.tabIndex = 0; next.focus(); } else query.focus();
    }
    try {
      await context.invoke('clipboard_remove', { id });
      announce('Elemento eliminado');
    } catch (error) {
      context.showError(message(error, context.native));
    }
  };

  const togglePin = async (row: HTMLElement): Promise<void> => {
    const item = items.get(Number(row.dataset.id));
    if (!item) return;
    try {
      await context.invoke('clipboard_pin', { id: item.id, pinned: !item.pinned });
      announce(item.pinned ? 'Elemento desfijado' : 'Elemento fijado arriba');
    } catch (error) {
      context.showError(message(error, context.native));
    }
  };

  function resetWipe(): void {
    window.clearTimeout(wipeTimer);
    wipeTimer = undefined;
    wipe.classList.remove('confirm');
    morphText(wipeLabel, 'Vaciar');
  }

  wipe.addEventListener('click', () => {
    if (wipeTimer === undefined) {
      wipe.classList.add('confirm');
      morphText(wipeLabel, '¿Seguro?');
      wipeTimer = window.setTimeout(resetWipe, CONFIRM_RESET);
      return;
    }
    resetWipe();
    context.invoke<number>('clipboard_clear').then((count) => {
      announce(count === 1 ? 'Se eliminó 1 elemento' : `Se eliminaron ${count} elementos`);
    }).catch((error) => context.showError(message(error, context.native)));
  });

  pauseButton.addEventListener('click', () => {
    context.invoke('clipboard_set_paused', { paused: !(listing?.paused ?? false) })
      .catch((error) => context.showError(message(error, context.native)));
  });

  // ---- search / filters ---------------------------------------------------------------------

  const syncClearSearch = (): void => { clearSearch.classList.toggle('shown', query.value.length > 0); };

  query.addEventListener('input', () => {
    syncClearSearch();
    window.clearTimeout(searchTimer);
    searchTimer = window.setTimeout(() => void refresh(), SEARCH_DEBOUNCE);
  });
  query.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && query.value) {
      event.preventDefault();
      event.stopPropagation();
      query.value = '';
      syncClearSearch();
      void refresh();
    } else if (event.key === 'ArrowDown') {
      const first = rows()[0];
      if (first) { event.preventDefault(); first.focus(); }
    }
  });
  clearSearch.addEventListener('click', () => {
    query.value = '';
    syncClearSearch();
    query.focus();
    void refresh();
  });

  const selectFilter = (button: HTMLButtonElement, focus: boolean): void => {
    filter = button.dataset.filter as Filter;
    for (const other of filterButtons) {
      const on = other === button;
      other.setAttribute('aria-selected', String(on));
      other.tabIndex = on ? 0 : -1;
    }
    if (focus) button.focus();
    void refresh();
  };
  filterBar.addEventListener('click', (event) => {
    const button = (event.target as Element).closest<HTMLButtonElement>('[data-filter]');
    if (button && button.dataset.filter !== filter) selectFilter(button, false);
  });
  filterBar.addEventListener('keydown', (event) => {
    const index = filterButtons.findIndex((button) => button.dataset.filter === filter);
    let target = -1;
    if (event.key === 'ArrowRight') target = (index + 1) % filterButtons.length;
    else if (event.key === 'ArrowLeft') target = (index - 1 + filterButtons.length) % filterButtons.length;
    else if (event.key === 'Home') target = 0;
    else if (event.key === 'End') target = filterButtons.length - 1;
    else if (event.key === 'ArrowDown') { const first = rows()[0]; if (first) { event.preventDefault(); first.focus(); } return; }
    if (target < 0) return;
    event.preventDefault();
    selectFilter(filterButtons[target]!, true);
  });

  // ---- list interaction ---------------------------------------------------------------------

  list.addEventListener('click', (event) => {
    const target = event.target as Element;
    const row = target.closest<HTMLElement>('.cb-row');
    if (!row || row.dataset.exiting) return;
    focusId = Number(row.dataset.id);
    if (target.closest('.cb-pin')) void togglePin(row);
    else if (target.closest('.cb-del')) void removeRow(row);
    else void copyRow(row);
  });

  list.addEventListener('focusin', (event) => {
    const row = (event.target as Element).closest<HTMLElement>('.cb-row');
    if (!row) return;
    focusId = Number(row.dataset.id);
    syncTabStop();
  });

  list.addEventListener('keydown', (event) => {
    const row = (event.target as Element).closest<HTMLElement>('.cb-row');
    if (!row || event.target !== row) return;
    const all = rows();
    const index = all.indexOf(row);
    const move = (to: HTMLElement | undefined): void => {
      if (!to) return;
      event.preventDefault();
      to.focus();
      to.scrollIntoView({ block: 'nearest' });
    };
    switch (event.key) {
      case 'ArrowDown': move(all[index + 1]); break;
      case 'ArrowUp':
        if (index === 0) { event.preventDefault(); filterButtons.find((button) => button.tabIndex === 0)?.focus(); } else move(all[index - 1]);
        break;
      case 'Home': move(all[0]); break;
      case 'End': move(all[all.length - 1]); break;
      case 'Enter':
      case ' ':
        event.preventDefault();
        void copyRow(row);
        break;
      case 'Delete':
        event.preventDefault();
        void removeRow(row);
        break;
      case 'p':
      case 'P':
        event.preventDefault();
        void togglePin(row);
        break;
    }
  });

  // ---- lifecycle ----------------------------------------------------------------------------

  context.listen<unknown>('clipboard-changed', requestRefresh).then((off) => {
    if (disposed) off(); else unlisten = off;
  }).catch(() => { /* browser preview: the first query reports the missing backend */ });

  visible = true;
  void refresh();

  return {
    onShow() {
      visible = true;
      if (dirty) { dirty = false; void refresh(); } else refreshClock();
      window.clearInterval(clockTimer);
      clockTimer = window.setInterval(refreshClock, CLOCK_REFRESH);
    },
    onHide() {
      visible = false;
      window.clearInterval(clockTimer);
      clockTimer = undefined;
      window.clearTimeout(searchTimer);
      resetWipe();
      if (frame) { cancelAnimationFrame(frame); frame = 0; dirty = true; }
    },
    dispose() {
      disposed = true;
      unlisten?.();
      window.clearInterval(clockTimer);
      window.clearTimeout(searchTimer);
      window.clearTimeout(wipeTimer);
      if (frame) cancelAnimationFrame(frame);
    },
  };
}

function settings(root: HTMLElement, context: TabContext): void {
  root.innerHTML = `
    <div class="appearance-row">
      <span id="cb-limit-label">Elementos guardados (sin contar fijados)</span>
      <div class="wi-segmented" role="group" aria-labelledby="cb-limit-label">
        ${LIMITS.map((limit) => `<button type="button" data-limit="${limit}" aria-pressed="false" disabled>${limit}</button>`).join('')}
      </div>
    </div>
    <div class="appearance-row">
      <label for="cb-paused">Pausar captura</label>
      <button class="wi-switch" id="cb-paused" type="button" role="switch" aria-checked="false" disabled></button>
    </div>
    <p class="wi-muted cb-settings-note"></p>`;
  const buttons = [...root.querySelectorAll<HTMLButtonElement>('[data-limit]')];
  const toggle = root.querySelector<HTMLButtonElement>('#cb-paused')!;
  const note = root.querySelector<HTMLElement>('.cb-settings-note')!;
  let current: Settings | null = null;

  const paint = (value: Settings): void => {
    current = value;
    for (const button of buttons) {
      button.disabled = false;
      button.setAttribute('aria-pressed', String(Number(button.dataset.limit) === value.limit));
    }
    toggle.disabled = false;
    toggle.setAttribute('aria-checked', String(value.paused));
    note.textContent = `Cada elemento de texto se recorta a ${value.max_text_kb} KiB. Las imágenes se guardan como miniatura (máx. 320 px). Lo que un gestor de contraseñas marca como privado nunca se guarda. Todo queda en este equipo.`;
  };
  const load = (): void => {
    context.invoke<Settings>('clipboard_settings').then(paint).catch((error) => context.showError(message(error, context.native)));
  };

  for (const button of buttons) {
    button.addEventListener('click', () => {
      const limit = Number(button.dataset.limit);
      if (current?.limit === limit) return;
      for (const other of buttons) other.setAttribute('aria-pressed', String(other === button));
      context.invoke('clipboard_set_limit', { limit }).catch((error) => { context.showError(message(error, context.native)); load(); });
    });
  }
  toggle.addEventListener('click', () => {
    const paused = toggle.getAttribute('aria-checked') !== 'true';
    toggle.setAttribute('aria-checked', String(paused));
    context.invoke('clipboard_set_paused', { paused }).catch((error) => { context.showError(message(error, context.native)); load(); });
  });

  // Keep in sync with the tab's pause button while the settings panel is open.
  let off: (() => void) | undefined;
  context.listen<{ paused: boolean; limit: number }>('clipboard-changed', (payload) => {
    if (!root.isConnected) { off?.(); off = undefined; return; }
    if (current && payload && (payload.paused !== current.paused || payload.limit !== current.limit)) {
      paint({ ...current, paused: payload.paused, limit: payload.limit });
    }
  }).then((unlisten) => { if (root.isConnected) off = unlisten; else unlisten(); }).catch(() => { /* preview */ });
  load();
}

const clipboard: TabModule = { id: 'clipboard', label: 'Portapapeles', icon: ICONS.tab, order: 20, mount, settings };
export default clipboard;
