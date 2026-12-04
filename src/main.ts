import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import './style.css';

type Snapshot = {
  battery: { percent: number; charging: boolean } | null;
};
type Appearance = { width: number; height: number };
type SurfaceMode = 'compact' | 'transition' | 'expanded';

const defaultAppearance: Appearance = { width: 380, height: 42 };
const previewStorageKey = 'wild-island-preview-appearance';

const icons = {
  more: '<circle class="filled" cx="5" cy="12" r="1.5"/><circle class="filled" cx="12" cy="12" r="1.5"/><circle class="filled" cx="19" cy="12" r="1.5"/>',
  exit: '<path d="M9 4H5v16h4m6-12 4 4-4 4m-6-4h10"/>',
  size: '<rect x="3" y="6" width="18" height="12" rx="3"/><path d="m7 10-2 2 2 2m10-4 2 2-2 2M5 12h14"/>',
  battery: '<rect x="3" y="7" width="17" height="10" rx="2"/><path d="M23 10v4"/><rect class="battery-fill filled" x="6" y="10" width="11" height="4" rx=".5"/>',
  charging: '<path class="filled" d="m13 2-8 12h6l-1 8 9-13h-7z"/>',
};
function icon(name: keyof typeof icons, extraClass = ''): string {
  return `<svg class="icon ${extraClass}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${icons[name]}</svg>`;
}

const app = document.querySelector<HTMLElement>('#app')!;
app.innerHTML = `
  <section class="island" aria-label="Wild Island" data-expanded="false">
    <div class="surface-backdrop" aria-hidden="true"></div>
    <div class="content-clip">
      <button class="compact" type="button" aria-label="Abrir Wild Island" aria-expanded="false" aria-controls="expanded-panel">
        <time class="compact-clock">--:--</time>
      </button>
      <div class="expanded" id="expanded-panel" inert>
        <header class="header">
          <span class="eyebrow">TU ESPACIO</span>
          <div class="menu-anchor">
            <button class="icon-button menu-button" type="button" aria-label="Opciones de Wild Island" aria-expanded="false" aria-controls="island-menu">${icon('more')}</button>
            <div class="menu" id="island-menu" hidden>
              <button class="size-button menu-item" type="button">${icon('size')}<span>Tamaño de la isla</span></button>
              <button class="quit-button menu-item" type="button">${icon('exit')}<span>Salir de Wild Island</span></button>
            </div>
          </div>
        </header>
        <div class="home">
          <time class="home-clock">--:--</time>
        </div>
        <section class="settings" aria-labelledby="settings-title" hidden>
          <h2 class="sr-only" id="settings-title">Tamaño de la isla compacta</h2>
          <div class="settings-fields">
            <div class="setting">
              <label for="island-width">Ancho <output id="width-value" for="island-width">380 px</output></label>
              <input id="island-width" type="range" min="280" max="560" step="1" value="380" aria-describedby="settings-message" />
            </div>
            <div class="setting">
              <label for="island-height">Alto <output id="height-value" for="island-height">42 px</output></label>
              <input id="island-height" type="range" min="32" max="64" step="1" value="42" aria-describedby="settings-message" />
            </div>
          </div>
          <div class="settings-actions">
            <button class="text-button reset-size" type="button">Restablecer</button>
            <span class="size-preview-track" title="Vista compacta a escala 25 %" aria-hidden="true"><span class="size-preview"><span class="size-preview-surface"></span></span></span>
            <button class="text-button back-button" type="button">Volver</button>
          </div>
          <p class="settings-message" id="settings-message" role="status" aria-live="polite" aria-atomic="true"></p>
        </section>
        <p class="notice" role="status" aria-live="polite" aria-atomic="true" hidden></p>
        <footer class="footer">
          <time class="date"></time>
          <span class="battery" hidden></span>
          <span class="footer-mark" aria-hidden="true">WILD ISLAND</span>
        </footer>
      </div>
    </div>
  </section>
  <div class="startup-error" role="alert" hidden>
    <span>No se pudo cargar el tamaño.</span>
    <button class="retry-appearance" type="button">Reintentar</button>
  </div>
`;

function element<T extends HTMLElement = HTMLElement>(selector: string): T {
  return app.querySelector<T>(selector)!;
}
const island = element('.island');
const compact = element<HTMLButtonElement>('.compact');
const panel = element('.expanded');
const menu = element('.menu');
const menuButton = element<HTMLButtonElement>('.menu-button');
const notice = element('.notice');
const battery = element('.battery');
const clocks = app.querySelectorAll<HTMLTimeElement>('.compact-clock, .home-clock');
const date = element<HTMLTimeElement>('.date');
const home = element('.home');
const settings = element('.settings');
const settingsMessage = element('.settings-message');
const widthInput = element<HTMLInputElement>('#island-width');
const heightInput = element<HTMLInputElement>('#island-height');
const widthValue = element<HTMLOutputElement>('#width-value');
const heightValue = element<HTMLOutputElement>('#height-value');
const sizeButton = element<HTMLButtonElement>('.size-button');
const startupError = element('.startup-error');
const native = isTauri();
const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)');
const timeFormat = new Intl.DateTimeFormat('es-ES', { hour: '2-digit', minute: '2-digit', hour12: false });
const dateFormat = new Intl.DateTimeFormat('es-ES', { weekday: 'short', day: 'numeric', month: 'short' });

let snapshot: Snapshot = { battery: null };
let ready = false;
let expanded = false;
let desiredExpanded = false;
let pointerInside = false;
let collapseTimer: number | undefined;
let clockTimer: number | undefined;
let unlisten: UnlistenFn | undefined;
let unlistenErrors: UnlistenFn | undefined;
let unlistenCollapse: UnlistenFn | undefined;
let disposed = false;
let ignoreFocus = false;
let keyboardNavigation = false;
let appearance = { ...defaultAppearance };
let persistedAppearance = { ...defaultAppearance };
let appearanceRevision = 0;
let appearanceWrites: Promise<void> = Promise.resolve();
let surfaceRevision = 0;
let regionRequests: Promise<void> = Promise.resolve();
let finishMotion: (() => void) | undefined;
let focusAfterExpansion: HTMLElement | undefined;
let focusAfterCollapse = false;
let rangeInteraction: number | undefined;

function showError(message: string): void {
  notice.textContent = message;
  notice.hidden = !message;
}

// The HWND stays 600 × 260. Only its native hit region changes, never mid-animation.
function requestRegion(mode: SurfaceMode, revision: number): Promise<boolean | null> {
  const request = regionRequests.then(async () => {
    if (disposed || revision !== surfaceRevision) return null;
    return native ? invoke<boolean>('set_surface_mode', { mode }) : true;
  });
  regionRequests = request.then(() => undefined, () => undefined);
  return request;
}

function closeMenu(): void {
  menu.hidden = true;
  menuButton.setAttribute('aria-expanded', 'false');
}

function focusCompact(): void {
  focusAfterCollapse = false;
  ignoreFocus = true;
  compact.focus({ preventScroll: true });
  ignoreFocus = false;
}

function setSettings(value: boolean, moveFocus = true): void {
  settings.hidden = !value;
  home.hidden = value;
  closeMenu();
  if (moveFocus) (value ? widthInput : menuButton).focus({ preventScroll: true });
}

function applyAppearance(value: Appearance): void {
  appearance = { ...value };
  island.style.setProperty('--compact-width', `${value.width}px`);
  island.style.setProperty('--compact-height', `${value.height}px`);
  widthInput.value = String(value.width);
  heightInput.value = String(value.height);
  widthValue.value = `${value.width} px`;
  heightValue.value = `${value.height} px`;
  widthInput.setAttribute('aria-valuetext', `${value.width} píxeles`);
  heightInput.setAttribute('aria-valuetext', `${value.height} píxeles`);
}

function previewAppearance(): Appearance {
  try {
    const stored: unknown = JSON.parse(localStorage.getItem(previewStorageKey) ?? 'null');
    if (stored && typeof stored === 'object' && 'width' in stored && 'height' in stored
      && typeof stored.width === 'number' && Number.isInteger(stored.width) && stored.width >= 280 && stored.width <= 560
      && typeof stored.height === 'number' && Number.isInteger(stored.height) && stored.height >= 32 && stored.height <= 64) {
      return { width: stored.width, height: stored.height };
    }
  } catch {
    settingsMessage.textContent = 'Vista previa · el almacenamiento del navegador no está disponible.';
  }
  return { ...defaultAppearance };
}

async function initializeAppearance(): Promise<void> {
  startupError.hidden = true;
  try {
    const initial = native ? await invoke<Appearance>('get_appearance') : previewAppearance();
    if (disposed) return;
    persistedAppearance = { ...initial };
    applyAppearance(initial);
    // Establish the saved endpoint while startup transitions are disabled.
    void getComputedStyle(island).height;
    if (!native && !settingsMessage.textContent) settingsMessage.textContent = 'Vista previa · se guarda solo en este navegador.';
    await requestRegion('compact', surfaceRevision);
    if (disposed) return;
    ready = true;
    app.dataset.ready = 'true';
  } catch {
    if (!disposed) startupError.hidden = false;
  }
}
element<HTMLButtonElement>('.retry-appearance').addEventListener('click', () => void initializeAppearance());

function saveAppearance(): void {
  const value = { ...appearance };
  const revision = ++appearanceRevision;
  settingsMessage.classList.remove('is-error');
  settingsMessage.textContent = native ? 'Guardando…' : 'Guardando vista previa…';
  appearanceWrites = appearanceWrites.then(async () => {
    if (disposed || revision !== appearanceRevision) return;
    try {
      const saved = native
        ? await invoke<Appearance>('set_appearance', { appearance: value })
        : (localStorage.setItem(previewStorageKey, JSON.stringify(value)), value);
      if (disposed) return;
      persistedAppearance = { ...saved };
      if (revision !== appearanceRevision && !settings.hidden) return;
      applyAppearance(saved);
      settingsMessage.textContent = native ? 'Tamaño guardado.' : 'Vista previa · guardado solo en este navegador.';
    } catch {
      if (disposed || revision !== appearanceRevision) return;
      applyAppearance(persistedAppearance);
      settingsMessage.classList.add('is-error');
      settingsMessage.textContent = 'No se pudo guardar el tamaño. Vuelve a intentarlo.';
    }
  });
}
for (const input of [widthInput, heightInput]) {
  input.addEventListener('input', () => {
    // Preview only: persistence waits for change (release or keyboard commitment).
    appearanceRevision += 1;
    applyAppearance({ width: Number(widthInput.value), height: Number(heightInput.value) });
  });
  input.addEventListener('change', saveAppearance);
  input.addEventListener('pointerdown', (event) => {
    rangeInteraction = event.pointerId;
    clearTimeout(collapseTimer);
    input.setPointerCapture(event.pointerId);
  });
  input.addEventListener('lostpointercapture', releaseRange);
}
function releaseRange(event: PointerEvent): void {
  if (rangeInteraction !== event.pointerId) return;
  rangeInteraction = undefined;
  const bounds = island.getBoundingClientRect();
  pointerInside = event.clientX >= bounds.left && event.clientX <= bounds.right
    && event.clientY >= bounds.top && event.clientY <= bounds.bottom;
  if (!pointerInside) scheduleCollapse();
}
window.addEventListener('pointerup', releaseRange);
window.addEventListener('pointercancel', releaseRange);
element<HTMLButtonElement>('.reset-size').addEventListener('click', () => {
  applyAppearance(defaultAppearance);
  saveAppearance();
});
sizeButton.addEventListener('click', () => setSettings(true));
element<HTMLButtonElement>('.back-button').addEventListener('click', () => setSettings(false));

function waitForSurfaceMotion(revision: number, onFinish: () => void): void {
  const finish = (): void => {
    island.removeEventListener('transitionend', check);
    island.removeEventListener('transitioncancel', check);
    if (finishMotion === finish) finishMotion = undefined;
    onFinish();
  };
  const check = (): void => {
    const moving = island.getAnimations().some((animation) =>
      animation instanceof CSSTransition
      && (animation.transitionProperty === 'width' || animation.transitionProperty === 'height')
      && animation.playState === 'running');
    if (revision !== surfaceRevision || reducedMotion.matches || !moving) finish();
  };
  finishMotion = finish;
  island.addEventListener('transitionend', check);
  island.addEventListener('transitioncancel', check);
  // Flush this target's styles before checking for transitions; no frame loop or timer.
  void getComputedStyle(island).height;
  check();
}

function snapCompact(): void {
  const revision = ++surfaceRevision;
  desiredExpanded = false;
  expanded = false;
  pointerInside = false;
  keyboardNavigation = false;
  rangeInteraction = undefined;
  focusAfterExpansion = undefined;
  focusAfterCollapse = false;
  clearTimeout(collapseTimer);
  finishMotion?.();
  const focused = document.activeElement;
  if (focused instanceof HTMLElement && island.contains(focused)) focused.blur();
  island.classList.add('native-collapsed');
  island.dataset.expanded = 'false';
  compact.setAttribute('aria-expanded', 'false');
  compact.inert = false;
  panel.inert = true;
  closeMenu();
  setSettings(false, false);
  applyAppearance(persistedAppearance);
  void requestRegion('compact', revision).catch(() => showError('No se pudo ajustar la zona de la isla.'));
}

async function setExpanded(value: boolean): Promise<void> {
  clearTimeout(collapseTimer);
  if (!ready || desiredExpanded === value) return;
  desiredExpanded = value;
  if (value) focusAfterCollapse = false;
  const revision = ++surfaceRevision;
  finishMotion?.();
  if (!value) {
    focusAfterExpansion = undefined;
    closeMenu();
  }
  try {
    if (!value) {
      // A committed slider value must reach native storage/region before compacting.
      await appearanceWrites;
      if (disposed || revision !== surfaceRevision) return;
      applyAppearance(persistedAppearance);
    }
    const accepted = await requestRegion('transition', revision);
    if (disposed || revision !== surfaceRevision || accepted === null) return;
    if (!accepted) {
      snapCompact();
      return;
    }
    if (!reducedMotion.matches) {
      // Region acknowledgment is not a WebView paint acknowledgment. Let the newly
      // exposed canvas commit before moving the surface, including its first reveal.
      const { promise, resolve } = Promise.withResolvers<void>();
      requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
      await promise;
      if (disposed || revision !== surfaceRevision) return;
    }
    // Native clipping now contains both endpoints, so visual motion cannot be cut off.
    island.classList.remove('native-collapsed');
    expanded = value;
    island.dataset.expanded = String(value);
    compact.setAttribute('aria-expanded', String(value));
    compact.inert = value;
    panel.inert = !value;
    if (!value && focusAfterCollapse) focusCompact();
    if (value && focusAfterExpansion) {
      focusAfterExpansion.focus({ preventScroll: true });
      focusAfterExpansion = undefined;
    }
    waitForSurfaceMotion(revision, () => void settleSurface(value, revision));
  } catch {
    if (disposed || revision !== surfaceRevision) return;
    desiredExpanded = expanded;
    focusAfterCollapse = false;
    showError('No se pudo ajustar la zona de la isla. Inténtalo de nuevo.');
  }
}

async function settleSurface(value: boolean, revision: number): Promise<void> {
  if (disposed || revision !== surfaceRevision) return;
  try {
    const settled = await requestRegion(value ? 'expanded' : 'compact', revision);
    if (disposed || revision !== surfaceRevision || settled === null) return;
    if (!settled) snapCompact();
    else if (!value) setSettings(false, false);
  } catch {
    if (!disposed && revision === surfaceRevision) showError('No se pudo ajustar la zona de la isla. Inténtalo de nuevo.');
  }
}

reducedMotion.addEventListener('change', () => {
  if (reducedMotion.matches) finishMotion?.();
});

function scheduleCollapse(): void {
  clearTimeout(collapseTimer);
  collapseTimer = setTimeout(() => {
    if (!pointerInside && rangeInteraction === undefined
      && !(keyboardNavigation && island.contains(document.activeElement))) void setExpanded(false);
  }, 140);
}

island.addEventListener('pointerenter', () => {
  pointerInside = true;
  clearTimeout(collapseTimer);
  void setExpanded(true);
});
island.addEventListener('pointerleave', () => {
  pointerInside = false;
  scheduleCollapse();
});
island.addEventListener('focusin', (event) => {
  clearTimeout(collapseTimer);
  if (ignoreFocus) return;
  if (event.target === compact && keyboardNavigation) focusAfterExpansion = menuButton;
  void setExpanded(true);
  if (expanded && focusAfterExpansion) {
    focusAfterExpansion.focus({ preventScroll: true });
    focusAfterExpansion = undefined;
  }
});
island.addEventListener('focusout', scheduleCollapse);
compact.addEventListener('click', () => {
  focusAfterExpansion = menuButton;
  void setExpanded(true);
  if (expanded) {
    menuButton.focus({ preventScroll: true });
    focusAfterExpansion = undefined;
  }
});
window.addEventListener('keydown', (event) => {
  if (event.key === 'Tab' || event.target === widthInput || event.target === heightInput) keyboardNavigation = true;
  if (event.key !== 'Escape') return;
  event.preventDefault();
  if (!menu.hidden) {
    closeMenu();
    menuButton.focus({ preventScroll: true });
    return;
  }
  if (!settings.hidden) {
    setSettings(false);
    return;
  }
  focusAfterCollapse = true;
  void setExpanded(false);
  if (!expanded) focusCompact();
});
menuButton.addEventListener('click', () => {
  menu.hidden = !menu.hidden;
  menuButton.setAttribute('aria-expanded', String(!menu.hidden));
  if (!menu.hidden) sizeButton.focus({ preventScroll: true });
});
island.addEventListener('contextmenu', (event) => {
  event.preventDefault();
  focusAfterExpansion = sizeButton;
  void setExpanded(true);
  menu.hidden = false;
  menuButton.setAttribute('aria-expanded', 'true');
  if (expanded) {
    sizeButton.focus({ preventScroll: true });
    focusAfterExpansion = undefined;
  }
});
menu.addEventListener('keydown', (event) => {
  if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return;
  event.preventDefault();
  const items = [sizeButton, element<HTMLButtonElement>('.quit-button')];
  const index = items.indexOf(document.activeElement as HTMLButtonElement);
  const nextIndex = event.key === 'Home' ? 0 : event.key === 'End' ? items.length - 1
    : (index + (event.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length;
  items[nextIndex].focus({ preventScroll: true });
});
document.addEventListener('pointerdown', (event) => {
  keyboardNavigation = false;
  if (!(event.target instanceof Node) || !element('.menu-anchor').contains(event.target)) closeMenu();
});

function updateClock(): void {
  const now = new Date();
  const time = timeFormat.format(now);
  const timestamp = now.toISOString();
  for (const clock of clocks) {
    clock.textContent = time;
    clock.dateTime = timestamp;
  }
  compact.setAttribute('aria-label', `Abrir Wild Island. ${time}`);
  date.textContent = dateFormat.format(now);
  date.dateTime = `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, '0')}-${String(now.getDate()).padStart(2, '0')}`;
  date.title = new Intl.DateTimeFormat('es-ES', { dateStyle: 'full' }).format(now);
  clearTimeout(clockTimer);
  clockTimer = setTimeout(updateClock, 60_000 - (Date.now() % 60_000) + 30);
}
document.addEventListener('visibilitychange', () => {
  if (!document.hidden) updateClock();
});
window.addEventListener('focus', updateClock);


function render(): void {
  const power = snapshot.battery;
  battery.hidden = !power;
  element('.footer-mark').hidden = Boolean(power);
  if (power) {
    const percent = Math.max(0, Math.min(100, Math.round(power.percent)));
    battery.innerHTML = `${icon(power.charging ? 'charging' : 'battery')}<span>${percent}%</span>`;
    battery.setAttribute('aria-label', `Batería al ${percent} por ciento${power.charging ? ', cargando' : ''}`);
    battery.title = power.charging ? 'Cargando' : 'Batería';
    battery.classList.toggle('low', percent <= 20 && !power.charging);
    battery.style.setProperty('--battery-level', String(percent / 100));
  }
}

element<HTMLButtonElement>('.quit-button').addEventListener('click', async () => {
  closeMenu();
  if (!native) {
    showError('La vista previa no puede cerrar la aplicación de Windows.');
    return;
  }
  try {
    await invoke('quit');
  } catch {
    showError('No se pudo cerrar Wild Island. Inténtalo de nuevo.');
  }
});

async function connect(): Promise<void> {
  if (!native) return;
  let revision = 0;
  let errorRevision = 0;
  try {
    unlisten = await listen<Snapshot>('snapshot', (event) => {
      if (disposed) return;
      revision += 1;
      snapshot = event.payload;
      render();
    });
    unlistenErrors = await listen<string>('backend-error', (event) => {
      if (disposed) return;
      errorRevision += 1;
      showError(event.payload);
    });
    unlistenCollapse = await listen('island-collapsed', () => {
      if (disposed) return;
      snapCompact();
    });
    if (disposed) {
      unlisten();
      unlistenErrors();
      unlistenCollapse();
      return;
    }
    const beforeFetch = revision;
    const beforeErrorFetch = errorRevision;
    const [initial, initialError] = await Promise.all([
      invoke<Snapshot>('get_snapshot'),
      invoke<string | null>('get_backend_error'),
    ]);
    if (disposed) return;
    // Events emitted during a fetch are newer than its potentially stale result.
    if (revision === beforeFetch) snapshot = initial;
    if (errorRevision === beforeErrorFetch && initialError) showError(initialError);
    render();
  } catch {
    if (disposed) return;
    showError('No se pudo leer el estado de Windows.');
  }
}
window.addEventListener('pagehide', () => {
  disposed = true;
  unlisten?.();
  unlistenErrors?.();
  unlistenCollapse?.();
  clearTimeout(clockTimer);
  clearTimeout(collapseTimer);
  finishMotion?.();
}, { once: true });

updateClock();
render();
void connect();
void initializeAppearance();
