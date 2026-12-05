// Tab bar + panels for the expanded island. Owns: lazy mounting, animated tab switching
// (directional slide + fade, interruptible), the sliding active indicator, badges, status
// chips, per-tab visibility preference. Feature modules only see TabContext.
import { animateIn, animateOut, duration, ease, glide, keyedList, release, type KeyedList } from '../motion';
import { prefs } from '../prefs';
import type { TabHandle, TabModule } from '../tabs/types';

interface Entry {
  module: TabModule;
  button?: HTMLButtonElement;
  panel?: HTMLElement;
  handle?: TabHandle | void;
  mounted: boolean;
}

export interface TabManager {
  register(modules: TabModule[]): void;
  /** Visible (not user-hidden) module ids in bar order. */
  ids(): string[];
  all(): TabModule[];
  select(id: string, animate?: boolean): void;
  current(): string | undefined;
  /** The island expanded/collapsed: forwards onShow/onHide to the active tab. */
  setVisible(visible: boolean): void;
  setBadge(id: string, text: string | null): void;
  addChip(chip: HTMLElement): () => void;
  /** Re-read the hidden-tabs preference (animated). */
  refresh(): void;
  /** Move focus to the active tab button. */
  focusButton(): void;
}

export function createTabs(options: {
  nav: HTMLElement;
  panels: HTMLElement;
  chips: HTMLElement;
  mount(module: TabModule, root: HTMLElement): TabHandle | void;
  onSelect?(id: string): void;
}): TabManager {
  const entries = new Map<string, Entry>();
  const indicator = document.createElement('span');
  indicator.className = 'tab-indicator';
  indicator.setAttribute('aria-hidden', 'true');
  const buttons = document.createElement('div');
  buttons.className = 'tab-buttons';
  buttons.setAttribute('role', 'tablist');
  buttons.setAttribute('aria-label', 'Secciones de Wild Island');
  options.nav.append(indicator, buttons);

  let current: string | undefined;
  let visible = false;
  let list: KeyedList<TabModule> | undefined;
  let indicatorPlaced = false;

  const bar = (): TabModule[] => [...entries.values()]
    .map((entry) => entry.module)
    .filter((module) => !module.hidden && (module.id === 'home' || !prefs.hiddenTabs().includes(module.id)))
    .sort((a, b) => a.order - b.order);

  function placeIndicator(): void {
    const button = current ? entries.get(current)?.button : undefined;
    if (!button || !button.offsetWidth) {
      indicator.style.opacity = '0';
      return;
    }
    if (!indicatorPlaced) {
      indicator.style.transition = 'none';
      indicatorPlaced = true;
    }
    indicator.style.opacity = '1';
    indicator.style.width = `${button.offsetWidth}px`;
    indicator.style.transform = `translateX(${button.offsetLeft}px)`;
    void indicator.offsetWidth;
    indicator.style.transition = '';
  }

  function makeButton(module: TabModule): HTMLButtonElement {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'tab-button';
    button.dataset.tab = module.id;
    button.setAttribute('role', 'tab');
    button.setAttribute('aria-label', module.label);
    button.title = module.label;
    button.innerHTML = `<svg class="icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${module.icon}</svg><span class="tab-badge" hidden></span>`;
    button.addEventListener('click', () => select(module.id));
    return button;
  }

  function sync(): void {
    const modules = bar();
    list ??= keyedList<TabModule>(buttons, {
      key: (module) => module.id,
      mode: 'grid',
      create: (module) => {
        const entry = entries.get(module.id)!;
        entry.button ??= makeButton(module);
        return entry.button;
      },
    });
    list.sync(modules);
    modules.forEach((module, index) => entries.get(module.id)?.button?.style.setProperty('--i', String(index)));
    for (const entry of entries.values()) {
      entry.button?.setAttribute('aria-selected', String(entry.module.id === current));
      if (entry.button) entry.button.tabIndex = entry.module.id === current ? 0 : -1;
    }
    // If the active tab was just hidden, go home.
    if (current && !modules.some((module) => module.id === current)) select('home');
    requestAnimationFrame(placeIndicator);
  }

  function ensurePanel(entry: Entry): HTMLElement {
    if (entry.panel) return entry.panel;
    const panel = document.createElement('section');
    panel.className = 'tab-panel tab-root';
    panel.dataset.tab = entry.module.id;
    panel.setAttribute('role', 'tabpanel');
    panel.setAttribute('aria-label', entry.module.label);
    panel.hidden = true;
    panel.inert = true;
    options.panels.append(panel);
    entry.panel = panel;
    return panel;
  }

  function select(id: string, animate = true): void {
    const next = entries.get(id);
    if (!next || next.module.hidden || id === current) return;
    const previous = current ? entries.get(current) : undefined;
    const order = bar().map((module) => module.id);
    const direction = previous && order.indexOf(id) < order.indexOf(previous.module.id) ? -1 : 1;
    current = id;
    options.onSelect?.(id);

    const panel = ensurePanel(next);
    if (!next.mounted) {
      next.mounted = true;
      try {
        next.handle = options.mount(next.module, panel);
      } catch (error) {
        panel.innerHTML = '<div class="wi-empty"><span>No se pudo cargar esta sección.</span></div>';
        console.error(error);
      }
    }

    for (const entry of entries.values()) {
      entry.button?.setAttribute('aria-selected', String(entry.module.id === id));
      if (entry.button) entry.button.tabIndex = entry.module.id === id ? 0 : -1;
    }
    placeIndicator();

    if (previous?.panel) {
      const leaving = previous.panel;
      leaving.inert = true;
      if (animate) {
        const exit = glide(leaving, { opacity: 0, transform: `translateX(${-direction * 14}px)` }, { duration: duration.fast + 40, easing: ease.in });
        const finish = (): void => {
          if (current === previous.module.id) return;
          leaving.hidden = true;
          release(leaving);
        };
        if (exit) void exit.finished.then(finish, () => undefined);
        else finish();
      } else {
        leaving.hidden = true;
        release(leaving);
      }
      if (visible) previous.handle?.onHide?.();
    }

    const wasHidden = panel.hidden;
    panel.hidden = false;
    panel.inert = false;
    if (animate && wasHidden) {
      Object.assign(panel.style, { opacity: '0', transform: `translateX(${direction * 14}px)` });
      void panel.offsetWidth;
      const enter = glide(panel, { opacity: 1, transform: 'none' }, { duration: duration.base + 60, easing: ease.out, delay: 50 });
      if (enter) void enter.finished.then(() => { if (current === id) release(panel); }, () => undefined);
      else release(panel);
    } else {
      glide(panel, { opacity: 1, transform: 'none' }, { duration: duration.base, easing: ease.out })?.finished
        .then(() => { if (current === id) release(panel); }, () => undefined);
    }
    if (visible) next.handle?.onShow?.();
  }

  options.nav.addEventListener('keydown', (event) => {
    if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return;
    const order = bar().map((module) => module.id);
    if (!order.length || !current) return;
    event.preventDefault();
    const index = order.indexOf(current);
    const next = event.key === 'Home' ? 0 : event.key === 'End' ? order.length - 1
      : (index + (event.key === 'ArrowRight' ? 1 : -1) + order.length) % order.length;
    select(order[next]);
    entries.get(order[next])?.button?.focus({ preventScroll: true });
  });
  window.addEventListener('resize', placeIndicator);

  return {
    register(modules) {
      for (const module of modules) entries.set(module.id, { module, mounted: false });
      sync();
    },
    ids: () => bar().map((module) => module.id),
    all: () => [...entries.values()].map((entry) => entry.module),
    select,
    current: () => current,
    setVisible(value) {
      if (visible === value) return;
      visible = value;
      const handle = current ? entries.get(current)?.handle : undefined;
      if (value) {
        requestAnimationFrame(placeIndicator);
        handle?.onShow?.();
      } else {
        handle?.onHide?.();
      }
    },
    setBadge(id, text) {
      const badge = entries.get(id)?.button?.querySelector<HTMLElement>('.tab-badge');
      if (!badge) return;
      if (text === null || text === '') {
        if (badge.hidden) return;
        void animateOut(badge, { scale: .4, y: 0 }).then((done) => { if (done) badge.hidden = true; });
        return;
      }
      const wasHidden = badge.hidden;
      badge.textContent = text;
      badge.hidden = false;
      if (wasHidden) void animateIn(badge, { scale: .4, y: 0 }, { easing: ease.spring });
    },
    addChip(chip) {
      const slot = document.createElement('div');
      slot.className = 'status-chip';
      slot.append(chip);
      options.chips.append(slot);
      void animateIn(slot, { x: -8, scale: .9, y: 0 });
      let removed = false;
      return () => {
        if (removed) return;
        removed = true;
        void animateOut(slot, { x: -8, scale: .9, y: 0 }).then((done) => { if (done) slot.remove(); });
      };
    },
    refresh: sync,
    focusButton() {
      if (current) entries.get(current)?.button?.focus({ preventScroll: true });
    },
  };
}
