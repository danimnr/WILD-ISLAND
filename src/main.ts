import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow';
import '@fontsource-variable/nunito';
import '@fontsource-variable/inter';
import '@fontsource-variable/jetbrains-mono';
import './style.css';
import './ui.css';
import { type Appearance, defaultAppearance, fonts, hex, isFontId } from './appearance';
import { formatLongDate, formatShortDate, formatTime, untilNextMinute } from './format';
import { setMotionSpeed } from './motion';
import { getPref, hydratePrefs, onPrefError, prefs, setPref } from './prefs';
import { createSettings, type Settings } from './shell/settings';
import { createTabs, type TabManager } from './shell/tabs';
import strip from './strip';
import { modules } from './tabs';
import home from './tabs/home';
import type { Snapshot, TabContext, TabModule } from './tabs/types';

type SurfaceMode = 'compact' | 'transition' | 'expanded' | 'hidden' | 'strip';
type BlurBounds = { width: number; height: number; radius: number };

const previewStorageKey = 'wild-island-preview-appearance';
const icons = {
  more: '<circle class="filled" cx="5" cy="12" r="1.5"/><circle class="filled" cx="12" cy="12" r="1.5"/><circle class="filled" cx="19" cy="12" r="1.5"/>',
  exit: '<path d="M9 4H5v16h4m6-12 4 4-4 4m-6-4h10"/>',
  collapse: '<path d="m6 15 6-6 6 6"/>',
  settings: '<path d="m10 3-.6 2.2-2 .9-2-.7-2 3.4 1.6 1.6v2.3L3.4 14l2 3.5 2-.6 2 .9.6 2.2h4l.6-2.2 2-.9 2 .6 2-3.5-1.6-1.3v-2.3l1.6-1.6-2-3.4-2 .7-2-.9L14 3z"/><circle cx="12" cy="11.5" r="3"/>',
};
function icon(inner: string, extraClass = ''): string {
  return `<svg class="icon ${extraClass}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${inner}</svg>`;
}

const app = document.querySelector<HTMLElement>('#app')!;
app.innerHTML = `
  <section class="island" aria-label="Wild Island" data-expanded="false" data-hidden="false" data-strip="false" data-settings="false">
    <div class="surface-backdrop" aria-hidden="true"></div>
    <div class="content-clip">
      <button class="compact" type="button" aria-label="Abrir Wild Island" aria-expanded="false" aria-controls="expanded-panel">
        <span class="compact-line"><time class="compact-clock">--:--</time><time class="compact-date" hidden></time></span>
      </button>
      <div class="strip-host" inert></div>
      <div class="expanded" id="expanded-panel" inert>
        <header class="header">
          <nav class="tab-nav" aria-label="Secciones"></nav>
          <div class="status-chips"></div>
          <button class="icon-button collapse-button" type="button" aria-label="Plegar isla" title="Plegar isla" hidden>${icon(icons.collapse)}</button>
          <div class="menu-anchor">
            <button class="icon-button menu-button" type="button" aria-label="Opciones de Wild Island" aria-expanded="false" aria-controls="island-menu">${icon(icons.more)}</button>
            <div class="menu" id="island-menu" data-open="false" inert>
              <button class="settings-button menu-item" type="button">${icon(icons.settings)}<span>Ajustes</span></button>
              <button class="quit-button menu-item" type="button">${icon(icons.exit)}<span>Salir de Wild Island</span></button>
            </div>
          </div>
        </header>
        <div class="tab-panels"></div>
        <section class="settings" aria-labelledby="ajustes-titulo" inert>
          <h2 class="sr-only" id="ajustes-titulo">Ajustes de Wild Island</h2>
        </section>
        <p class="notice" role="status" aria-live="polite" aria-atomic="true" data-show="false"></p>
      </div>
    </div>
  </section>
  <div class="hotzone" aria-hidden="true"></div>
  <div class="startup-error" role="alert" hidden>
    <span>No se pudieron cargar los ajustes.</span>
    <button class="retry-appearance" type="button">Reintentar</button>
  </div>
`;

function element<T extends HTMLElement = HTMLElement>(selector: string): T {
  return app.querySelector<T>(selector)!;
}
const island = element('.island');
const compact = element<HTMLButtonElement>('.compact');
const compactClock = element<HTMLTimeElement>('.compact-clock');
const compactDate = element<HTMLTimeElement>('.compact-date');
const stripHost = element('.strip-host');
const panel = element('.expanded');
const panels = element('.tab-panels');
const menu = element('.menu');
const menuButton = element<HTMLButtonElement>('.menu-button');
const settingsButton = element<HTMLButtonElement>('.settings-button');
const collapseButton = element<HTMLButtonElement>('.collapse-button');
const quitButton = element<HTMLButtonElement>('.quit-button');
const notice = element('.notice');
const hotzone = element('.hotzone');
const settingsRoot = element('.settings');
const startupError = element('.startup-error');
const native = isTauri();
const eventTarget = native ? { target: getCurrentWebviewWindow().label } : undefined;
const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)');

let snapshot: Snapshot = { media: null, battery: null };
const snapshotListeners = new Set<(value: Snapshot) => void>();
let ready = false;
let expanded = false;
let desiredExpanded = false;
let pointerInside = false;
let collapseTimer: number | undefined;
let openTimer: number | undefined;
let hideTimer: number | undefined;
let alertTimer: number | undefined;
let clockTimer: number | undefined;
let disposed = false;
let ignoreFocus = false;
let keyboardNavigation = false;
let appearance: Appearance = { ...defaultAppearance };
let windowContext: { monitor_id: string; monitor_name: string } | null = null;
let persistedAppearance: Appearance = { ...defaultAppearance };
let appearanceRevision = 0;
let appearanceCommitRevision = 0;
let appearanceWrites: Promise<void> = Promise.resolve();
let surfaceRevision = 0;
let regionRequests: Promise<void> = Promise.resolve();
let finishMotion: (() => void) | undefined;
let focusAfterExpansion: HTMLElement | undefined;
let focusAfterCollapse = false;
let rangeInteraction: number | undefined;
let popupInteraction: HTMLElement | undefined;
let popupLostFocus = false;
let motionRevision: number | undefined;
let blurFrame: number | undefined;
let blurSamplingRevision: number | undefined;
let latestBlurBounds: { bounds: BlurBounds; revision: number } | undefined;
let blurBoundsRequest: Promise<void> | undefined;
let hiddenMode = false;
let stripActive = false;
let stripController: { show(): void; hide(): void } | undefined;
let settingsOpen = false;
const holds = new Set<string>();
const unlisteners: UnlistenFn[] = [];

const motionOff = (): boolean => reducedMotion.matches || prefs.speed() === 0;
const autoHideOn = (): boolean => persistedAppearance.auto_hide && !stripActive;
const opensOnHover = (): boolean => persistedAppearance.activation === 'hover';

let noticeTimer: number | undefined;
function showError(message: string): void {
  clearTimeout(noticeTimer);
  if (message) notice.textContent = message;
  notice.dataset.show = String(Boolean(message));
  // Errors never linger over the content: they fade out by themselves (or on click).
  if (message) noticeTimer = window.setTimeout(() => showError(''), 7000);
}
notice.addEventListener('click', () => showError(''));
onPrefError(showError);

// The HWND stays 600 × 320; blur alone follows the moving silhouette.
function requestRegion(mode: SurfaceMode, revision: number): Promise<boolean | null> {
  const request = regionRequests.then(async () => {
    // Drain geometry before changing modes, so an older frame cannot undo settlement.
    await blurBoundsRequest;
    if (disposed || revision !== surfaceRevision) return null;
    return native ? invoke<boolean>('set_surface_mode', { mode }) : true;
  });
  regionRequests = request.then(() => undefined, () => undefined);
  return request;
}

// ---- Menu ------------------------------------------------------------------------------
const menuIsOpen = (): boolean => menu.dataset.open === 'true';
function setMenu(open: boolean): void {
  menu.dataset.open = String(open);
  menu.inert = !open;
  menuButton.setAttribute('aria-expanded', String(open));
}
const closeMenu = (): void => setMenu(false);

function focusCompact(): void {
  focusAfterCollapse = false;
  ignoreFocus = true;
  compact.focus({ preventScroll: true });
  ignoreFocus = false;
}

// ---- Theme -----------------------------------------------------------------------------
function applyTheme(value: Appearance): void {
  const red = (value.color >> 16) & 255;
  const green = (value.color >> 8) & 255;
  const blue = value.color & 255;
  const channels = [red, green, blue].map((channel) => {
    const linear = channel / 255;
    return linear <= .04045 ? linear / 12.92 : ((linear + .055) / 1.055) ** 2.4;
  });
  const luminance = channels[0] * .2126 + channels[1] * .7152 + channels[2] * .0722;
  const light = luminance > .179;
  const foreground = light ? '#000' : (value.color === 0 ? '#f5f5f7' : '#fff');
  // Only an acknowledged setting changes the native glass presentation.
  const blur = persistedAppearance.blur;
  const customAccent = prefs.accent();
  island.dataset.blur = String(blur);
  island.style.colorScheme = light ? 'light' : 'dark';
  island.style.setProperty('--surface', `rgb(${red} ${green} ${blue} / ${blur ? .65 : 1})`);
  island.style.setProperty('--solid-surface', hex(value.color));
  island.style.setProperty('--foreground', foreground);
  island.style.setProperty('--muted', luminance < .07 ? '#aaaeb8' : luminance > .45 ? '#4b4e56' : foreground);
  island.style.setProperty('--border', light ? '#00000024' : '#ffffff24');
  island.style.setProperty('--subtle-border', light ? '#00000012' : '#ffffff12');
  island.style.setProperty('--hover', light ? '#0000000c' : '#ffffff12');
  island.style.setProperty('--control-surface', light ? '#00000008' : '#ffffff0c');
  island.style.setProperty('--accent', customAccent !== 'auto' ? customAccent : light ? '#163b27' : luminance < .07 ? '#b6e4bc' : '#fff');
  island.style.setProperty('--error', light ? '#5d2500' : '#ffe0b6');
  island.style.setProperty('--island-font', fonts.find((font) => font.id === value.font)?.family ?? fonts[0].family);
  island.style.setProperty('--compact-width', `${value.width}px`);
  island.style.setProperty('--compact-height', `${value.height}px`);
  hotzone.style.setProperty('--compact-width', `${value.width}px`);
}

function applyAppearance(value: Appearance): void {
  appearance = { ...value };
  applyTheme(value);
  collapseButton.hidden = persistedAppearance.activation !== 'click';
  clearTimeout(openTimer);
  if (!opensOnHover()) clearTimeout(collapseTimer);
  settings?.sync();
  syncBlurSampling();
}

function applyPrefs(): void {
  setMotionSpeed(prefs.speed());
  document.documentElement.dataset.motion = motionOff() ? 'off' : 'on';
  applyTheme(appearance);
  updateClock();
  settings?.sync();
}
reducedMotion.addEventListener('change', () => {
  document.documentElement.dataset.motion = motionOff() ? 'off' : 'on';
  if (reducedMotion.matches) finishMotion?.();
});

function previewAppearance(): Appearance {
  try {
    const stored: unknown = JSON.parse(localStorage.getItem(previewStorageKey) ?? 'null');
    if (stored && typeof stored === 'object') {
      const fields = stored as Record<string, unknown>;
      const integer = (key: string, min: number, max: number, fallback: number): number =>
        typeof fields[key] === 'number' && Number.isInteger(fields[key]) && (fields[key] as number) >= min && (fields[key] as number) <= max
          ? fields[key] as number : fallback;
      return {
        width: integer('width', 280, 560, defaultAppearance.width),
        height: integer('height', 32, 64, defaultAppearance.height),
        color: integer('color', 0, 0xffffff, defaultAppearance.color),
        blur: typeof fields.blur === 'boolean' ? fields.blur : defaultAppearance.blur,
        font: isFontId(fields.font) ? fields.font : defaultAppearance.font,
        auto_hide: typeof fields.auto_hide === 'boolean' ? fields.auto_hide : defaultAppearance.auto_hide,
        fullscreen: fields.fullscreen === 'strip' ? 'strip' : 'hide',
        activation: fields.activation === 'click' ? 'click' : 'hover',
      };
    }
  } catch { /* preview storage unavailable */ }
  return { ...defaultAppearance };
}

// ---- Interaction primitives -------------------------------------------------------------
function beginPopupInteraction(input: HTMLElement): void {
  popupInteraction = input;
  popupLostFocus = false;
  clearTimeout(collapseTimer);
}

function endPopupInteraction(collapse = true): void {
  popupInteraction = undefined;
  popupLostFocus = false;
  if (collapse && !pointerInside) scheduleCollapse();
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

// ---- Settings ---------------------------------------------------------------------------
let settings: Settings | undefined;
let tabs: TabManager;

function saveAppearance(): void {
  const value = { ...appearance };
  const revision = ++appearanceRevision;
  const commitRevision = ++appearanceCommitRevision;
  const message = settings!.message;
  message.classList.remove('is-error');
  message.textContent = native ? 'Guardando…' : 'Guardando vista previa…';
  appearanceWrites = appearanceWrites.then(async () => {
    if (disposed || commitRevision !== appearanceCommitRevision) return;
    try {
      const saved = native
        ? await invoke<Appearance>('set_appearance', { appearance: value })
        : (localStorage.setItem(previewStorageKey, JSON.stringify(value)), value);
      if (disposed) return;
      persistedAppearance = { ...saved };
      // Preserve newer uncommitted previews, but always reflect native blur acknowledgment.
      applyAppearance(revision === appearanceRevision ? saved : appearance);
      if (revision !== appearanceRevision) return;
      message.textContent = native ? 'Guardado' : 'Vista previa · guardado en este navegador';
    } catch {
      if (disposed || commitRevision !== appearanceCommitRevision) return;
      applyAppearance(revision === appearanceRevision ? persistedAppearance : { ...appearance, blur: persistedAppearance.blur });
      message.classList.add('is-error');
      message.textContent = 'No se pudieron guardar los ajustes';
    }
  });
}

function setSettings(value: boolean, moveFocus = true): void {
  if (settingsOpen === value) {
    closeMenu();
    return;
  }
  settingsOpen = value;
  island.dataset.settings = String(value);
  settingsRoot.inert = !value;
  panels.inert = value;
  closeMenu();
  if (!value) endPopupInteraction(false);
  else settings!.selectPage(settings!.currentPage(), false, false);
  if (moveFocus) (value ? settings!.tabButton(settings!.currentPage()) : menuButton).focus({ preventScroll: true });
}

// ---- Motion helpers ---------------------------------------------------------------------
function surfaceIsMoving(): boolean {
  return island.getAnimations().some((animation) =>
    animation instanceof CSSTransition
    && ['width', 'height', 'transform'].includes(animation.transitionProperty)
    && animation.playState === 'running');
}

function stopBlurSampling(): void {
  if (blurFrame !== undefined) cancelAnimationFrame(blurFrame);
  blurFrame = undefined;
  blurSamplingRevision = undefined;
  latestBlurBounds = undefined;
}

function flushBlurBounds(): void {
  if (blurBoundsRequest || !latestBlurBounds) return;
  const sample = latestBlurBounds;
  latestBlurBounds = undefined;
  if (disposed || sample.revision !== surfaceRevision || sample.revision !== blurSamplingRevision
    || !persistedAppearance.blur || motionOff()) return;
  const request: Promise<void> = invoke<boolean>('set_blur_bounds', { bounds: sample.bounds })
    .then((accepted) => {
      if (!accepted && sample.revision === blurSamplingRevision) stopBlurSampling();
    })
    .catch(() => {
      if (disposed || sample.revision !== blurSamplingRevision) return;
      stopBlurSampling();
      showError('No se pudo ajustar el contorno del desenfoque.');
    })
    .finally(() => {
      if (blurBoundsRequest === request) blurBoundsRequest = undefined;
      // One in flight, one replaceable sample: never queue a backlog of animation frames.
      flushBlurBounds();
    });
  blurBoundsRequest = request;
}

function sampleBlurBounds(): void {
  blurFrame = undefined;
  const revision = blurSamplingRevision;
  if (disposed || revision === undefined || revision !== surfaceRevision || !persistedAppearance.blur || motionOff()) {
    stopBlurSampling();
    return;
  }
  if (!surfaceIsMoving()) {
    stopBlurSampling();
    finishMotion?.();
    return;
  }
  const bounds = island.getBoundingClientRect();
  const radius = Number.parseFloat(getComputedStyle(island).borderBottomLeftRadius);
  latestBlurBounds = {
    revision,
    bounds: {
      width: Math.min(560, Math.max(280, bounds.width)),
      // The silhouette is anchored to the top edge: while the island slides in/out the
      // visible height is its bottom edge, not its own height.
      height: Math.min(280, Math.max(4, bounds.bottom)),
      radius: Math.min(32, Math.max(0, radius)),
    },
  };
  flushBlurBounds();
  blurFrame = requestAnimationFrame(sampleBlurBounds);
}

function syncBlurSampling(): void {
  if (!native || disposed || !persistedAppearance.blur || motionOff() || motionRevision === undefined) {
    stopBlurSampling();
    return;
  }
  if (blurSamplingRevision === motionRevision) return;
  stopBlurSampling();
  blurSamplingRevision = motionRevision;
  sampleBlurBounds();
}

function waitForSurfaceMotion(revision: number, onFinish: () => void): void {
  let finished = false;
  motionRevision = revision;
  const finish = (): void => {
    if (finished) return;
    finished = true;
    if (motionRevision === revision) {
      motionRevision = undefined;
      stopBlurSampling();
    }
    island.removeEventListener('transitionend', check);
    island.removeEventListener('transitioncancel', check);
    if (finishMotion === finish) finishMotion = undefined;
    onFinish();
  };
  const check = (): void => {
    if (revision !== surfaceRevision || motionOff() || !surfaceIsMoving()) finish();
    else syncBlurSampling();
  };
  finishMotion = finish;
  island.addEventListener('transitionend', check);
  island.addEventListener('transitioncancel', check);
  // Flush this target before checking transitions; blur OFF needs no animation-frame loop.
  void getComputedStyle(island).height;
  void getComputedStyle(island).transform;
  check();
}

function delay(time: number): Promise<void> {
  const { promise, resolve } = Promise.withResolvers<void>();
  setTimeout(resolve, time);
  return promise;
}

const paintBarrier = (): Promise<void> => {
  const { promise, resolve } = Promise.withResolvers<void>();
  requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
  return promise;
};

// ---- Island state machine ---------------------------------------------------------------
function setHiddenAttribute(value: boolean): void {
  island.dataset.hidden = String(value);
  hotzone.dataset.active = String(value && hiddenMode);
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
  holds.clear();
  clearTimeout(collapseTimer);
  clearTimeout(openTimer);
  clearTimeout(hideTimer);
  finishMotion?.();
  const focused = document.activeElement;
  if (focused instanceof HTMLElement && island.contains(focused)) focused.blur();
  island.classList.add('native-collapsed');
  island.dataset.expanded = 'false';
  island.dataset.strip = 'false';
  stripHost.inert = true;
  stripController?.hide();
  stripActive = false;
  compact.setAttribute('aria-expanded', 'false');
  compact.inert = false;
  panel.inert = true;
  tabs.setVisible(false);
  closeMenu();
  setSettings(false, false);
  applyAppearance(persistedAppearance);
  const hide = persistedAppearance.auto_hide;
  hiddenMode = hide;
  setHiddenAttribute(hide);
  void requestRegion(hide ? 'hidden' : 'compact', revision).catch(() => showError('No se pudo ajustar la zona de la isla.'));
}

async function setExpanded(value: boolean): Promise<void> {
  clearTimeout(collapseTimer);
  if (!ready || stripActive || desiredExpanded === value) return;
  desiredExpanded = value;
  if (value) {
    focusAfterCollapse = false;
    clearTimeout(hideTimer);
  }
  const revision = ++surfaceRevision;
  finishMotion?.();
  if (!value) {
    focusAfterExpansion = undefined;
    closeMenu();
  }
  try {
    if (!value) {
      // Committed settings must reach native storage/region before compacting.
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
    // Region acknowledgment is not a WebView paint acknowledgment. Let the newly
    // exposed canvas commit before moving the surface, including its first reveal.
    if (!motionOff()) {
      await paintBarrier();
      if (disposed || revision !== surfaceRevision) return;
    }
    // Native transition mode is ready; glass bounds follow only actual surface motion.
    island.classList.remove('native-collapsed');
    expanded = value;
    if (value) {
      hiddenMode = false;
      setHiddenAttribute(false);
    }
    island.dataset.expanded = String(value);
    compact.setAttribute('aria-expanded', String(value));
    compact.inert = value;
    panel.inert = !value;
    tabs.setVisible(value);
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
    if (!settled) {
      snapCompact();
    } else if (!value) {
      setSettings(false, false);
      if (prefs.startTab() === 'home') tabs.select('home', false);
      scheduleHide();
    }
  } catch {
    if (!disposed && revision === surfaceRevision) showError('No se pudo ajustar la zona de la isla. Inténtalo de nuevo.');
  }
}

async function revealCompact(): Promise<void> {
  if (!ready || !hiddenMode || stripActive || desiredExpanded) return;
  const revision = ++surfaceRevision;
  finishMotion?.();
  try {
    const accepted = await requestRegion('transition', revision);
    if (disposed || revision !== surfaceRevision || !accepted) return;
    if (!motionOff()) await paintBarrier();
    if (disposed || revision !== surfaceRevision) return;
    island.classList.remove('native-collapsed');
    hiddenMode = false;
    setHiddenAttribute(false);
    waitForSurfaceMotion(revision, () => void settleSurface(false, revision));
  } catch {
    if (!disposed && revision === surfaceRevision) showError('No se pudo revelar la isla.');
  }
}

function scheduleCollapse(): void {
  clearTimeout(collapseTimer);
  if (!opensOnHover()) return;
  collapseTimer = window.setTimeout(() => {
    if (!pointerInside && rangeInteraction === undefined && popupInteraction === undefined && holds.size === 0
      && !(keyboardNavigation && island.contains(document.activeElement))) void setExpanded(false);
  }, prefs.closeDelay());
}

function scheduleHide(): void {
  clearTimeout(hideTimer);
  if (!autoHideOn() || hiddenMode) return;
  hideTimer = window.setTimeout(() => void hideIsland(), prefs.hideDelay());
}

async function hideIsland(): Promise<void> {
  if (!ready || !autoHideOn() || hiddenMode || desiredExpanded || expanded || pointerInside
    || rangeInteraction !== undefined || popupInteraction !== undefined || holds.size > 0) return;
  const revision = ++surfaceRevision;
  try {
    // Glass follows the slide through the transition region; the hot zone comes last.
    const accepted = await requestRegion('transition', revision);
    if (disposed || revision !== surfaceRevision || accepted === null) return;
    if (!accepted) {
      snapCompact();
      return;
    }
    if (!motionOff()) {
      await paintBarrier();
      if (disposed || revision !== surfaceRevision) return;
    }
    island.classList.remove('native-collapsed');
    setHiddenAttribute(true);
    waitForSurfaceMotion(revision, () => {
      void requestRegion('hidden', revision).then((hidden) => {
        if (hidden && revision === surfaceRevision) {
          hiddenMode = true;
          setHiddenAttribute(true);
        }
      }).catch(() => showError('No se pudo ocultar la isla.'));
    });
  } catch {
    if (!disposed && revision === surfaceRevision) showError('No se pudo ocultar la isla.');
  }
}

function holdOpen(key: string, on: boolean): void {
  if (on) {
    holds.add(key);
    clearTimeout(collapseTimer);
  } else {
    holds.delete(key);
    if (holds.size === 0 && !pointerInside && expanded) scheduleCollapse();
  }
}

function expandFor(tabId?: string): void {
  if (!ready || stripActive) return;
  if (tabId) tabs.select(tabId);
  void setExpanded(true);
  holdOpen('alert', true);
  clearTimeout(alertTimer);
  alertTimer = window.setTimeout(() => holdOpen('alert', false), 6000);
}

// ---- Fullscreen strip -------------------------------------------------------------------
async function setStrip(active: boolean): Promise<void> {
  if (!ready || active === stripActive) return;
  if (!active) {
    // The native side already restored the capsule region; glide back to the resting state.
    stripActive = false;
    const revision = ++surfaceRevision;
    stripController?.hide();
    stripHost.inert = true;
    island.dataset.strip = 'false';
    waitForSurfaceMotion(revision, () => {
      const hide = persistedAppearance.auto_hide;
      if (revision !== surfaceRevision) return;
      void requestRegion(hide ? 'transition' : 'compact', revision).then(() => {
        if (hide) scheduleHide();
      });
    });
    return;
  }
  stripActive = true;
  const revision = ++surfaceRevision;
  clearTimeout(hideTimer);
  clearTimeout(collapseTimer);
  finishMotion?.();
  desiredExpanded = false;
  expanded = false;
  holds.clear();
  closeMenu();
  setSettings(false, false);
  tabs.setVisible(false);
  island.dataset.expanded = 'false';
  compact.inert = true;
  panel.inert = true;
  hiddenMode = false;
  setHiddenAttribute(false);
  try {
    const accepted = await requestRegion('transition', revision);
    if (disposed || revision !== surfaceRevision || !accepted) return;
    if (!motionOff()) {
      await paintBarrier();
      if (disposed || revision !== surfaceRevision) return;
    }
    island.classList.remove('native-collapsed');
    island.dataset.strip = 'true';
    stripHost.inert = false;
    stripController?.show();
    waitForSurfaceMotion(revision, () => void requestRegion('strip', revision).catch(() => showError('No se pudo ajustar la tira de estado.')));
  } catch {
    if (!disposed && revision === surfaceRevision) showError('No se pudo mostrar la tira de estado.');
  }
}

// ---- Events -----------------------------------------------------------------------------
window.addEventListener('blur', () => {
  if (popupInteraction) popupLostFocus = true;
});
window.addEventListener('keyup', (event) => {
  if (popupInteraction && (event.key === 'Escape' || event.key === 'Enter')) endPopupInteraction();
});
document.addEventListener('pointermove', (event) => {
  if (!popupInteraction || event.buttons !== 0) return;
  // Native choosers consume their own movement. A real WebView move means the
  // popup has returned control, including cancellation with no change event.
  const bounds = island.getBoundingClientRect();
  pointerInside = event.clientX >= bounds.left && event.clientX <= bounds.right
    && event.clientY >= bounds.top && event.clientY <= bounds.bottom;
  endPopupInteraction();
});

function pointerEntered(): void {
  pointerInside = true;
  clearTimeout(collapseTimer);
  clearTimeout(hideTimer);
  clearTimeout(openTimer);
  if (!opensOnHover()) {
    if (hiddenMode) void revealCompact();
    return;
  }
  const delay = prefs.openDelay();
  if (delay === 0 || expanded) void setExpanded(true);
  else openTimer = window.setTimeout(() => { if (pointerInside) void setExpanded(true); }, delay);
}
function pointerLeft(): void {
  pointerInside = false;
  clearTimeout(openTimer);
  scheduleCollapse();
  if (!expanded && !desiredExpanded) scheduleHide();
}
island.addEventListener('pointerenter', pointerEntered);
island.addEventListener('pointerleave', pointerLeft);
hotzone.addEventListener('pointerenter', pointerEntered);
hotzone.addEventListener('pointerleave', pointerLeft);
hotzone.addEventListener('click', () => void setExpanded(true));
collapseButton.addEventListener('click', () => {
  holds.clear();
  focusAfterCollapse = true;
  void setExpanded(false);
});
island.addEventListener('focusin', (event) => {
  clearTimeout(collapseTimer);
  if (ignoreFocus) return;
  if (!opensOnHover() && !keyboardNavigation && !expanded) return;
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
  const target = event.target;
  if (event.key === 'Tab' || target instanceof HTMLInputElement
    || (target instanceof HTMLElement && target.matches('.settings-tab, .tab-button'))) keyboardNavigation = true;
  if (event.key !== 'Escape') return;
  if (target instanceof HTMLInputElement && target.type === 'text') return;
  event.preventDefault();
  if (popupInteraction) {
    endPopupInteraction();
    return;
  }
  if (menuIsOpen()) {
    closeMenu();
    menuButton.focus({ preventScroll: true });
    return;
  }
  if (settingsOpen) {
    setSettings(false);
    return;
  }
  holds.clear();
  focusAfterCollapse = true;
  void setExpanded(false);
  if (!expanded) focusCompact();
});
menuButton.addEventListener('click', () => {
  setMenu(!menuIsOpen());
  if (menuIsOpen()) settingsButton.focus({ preventScroll: true });
});
settingsButton.addEventListener('click', () => setSettings(true));
island.addEventListener('contextmenu', (event) => {
  event.preventDefault();
  focusAfterExpansion = settingsButton;
  void setExpanded(true);
  setMenu(true);
  if (expanded) {
    settingsButton.focus({ preventScroll: true });
    focusAfterExpansion = undefined;
  }
});
menu.addEventListener('keydown', (event) => {
  if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return;
  event.preventDefault();
  const items = [settingsButton, quitButton];
  const index = items.indexOf(document.activeElement as HTMLButtonElement);
  const nextIndex = event.key === 'Home' ? 0 : event.key === 'End' ? items.length - 1
    : (index + (event.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length;
  items[nextIndex].focus({ preventScroll: true });
});
document.addEventListener('pointerdown', (event) => {
  keyboardNavigation = false;
  if (popupInteraction && event.target !== popupInteraction) endPopupInteraction();
  if (!(event.target instanceof Node) || !element('.menu-anchor').contains(event.target)) closeMenu();
});
quitButton.addEventListener('click', async () => {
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

// ---- Clock (compact capsule) ------------------------------------------------------------
function updateClock(): void {
  const now = new Date();
  const time = formatTime(now);
  compactClock.textContent = time;
  compactClock.dateTime = now.toISOString();
  const withDate = prefs.compactDate();
  compactDate.hidden = !withDate;
  if (withDate) {
    compactDate.textContent = formatShortDate(now);
    compactDate.title = formatLongDate(now);
  }
  compact.setAttribute('aria-label', `Abrir Wild Island. ${time}`);
  clearTimeout(clockTimer);
  clockTimer = window.setTimeout(updateClock, untilNextMinute());
}
document.addEventListener('visibilitychange', () => {
  if (!document.hidden) updateClock();
});
window.addEventListener('focus', () => {
  updateClock();
  if (popupInteraction && popupLostFocus) endPopupInteraction();
});

// ---- Feature context --------------------------------------------------------------------
const context: TabContext = {
  native,
  invoke: <T = void>(command: string, args?: Record<string, unknown>): Promise<T> =>
    native ? invoke<T>(command, args) : Promise.reject(new Error('Disponible solo en la aplicación de Windows.')),
  listen: async <T>(event: string, handler: (payload: T) => void): Promise<() => void> => {
    if (!native) return () => undefined;
    // An unscoped Tauri listener receives events addressed to other windows too.
    const unlisten = await listen<T>(event, (message) => { if (!disposed) handler(message.payload); }, eventTarget);
    unlisteners.push(unlisten);
    return unlisten;
  },
  icon,
  showError,
  snapshot: () => snapshot,
  onSnapshot: (handler) => {
    snapshotListeners.add(handler);
    return () => snapshotListeners.delete(handler);
  },
  expand: expandFor,
  holdOpen,
  selectTab: (id) => tabs.select(id),
  setBadge: (id, text) => tabs.setBadge(id, text),
  addStatusChip: (chip) => tabs.addChip(chip),
  load: <T>(key: string, fallback: T): T => getPref<T>(`m.${key}`, fallback),
  save: (key, value) => setPref(`m.${key}`, value),
};

function notifySnapshot(): void {
  for (const handler of snapshotListeners) handler(snapshot);
}

// ---- Startup ----------------------------------------------------------------------------
const featureModules: TabModule[] = [home, ...modules];

tabs = createTabs({
  nav: element('.tab-nav'),
  panels,
  chips: element('.status-chips'),
  mount: (module, root) => module.mount?.(root, context),
  onSelect: (id) => setPref('ui.lastTab', id),
});
tabs.register(featureModules);

settings = createSettings(settingsRoot, {
  appearance: () => appearance,
  monitorContext: () => windowContext,
  preview: (patch) => {
    appearanceRevision += 1;
    applyAppearance({ ...appearance, ...patch });
  },
  commit: saveAppearance,
  attachRange: (input) => {
    input.addEventListener('pointerdown', (event) => {
      rangeInteraction = event.pointerId;
      clearTimeout(collapseTimer);
      input.setPointerCapture(event.pointerId);
    });
    input.addEventListener('lostpointercapture', releaseRange);
  },
  attachPopup: (input) => {
    input.addEventListener('change', () => endPopupInteraction());
    input.addEventListener('pointerdown', () => beginPopupInteraction(input));
    input.addEventListener('keydown', (event) => {
      if (['Enter', ' ', 'ArrowDown', 'ArrowUp'].includes(event.key)) beginPopupInteraction(input);
    });
    input.addEventListener('blur', () => endPopupInteraction());
    input.addEventListener('cancel', () => endPopupInteraction());
  },
  modules: () => tabs.all(),
  context,
  tabsChanged: () => tabs.refresh(),
  prefsChanged: applyPrefs,
});
settings.back.addEventListener('click', () => setSettings(false));

async function initializeAppearance(): Promise<void> {
  startupError.hidden = true;
  try {
    const initial = native ? await invoke<Appearance>('get_appearance') : previewAppearance();
    if (disposed) return;
    persistedAppearance = { ...initial };
    applyAppearance(initial);
    const hide = initial.auto_hide;
    hiddenMode = hide;
    setHiddenAttribute(hide);
    // Establish the saved endpoint while startup transitions are disabled.
    void getComputedStyle(island).height;
    if (!native) settings!.message.textContent = 'Vista previa · se guarda solo en este navegador';
    await requestRegion(hide ? 'hidden' : 'compact', surfaceRevision);
    if (disposed) return;
    ready = true;
    app.dataset.ready = 'true';
  } catch {
    if (!disposed) startupError.hidden = false;
  }
}
element<HTMLButtonElement>('.retry-appearance').addEventListener('click', () => void initializeAppearance());

async function connect(): Promise<void> {
  if (!native) return;
  let revision = 0;
  let errorRevision = 0;
  try {
    unlisteners.push(
      await listen<Snapshot>('snapshot', (event) => {
        if (disposed) return;
        revision += 1;
        snapshot = event.payload;
        notifySnapshot();
      }, eventTarget),
      await listen<string>('backend-error', (event) => {
        if (disposed) return;
        errorRevision += 1;
        showError(event.payload);
      }, eventTarget),
      await listen('island-collapsed', () => {
        if (!disposed) snapCompact();
      }, eventTarget),
      await listen<boolean>('island-strip', (event) => {
        if (!disposed) void setStrip(event.payload);
      }, eventTarget),
    );
    const beforeFetch = revision;
    const beforeErrorFetch = errorRevision;
    const [initial, initialError, initialStrip] = await Promise.all([
      invoke<Snapshot>('get_snapshot'),
      invoke<string | null>('get_backend_error'),
      invoke<boolean>('get_strip'),
    ]);
    if (disposed) return;
    // Events emitted during a fetch are newer than its potentially stale result.
    if (revision === beforeFetch) {
      snapshot = initial;
      notifySnapshot();
    }
    if (errorRevision === beforeErrorFetch && initialError) showError(initialError);
    if (initialStrip) {
      while (!ready && !disposed) await delay(50);
      void setStrip(true);
    }
  } catch {
    if (!disposed) showError('No se pudo leer el estado de Windows.');
  }
}

window.addEventListener('pagehide', () => {
  disposed = true;
  settings?.dispose();
  for (const unlisten of unlisteners) unlisten();
  clearTimeout(clockTimer);
  clearTimeout(collapseTimer);
  clearTimeout(hideTimer);
  clearTimeout(openTimer);
  clearTimeout(alertTimer);
  finishMotion?.();
  stopBlurSampling();
  endPopupInteraction(false);
}, { once: true });

async function boot(): Promise<void> {
  try {
    if (native) {
      windowContext = await invoke<{ monitor_id: string; monitor_name: string }>('get_window_context');
      document.title = `Wild Island · ${windowContext.monitor_name}`;
      island.setAttribute('aria-label', `Wild Island · ${windowContext.monitor_name}`);
    }
    await hydratePrefs();
  } catch {
    showError('No se pudieron cargar las preferencias.');
  }
  applyPrefs();
  const lastTab = prefs.lastTab();
  tabs.select(prefs.startTab() === 'last' && tabs.ids().includes(lastTab) ? lastTab : 'home', false);
  stripController = strip.mount(stripHost, context);
  for (const module of featureModules) {
    try { module.start?.(context); } catch (error) { console.error(error); }
  }
  updateClock();
  void connect();
  await initializeAppearance();
}

void boot();

