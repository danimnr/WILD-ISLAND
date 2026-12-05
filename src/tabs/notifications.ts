import { duration, ease, keyedList, ms, morphText, swapContent } from '../motion';
import type { TabContext, TabHandle, TabModule } from './types';
import './notifications.css';

// Viewer for the Windows notification center. Windows' change event is not available to this
// unpackaged app (see notifications.rs), so the tab polls ONLY while it is visible.

type Notice = { id: number; app_id: string; app_name: string; title: string; body: string; created_ms: number };
type Reply = { status: 'allowed' | 'denied' | 'unspecified'; total: number; items: Notice[] };
type Row =
  | { kind: 'group'; key: string; name: string; ids: number[] }
  | { kind: 'item'; key: string; n: Notice };
type View = 'loading' | 'list' | 'empty' | 'denied' | 'error';
type Prefs = { interval: 1000 | 2000 | 5000; group: boolean };
type Dismiss = { dir?: number; from?: number; stagger?: boolean; all?: boolean };

const PREFS_KEY = 'notifications';
const DEFAULT_PREFS: Prefs = { interval: 2000, group: true };
const INTERVALS: readonly Prefs['interval'][] = [1000, 2000, 5000];
const SWIPE_START = 6; // px before a press becomes a swipe
const SWIPE_RATIO = .38; // share of the card width (projected) that dismisses

const icons = {
  bell: '<path d="M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9"/><path d="M10.3 21a1.94 1.94 0 0 0 3.4 0"/>',
  close: '<path d="M6 6l12 12M18 6 6 18"/>',
  trash: '<path d="M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3"/>',
  lock: '<rect x="5" y="11" width="14" height="9" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/>',
  alert: '<path d="M12 4 2.5 20h19z"/><path d="M12 10v4M12 17.5v.01"/>',
  open: '<path d="M14 4h6v6M20 4l-9 9M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5"/>',
  retry: '<path d="M20 11a8 8 0 1 0-2 5.5M20 4v7h-7"/>',
};

const appName = (n: Notice): string => n.app_name || n.app_id || 'Aplicación desconocida';

function hue(text: string): number {
  let hash = 0;
  for (let i = 0; i < text.length; i += 1) hash = (hash * 31 + text.charCodeAt(i)) >>> 0;
  return hash % 360;
}

function avatar(name: string, small = false): HTMLElement {
  const element = document.createElement('span');
  element.className = small ? 'np-avatar sm' : 'np-avatar';
  element.setAttribute('aria-hidden', 'true');
  element.style.setProperty('--h', String(hue(name)));
  element.textContent = (name.match(/[\p{L}\p{N}]/u)?.[0] ?? '?').toUpperCase();
  return element;
}

function relative(created: number): string {
  if (!created) return '';
  const seconds = Math.max(0, (Date.now() - created) / 1000);
  if (seconds < 45) return 'ahora';
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `hace ${minutes} min`;
  const hours = Math.round(seconds / 3600);
  if (hours < 24) return `hace ${hours} h`;
  const days = Math.floor(seconds / 86400);
  return days < 2 ? 'ayer' : `hace ${days} d`;
}

function buildRows(items: readonly Notice[], group: boolean): Row[] {
  if (!group) return items.map((n) => ({ kind: 'item', key: `n:${n.id}`, n }));
  // Items arrive newest first, so Map insertion order sorts groups by their newest notification.
  const groups = new Map<string, Notice[]>();
  for (const n of items) {
    const key = n.app_id || n.app_name || '?';
    const list = groups.get(key);
    if (list) list.push(n); else groups.set(key, [n]);
  }
  const rows: Row[] = [];
  for (const [key, list] of groups) {
    rows.push({ kind: 'group', key: `g:${key}`, name: appName(list[0]), ids: list.map((n) => n.id) });
    for (const n of list) rows.push({ kind: 'item', key: `n:${n.id}`, n });
  }
  return rows;
}

const messageOf = (error: unknown): string => (error instanceof Error ? error.message : String(error));

function loadPrefs(context: TabContext): Prefs {
  const stored = context.load<Partial<Prefs>>(PREFS_KEY, {});
  return {
    interval: INTERVALS.includes(stored.interval as Prefs['interval']) ? (stored.interval as Prefs['interval']) : DEFAULT_PREFS.interval,
    group: typeof stored.group === 'boolean' ? stored.group : DEFAULT_PREFS.group,
  };
}

const notifications: TabModule = {
  id: 'notifications',
  label: 'Avisos',
  icon: icons.bell,
  order: 80,

  mount(root, context): TabHandle {
    root.innerHTML = `
      <div class="np-root">
        <div class="np-head">
          <span class="np-count" aria-live="polite">Cargando…</span>
          <button class="wi-btn danger np-clear" type="button" disabled>${context.icon(icons.trash)}<span>Borrar todo</span></button>
        </div>
        <div class="np-body"></div>
        <p class="np-hint wi-muted">Se actualiza mientras esta pestaña está abierta</p>
      </div>`;
    const count = root.querySelector<HTMLElement>('.np-count')!;
    const clearButton = root.querySelector<HTMLButtonElement>('.np-clear')!;
    const host = root.querySelector<HTMLElement>('.np-body')!;

    const listElement = document.createElement('div');
    listElement.className = 'scroll np-list';
    listElement.setAttribute('role', 'list');
    listElement.setAttribute('aria-label', 'Notificaciones de Windows');

    const state = (kind: 'loading' | 'empty' | 'denied' | 'error', markup: string): HTMLElement => {
      const element = document.createElement('div');
      element.className = `wi-empty np-state np-${kind}`;
      element.setAttribute('role', 'status');
      element.innerHTML = markup;
      return element;
    };
    const loadingView = state('loading', '<span class="np-spin" aria-hidden="true"></span><span>Cargando avisos…</span>');
    const emptyView = state('empty', `${context.icon(icons.bell)}<span>No hay avisos</span><span class="wi-muted">Las notificaciones de Windows aparecerán aquí</span>`);
    const deniedView = state('denied', `${context.icon(icons.lock)}<p>Permite el acceso a notificaciones en Configuración &gt; Privacidad &gt; Notificaciones</p><button class="wi-btn primary" type="button">${context.icon(icons.open)}<span>Abrir Configuración</span></button>`);
    const errorView = state('error', `${context.icon(icons.alert)}<p class="np-error-text"></p><button class="wi-btn" type="button">${context.icon(icons.retry)}<span>Reintentar</span></button>`);
    const errorText = errorView.querySelector<HTMLElement>('.np-error-text')!;

    let prefs = loadPrefs(context);
    let items: Notice[] = [];
    let total = 0;
    let view: View | null = null;
    let errorMessage = '';
    let visible = false;
    let inFlight = false;
    let busy = 0; // staggered clears in progress: ignore refreshes so they do not interrupt the choreography
    let seen = false; // first successful load done: later arrivals get a pulse
    let timer: number | undefined;
    const pending = new Set<number>(); // removed in the UI, backend call still running
    const known = new Set<number>();
    const rowData = new WeakMap<HTMLElement, Row>();

    const views: Record<View, HTMLElement> = { loading: loadingView, list: listElement, empty: emptyView, denied: deniedView, error: errorView };
    const setView = (next: View): void => {
      if (view === next) return;
      view = next;
      swapContent(host, views[next]);
    };

    const cards = (): HTMLElement[] => [...listElement.querySelectorAll<HTMLElement>('.np-card:not([inert])')];

    // ---- exits -------------------------------------------------------------------------------
    const flyOut = (id: number, dir: number, delay = 0, from = 0): Promise<void> => {
      const card = list.element(`n:${id}`)?.querySelector<HTMLElement>('.np-card');
      if (!card) return Promise.resolve();
      card.style.pointerEvents = 'none';
      const time = ms(duration.base);
      if (!time) { card.style.opacity = '0'; return Promise.resolve(); }
      const distance = dir * ((card.offsetWidth || 380) + 24);
      const animation = card.animate(
        [
          { transform: `translateX(${from}px)`, opacity: card.style.opacity || '1' },
          { transform: `translateX(${distance}px)`, opacity: 0 },
        ],
        { duration: time, delay: ms(delay), easing: ease.out, fill: 'both' },
      );
      return animation.finished.then(() => undefined, () => undefined);
    };

    const dismiss = async (ids: readonly number[], options: Dismiss = {}): Promise<void> => {
      if (!ids.length) return;
      for (const id of ids) pending.add(id);
      const removal = (options.all ? context.invoke('notifications_clear') : context.invoke('notifications_remove', { ids: [...ids] }))
        .then(() => true, (error) => { context.showError(messageOf(error)); return false; });
      const gone = new Set(ids);
      const drop = (): void => { items = items.filter((n) => !gone.has(n.id)); render(); };
      if (options.stagger) {
        busy += 1;
        await Promise.all(ids.slice(0, 40).map((id, index) => flyOut(id, 1, Math.min(index, 7) * 35)));
        drop();
      } else {
        const dir = options.dir ?? 1;
        for (const id of ids) void flyOut(id, dir, 0, options.from ?? 0);
        drop();
      }
      const ok = await removal;
      for (const id of ids) pending.delete(id);
      if (options.stagger) busy -= 1;
      if (!ok) void refresh();
    };

    // ---- rows --------------------------------------------------------------------------------
    const nextCard = (card: HTMLElement, step: 1 | -1): HTMLElement | undefined => {
      const all = cards();
      return all[all.indexOf(card) + step];
    };

    const attachSwipe = (card: HTMLElement, notice: Notice): void => {
      let drag: { pointer: number; x: number; y: number; dx: number; v: number; t: number; px: number; active: boolean } | null = null;
      card.addEventListener('pointerdown', (event) => {
        if (event.button !== 0 || (event.target as Element).closest('button')) return;
        drag = { pointer: event.pointerId, x: event.clientX, y: event.clientY, dx: 0, v: 0, t: event.timeStamp, px: event.clientX, active: false };
      });
      card.addEventListener('pointermove', (event) => {
        if (!drag || event.pointerId !== drag.pointer) return;
        const dx = event.clientX - drag.x;
        if (!drag.active) {
          if (Math.abs(dx) < SWIPE_START) return;
          if (Math.abs(event.clientY - drag.y) > Math.abs(dx)) { drag = null; return; }
          drag.active = true;
          card.setPointerCapture(event.pointerId);
          card.classList.add('dragging');
          for (const animation of card.getAnimations()) animation.cancel();
        }
        const dt = event.timeStamp - drag.t;
        if (dt > 0) drag.v = .6 * drag.v + .4 * ((event.clientX - drag.px) / dt);
        drag.t = event.timeStamp;
        drag.px = event.clientX;
        drag.dx = dx;
        const width = card.offsetWidth || 380;
        card.style.transform = `translateX(${dx}px)`;
        card.style.opacity = String(1 - Math.min(.75, Math.abs(dx) / width));
      });
      const finish = (event: PointerEvent, cancelled: boolean): void => {
        if (!drag || event.pointerId !== drag.pointer) return;
        const current = drag;
        drag = null;
        if (!current.active) return;
        card.classList.remove('dragging');
        if (card.hasPointerCapture(event.pointerId)) card.releasePointerCapture(event.pointerId);
        const width = card.offsetWidth || 380;
        const projected = current.dx + current.v * 180;
        const opacity = card.style.opacity || '1';
        if (!cancelled && Math.abs(projected) > width * SWIPE_RATIO) {
          void dismiss([notice.id], { dir: Math.sign(projected) || 1, from: current.dx });
          return;
        }
        // Not far enough: damped spring back to rest.
        card.style.transform = '';
        card.style.opacity = '';
        const time = ms(duration.slow);
        if (time) card.animate([{ transform: `translateX(${current.dx}px)`, opacity }, { transform: 'translateX(0)', opacity: '1' }], { duration: time, easing: ease.spring, fill: 'none' });
      };
      card.addEventListener('pointerup', (event) => finish(event, false));
      card.addEventListener('pointercancel', (event) => finish(event, true));
    };

    const createItem = (row: Extract<Row, { kind: 'item' }>): HTMLElement => {
      const n = row.n;
      const name = appName(n);
      const element = document.createElement('div');
      element.className = 'np-row np-item';
      element.setAttribute('role', 'listitem');
      const card = document.createElement('div');
      card.className = 'np-card';
      card.tabIndex = 0;
      card.setAttribute('aria-label', `${name}: ${n.title || 'sin título'}${n.body ? `. ${n.body}` : ''}. Suprimir para borrar.`);
      card.title = [n.title, n.body].filter(Boolean).join('\n');
      if (seen && !known.has(n.id)) {
        card.classList.add('fresh');
        card.addEventListener('animationend', () => card.classList.remove('fresh'), { once: true });
      }

      const text = document.createElement('div');
      text.className = 'np-text';
      const top = document.createElement('div');
      top.className = 'np-top';
      const title = document.createElement('span');
      title.className = 'np-title wi-ellipsis';
      title.textContent = n.title || (n.body ? '' : 'Sin contenido');
      const time = document.createElement('time');
      time.className = 'np-time wi-muted';
      top.append(title, time);
      text.append(top);
      if (n.body) {
        const body = document.createElement('div');
        body.className = 'np-bodytext';
        body.textContent = n.body;
        text.append(body);
      }
      const meta = document.createElement('div');
      meta.className = 'np-app wi-muted wi-ellipsis';
      meta.textContent = name;
      text.append(meta);

      const close = document.createElement('button');
      close.type = 'button';
      close.className = 'wi-icon-btn np-x';
      close.setAttribute('aria-label', `Borrar notificación de ${name}`);
      close.title = 'Borrar';
      close.innerHTML = context.icon(icons.close);
      close.addEventListener('click', () => {
        const next = nextCard(card, 1) ?? nextCard(card, -1);
        void dismiss([n.id], { dir: 1 });
        next?.focus();
      });

      card.addEventListener('keydown', (event) => {
        if (event.key === 'Delete' || event.key === 'Backspace') {
          event.preventDefault();
          const next = nextCard(card, 1) ?? nextCard(card, -1);
          void dismiss([n.id], { dir: 1 });
          next?.focus();
        } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
          event.preventDefault();
          nextCard(card, event.key === 'ArrowDown' ? 1 : -1)?.focus();
        }
      });
      attachSwipe(card, n);
      card.append(avatar(name), text, close);
      element.append(card);
      rowData.set(element, row);
      return element;
    };

    const createGroup = (row: Extract<Row, { kind: 'group' }>): HTMLElement => {
      const element = document.createElement('div');
      element.className = 'np-row np-group';
      element.setAttribute('role', 'listitem');
      const head = document.createElement('div');
      head.className = 'np-ghead';
      const label = document.createElement('span');
      label.className = 'np-gname wi-ellipsis';
      label.textContent = row.name;
      const chip = document.createElement('span');
      chip.className = 'wi-chip np-gcount wi-num';
      chip.textContent = String(row.ids.length);
      const clear = document.createElement('button');
      clear.type = 'button';
      clear.className = 'wi-icon-btn np-gclear';
      clear.title = `Borrar avisos de ${row.name}`;
      clear.setAttribute('aria-label', `Borrar todos los avisos de ${row.name}`);
      clear.innerHTML = context.icon(icons.trash);
      clear.addEventListener('click', () => {
        const current = rowData.get(element);
        if (current?.kind === 'group') void dismiss(current.ids, { stagger: true });
      });
      head.append(avatar(row.name, true), label, chip, clear);
      element.append(head);
      rowData.set(element, row);
      return element;
    };

    const list = keyedList<Row>(listElement, {
      key: (row) => row.key,
      create: (row) => (row.kind === 'group' ? createGroup(row) : createItem(row)),
      update(element, row) {
        rowData.set(element, row);
        if (row.kind === 'group') {
          morphText(element.querySelector<HTMLElement>('.np-gcount')!, String(row.ids.length));
        }
      },
    });

    // ---- rendering ---------------------------------------------------------------------------
    const paintTimes = (): void => {
      for (const element of listElement.querySelectorAll<HTMLElement>('.np-item')) {
        const row = rowData.get(element);
        const time = element.querySelector<HTMLTimeElement>('.np-time');
        if (row?.kind !== 'item' || !time) continue;
        morphText(time, relative(row.n.created_ms));
        if (row.n.created_ms) time.dateTime = new Date(row.n.created_ms).toISOString();
      }
    };

    const setCount = (text: string): void => morphText(count, text);

    const render = (): void => {
      listElement.dataset.group = String(prefs.group);
      clearButton.disabled = items.length === 0;
      if (items.length) {
        setView('list');
        list.sync(buildRows(items, prefs.group));
        setCount(total > items.length ? `${items.length} de ${total} avisos` : `${items.length} ${items.length === 1 ? 'aviso' : 'avisos'}`);
      } else {
        list.sync([]);
        setView('empty');
        setCount('Sin avisos');
      }
      for (const n of items) known.add(n.id);
      paintTimes();
    };

    const showProblem = (kind: 'denied' | 'error', label: string): void => {
      items = [];
      total = 0;
      clearButton.disabled = true;
      list.sync([]);
      setView(kind);
      setCount(label);
    };

    const apply = (reply: Reply): void => {
      errorMessage = '';
      if (reply.status !== 'allowed') { showProblem('denied', 'Sin acceso'); return; }
      items = reply.items.filter((n) => !pending.has(n.id));
      total = Math.max(reply.total - (reply.items.length - items.length), items.length);
      render();
      seen = true;
    };

    const refresh = async (): Promise<void> => {
      if (inFlight || busy > 0 || !visible) return;
      inFlight = true;
      try {
        const reply = await context.invoke<Reply>('notifications_list');
        if (visible && busy === 0) apply(reply);
      } catch (error) {
        if (!visible) return;
        const message = messageOf(error);
        if (message !== errorMessage || view !== 'error') {
          errorMessage = message;
          if (errorText.textContent !== message) morphText(errorText, message);
          showProblem('error', 'No disponible');
        }
      } finally {
        inFlight = false;
      }
    };

    // ---- events ------------------------------------------------------------------------------
    clearButton.addEventListener('click', () => {
      if (!items.length) return;
      void dismiss(items.map((n) => n.id), { stagger: true, all: true });
    });
    deniedView.querySelector('button')!.addEventListener('click', () => {
      context.invoke('notifications_open_settings').catch((error) => context.showError(messageOf(error)));
    });
    errorView.querySelector('button')!.addEventListener('click', () => { void refresh(); });

    swapContent(host, loadingView);
    view = 'loading';
    if (!context.native) {
      errorMessage = 'Los avisos solo están disponibles en la aplicación de Windows.';
      errorText.textContent = errorMessage;
      errorView.querySelector('button')!.setAttribute('hidden', '');
      showProblem('error', 'No disponible');
    }

    return {
      onShow() {
        if (!context.native) return;
        visible = true;
        prefs = loadPrefs(context);
        void refresh();
        clearInterval(timer);
        timer = window.setInterval(() => void refresh(), prefs.interval);
      },
      onHide() {
        visible = false;
        clearInterval(timer);
        timer = undefined;
      },
      dispose() {
        visible = false;
        clearInterval(timer);
      },
    };
  },

  settings(root, context) {
    let prefs = loadPrefs(context);
    const save = (): void => context.save(PREFS_KEY, prefs);

    const interval = document.createElement('div');
    interval.className = 'appearance-row';
    const intervalLabel = document.createElement('span');
    intervalLabel.id = 'np-set-interval';
    intervalLabel.textContent = 'Actualizar cada';
    const segmented = document.createElement('div');
    segmented.className = 'wi-segmented';
    segmented.setAttribute('role', 'group');
    segmented.setAttribute('aria-labelledby', 'np-set-interval');
    const buttons = INTERVALS.map((value) => {
      const button = document.createElement('button');
      button.type = 'button';
      button.textContent = `${value / 1000} s`;
      button.addEventListener('click', () => {
        prefs = { ...prefs, interval: value };
        save();
        paint();
      });
      segmented.append(button);
      return { value, button };
    });
    const paint = (): void => {
      for (const { value, button } of buttons) button.setAttribute('aria-pressed', String(prefs.interval === value));
    };
    interval.append(intervalLabel, segmented);

    const group = document.createElement('div');
    group.className = 'appearance-row';
    const groupLabel = document.createElement('span');
    groupLabel.id = 'np-set-group';
    groupLabel.textContent = 'Agrupar por aplicación';
    const toggle = document.createElement('button');
    toggle.type = 'button';
    toggle.className = 'wi-switch';
    toggle.setAttribute('role', 'switch');
    toggle.setAttribute('aria-labelledby', 'np-set-group');
    const paintToggle = (): void => toggle.setAttribute('aria-checked', String(prefs.group));
    toggle.addEventListener('click', () => {
      prefs = { ...prefs, group: !prefs.group };
      save();
      paintToggle();
    });
    group.append(groupLabel, toggle);

    paint();
    paintToggle();
    root.append(interval, group);
  },
};

export default notifications;
