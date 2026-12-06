// UI preferences: a per-monitor cache hydrated once from native monitor-prefs.json
// (browser preview: localStorage). Writes are debounced per key and saved in order. Values are untrusted JSON:
// every reader validates its own keys.
import { invoke, isTauri } from '@tauri-apps/api/core';

const native = isTauri();
const storageKey = 'wild-island-preview-prefs';
const cache: Record<string, unknown> = {};
const pending = new Map<string, number>();
const listeners = new Set<(key: string) => void>();
const inFlight = new Set<Promise<void>>();
let saveQueue: Promise<void> = Promise.resolve();
let failure: ((message: string) => void) | undefined;

export async function hydratePrefs(): Promise<void> {
  if (native) {
    Object.assign(cache, await invoke<Record<string, unknown>>('get_prefs'));
    return;
  }
  try {
    const stored: unknown = JSON.parse(localStorage.getItem(storageKey) ?? '{}');
    if (stored && typeof stored === 'object') Object.assign(cache, stored);
  } catch { /* preview storage unavailable: defaults apply */ }
}

export function onPrefError(handler: (message: string) => void): void {
  failure = handler;
}

export function getPref<T>(key: string, fallback: T): T {
  return Object.prototype.hasOwnProperty.call(cache, key) ? cache[key] as T : fallback;
}

export function setPref(key: string, value: unknown): void {
  if (value === undefined || value === null) delete cache[key];
  else cache[key] = value;
  for (const listener of listeners) listener(key);
  clearTimeout(pending.get(key));
  pending.set(key, window.setTimeout(() => {
    pending.delete(key);
    void persistKey(key).catch(() => undefined);
  }, 350));
}

function persistKey(key: string): Promise<void> {
  const value = cache[key] ?? null;
  const task = saveQueue.catch(() => undefined).then(() => native
    ? invoke<void>('set_pref', { key, value })
    : Promise.resolve().then(() => localStorage.setItem(storageKey, JSON.stringify(cache))));
  saveQueue = task;
  inFlight.add(task);
  void task.then(
    () => inFlight.delete(task),
    (error: unknown) => {
      inFlight.delete(task);
      failure?.(typeof error === 'string' ? error : 'No se pudo guardar la preferencia.');
    },
  );
  return task;
}

/** Commit debounced values before disabling the current monitor's window. */
export async function flushPrefs(): Promise<void> {
  const writes = [...inFlight];
  for (const [key, timer] of pending) {
    clearTimeout(timer);
    writes.push(persistKey(key));
  }
  pending.clear();
  await Promise.all(writes);
}

/** Subscribe to preference changes (any key). Returns unsubscribe. */
export function onPref(handler: (key: string) => void): () => void {
  listeners.add(handler);
  return () => listeners.delete(handler);
}

// ---- Typed accessors for shell-level preferences -------------------------------------

export type HourFormat = 'auto' | '12' | '24';
export type StartTab = 'last' | 'home';

export const speedSteps = [
  { id: 'off', label: 'Sin', value: 0 },
  { id: 'slow', label: 'Lenta', value: .6 },
  { id: 'normal', label: 'Normal', value: 1 },
  { id: 'fast', label: 'Rápida', value: 1.6 },
] as const;

export const prefs = {
  accent: () => { const v = getPref<unknown>('ui.accent', 'auto'); return typeof v === 'string' && /^#[0-9a-f]{6}$/i.test(v) ? v.toLowerCase() : 'auto'; },
  speed: () => { const v = getPref<unknown>('ui.speed', 1); return typeof v === 'number' && Number.isFinite(v) ? Math.min(2, Math.max(0, v)) : 1; },
  openDelay: () => clamp(getPref<unknown>('ui.openDelay', 0), 0, 800, 0),
  closeDelay: () => clamp(getPref<unknown>('ui.closeDelay', 140), 60, 1500, 140),
  hideDelay: () => clamp(getPref<unknown>('ui.hideDelay', 700), 200, 3000, 700),
  hour: (): HourFormat => { const v = getPref<unknown>('ui.hour', 'auto'); return v === '12' || v === '24' ? v : 'auto'; },
  compactDate: () => getPref<unknown>('ui.compactDate', false) === true,
  startTab: (): StartTab => (getPref<unknown>('ui.startTab', 'last') === 'home' ? 'home' : 'last'),
  lastTab: () => { const v = getPref<unknown>('ui.lastTab', 'home'); return typeof v === 'string' ? v : 'home'; },
  hiddenTabs: (): string[] => { const v = getPref<unknown>('ui.tabsHidden', []); return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []; },
};

function clamp(value: unknown, min: number, max: number, fallback: number): number {
  return typeof value === 'number' && Number.isFinite(value) ? Math.min(max, Math.max(min, Math.round(value))) : fallback;
}
