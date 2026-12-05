// Shared motion system. EVERY element that appears, disappears, moves or changes
// state in Wild Island goes through these helpers, so entrances AND exits are
// always animated, interruptible and consistent. Nothing here uses CSS filters.
//
// Design rules (same as the owner's other projects):
//  - no "pops": nothing appears, vanishes, resizes or jumps instantly;
//  - exits are real: the node stays in the DOM (inert) until its exit finishes;
//  - animations are interruptible: re-entering a node cancels its exit from the
//    current frame; fast changes always end in the last requested state;
//  - only transform / opacity / height of the animated node are animated;
//  - prefers-reduced-motion or speed 0 => state changes are applied discretely.

export const ease = {
  out: 'cubic-bezier(.22, .8, .2, 1)',
  inOut: 'cubic-bezier(.65, 0, .35, 1)',
  in: 'cubic-bezier(.5, 0, .9, .4)',
  // Damped spring (no exaggerated bounce): CSS linear() approximation.
  spring: 'linear(0, .18 6%, .52 15%, .8 26%, .95 38%, 1.02 50%, 1.01 62%, 1 78%, 1)',
} as const;

export const duration = { fast: 140, base: 260, slow: 420 } as const;

let speed = 1; // 0.25 (slow) .. 2 (fast); 0 disables motion
const reduced = window.matchMedia('(prefers-reduced-motion: reduce)');

export function setMotionSpeed(value: number): void {
  speed = Number.isFinite(value) ? Math.min(2, Math.max(0, value)) : 1;
  document.documentElement.style.setProperty('--speed', String(speed));
}
export function motionEnabled(): boolean {
  return speed > 0 && !reduced.matches;
}
/** Scale a duration by the user's speed preference. */
export function ms(base: number): number {
  return motionEnabled() ? Math.round(base / speed) : 0;
}

type Options = { duration?: number; easing?: string; delay?: number; fill?: FillMode };

function run(element: Element, keyframes: Keyframe[], options: Options = {}): Animation | null {
  const time = ms(options.duration ?? duration.base);
  if (time === 0) return null;
  return element.animate(keyframes, {
    duration: time,
    easing: options.easing ?? ease.out,
    delay: options.delay ?? 0,
    fill: options.fill ?? 'both',
  });
}

function settled(animation: Animation | null): Promise<void> {
  if (!animation) return Promise.resolve();
  return animation.finished.then(() => undefined, () => undefined);
}

/** Cancel running motion of an element and its exit state, from the current frame. */
function revive(element: HTMLElement): void {
  for (const animation of element.getAnimations()) {
    if ((animation as Animation & { __wi?: string }).__wi === 'exit') animation.cancel();
  }
  delete element.dataset.exiting;
  element.inert = false;
  element.style.pointerEvents = '';
}

function tag(animation: Animation | null, kind: 'enter' | 'exit'): Animation | null {
  if (animation) (animation as Animation & { __wi?: string }).__wi = kind;
  return animation;
}

/** Fade/slide a node in (opacity + transform only). */
export function animateIn(element: HTMLElement, from: { x?: number; y?: number; scale?: number } = { y: 6 }, options: Options = {}): Promise<void> {
  revive(element);
  const transform = `translate(${from.x ?? 0}px, ${from.y ?? 0}px) scale(${from.scale ?? 1})`;
  const animation = tag(run(element, [{ opacity: 0, transform }, { opacity: 1, transform: 'none' }], options), 'enter');
  return settled(animation).then(() => animation?.cancel());
}

/**
 * Fade/slide a node out, keep it inert while leaving, then resolve.
 * The caller removes the node (or hides it) after the promise resolves,
 * unless the exit was interrupted by `animateIn`/`revive` (resolves false).
 */
export async function animateOut(element: HTMLElement, to: { x?: number; y?: number; scale?: number } = { y: -4 }, options: Options = {}): Promise<boolean> {
  element.dataset.exiting = 'true';
  element.inert = true;
  const transform = `translate(${to.x ?? 0}px, ${to.y ?? 0}px) scale(${to.scale ?? 1})`;
  const animation = tag(run(element, [{ opacity: 1, transform: 'none' }, { opacity: 0, transform }], { duration: duration.fast + 40, easing: ease.in, ...options }), 'exit');
  if (animation) {
    try { await animation.finished; } catch { return false; }
  }
  return element.dataset.exiting === 'true';
}

/** Height-collapse exit for vertical lists: the siblings glide up with it. */
async function collapse(element: HTMLElement): Promise<boolean> {
  const height = element.getBoundingClientRect().height;
  const style = getComputedStyle(element);
  element.dataset.exiting = 'true';
  element.inert = true;
  element.style.pointerEvents = 'none';
  const animation = tag(run(element, [
    { opacity: 1, height: `${height}px`, marginTop: style.marginTop, marginBottom: style.marginBottom, paddingTop: style.paddingTop, paddingBottom: style.paddingBottom, transform: 'none' },
    { opacity: 0, height: '0px', marginTop: '0px', marginBottom: '0px', paddingTop: '0px', paddingBottom: '0px', transform: 'translateX(-8px)' },
  ], { duration: duration.base, easing: ease.inOut }), 'exit');
  element.style.overflow = 'hidden';
  if (animation) {
    try { await animation.finished; } catch { element.style.overflow = ''; return false; }
  }
  return element.dataset.exiting === 'true';
}

async function expand(element: HTMLElement): Promise<void> {
  const height = element.getBoundingClientRect().height;
  const style = getComputedStyle(element);
  element.style.overflow = 'hidden';
  const animation = tag(run(element, [
    { opacity: 0, height: '0px', marginTop: '0px', marginBottom: '0px', paddingTop: '0px', paddingBottom: '0px', transform: 'translateX(-8px)' },
    { opacity: 1, height: `${height}px`, marginTop: style.marginTop, marginBottom: style.marginBottom, paddingTop: style.paddingTop, paddingBottom: style.paddingBottom, transform: 'none' },
  ], { duration: duration.base }), 'enter');
  await settled(animation);
  animation?.cancel();
  element.style.overflow = '';
}

export interface KeyedListOptions<T> {
  key(item: T): string;
  /** Build the element once per key. */
  create(item: T): HTMLElement;
  /** Patch an existing element when the same key arrives again (no re-creation, no flicker). */
  update?(element: HTMLElement, item: T): void;
  /** 'list' (default): rows that collapse in height. 'grid': tiles that scale/fade; siblings FLIP. */
  mode?: 'list' | 'grid';
}

export interface KeyedList<T> {
  /** Reconcile children with `items`: entering nodes animate in, leaving nodes animate out, moved nodes glide (FLIP). */
  sync(items: readonly T[]): void;
  /** Animate every child out. */
  clear(): void;
  element(key: string): HTMLElement | undefined;
}

export function keyedList<T>(container: HTMLElement, options: KeyedListOptions<T>): KeyedList<T> {
  const elements = new Map<string, HTMLElement>();
  const grid = options.mode === 'grid';

  const measure = (): Map<HTMLElement, DOMRect> => {
    const rects = new Map<HTMLElement, DOMRect>();
    for (const element of container.children) {
      if (element instanceof HTMLElement && !element.dataset.exiting) rects.set(element, element.getBoundingClientRect());
    }
    return rects;
  };
  const glide = (before: Map<HTMLElement, DOMRect>): void => {
    for (const [element, rect] of before) {
      if (element.dataset.exiting || !element.isConnected) continue;
      const after = element.getBoundingClientRect();
      const dx = rect.left - after.left;
      const dy = rect.top - after.top;
      if (Math.abs(dx) < .5 && Math.abs(dy) < .5) continue;
      run(element, [{ transform: `translate(${dx}px, ${dy}px)` }, { transform: 'none' }], { duration: duration.base, fill: 'none' });
    }
  };

  const leave = (key: string, element: HTMLElement): void => {
    elements.delete(key);
    void (grid ? animateOut(element, { scale: .86, y: 0 }, { duration: duration.base }) : collapse(element)).then((done) => {
      if (!done) return;
      // Grid tiles leave the flow only now: let the survivors glide into the gap.
      const before = grid ? measure() : null;
      element.remove();
      if (before) glide(before);
    });
  };

  return {
    element: (key) => elements.get(key),
    clear() { this.sync([]); },
    sync(items) {
      const before = measure();
      const wanted = new Set<string>();
      const entering: HTMLElement[] = [];
      let previous: HTMLElement | null = null;
      let reordered = false;

      for (const item of items) {
        const key = options.key(item);
        wanted.add(key);
        let element = elements.get(key);
        if (element) {
          options.update?.(element, item);
        } else {
          element = options.create(item);
          elements.set(key, element);
          entering.push(element);
        }
        // Exiting nodes keep their visual place until finished: insert after them.
        let target: ChildNode | null = previous ? previous.nextSibling : container.firstChild;
        while (target instanceof HTMLElement && target.dataset.exiting) target = target.nextSibling;
        if (element !== target) {
          if (element.parentElement === container) reordered = true;
          container.insertBefore(element, target);
        }
        previous = element;
      }
      for (const [key, element] of [...elements]) {
        if (!wanted.has(key)) leave(key, element);
      }
      for (const element of entering) {
        if (grid) void animateIn(element, { scale: .86, y: 0 });
        else void expand(element);
      }
      // Lists animate their own height changes; only glide when order or grid layout changed.
      if (grid || reordered) glide(before);
    },
  };
}

/**
 * Swap the single child of `host` (e.g. empty state <-> list, loading <-> result).
 * The old child leaves while the new one enters; rapid swaps end on the last one.
 */
export function swapContent(host: HTMLElement, next: HTMLElement | null): void {
  for (const child of [...host.children] as HTMLElement[]) {
    if (child === next || child.dataset.exiting) continue;
    void animateOut(child, { y: -4 }).then((done) => { if (done) child.remove(); });
  }
  if (next && next.parentElement !== host) {
    host.append(next);
    void animateIn(next, { y: 6 });
  } else if (next) {
    revive(next);
  }
}

/** Animate a numeric/text change of a single element (soft crossfade of its content). */
export function morphText(element: HTMLElement, text: string): void {
  if (element.textContent === text) return;
  element.textContent = text;
  run(element, [{ opacity: .35, transform: 'translateY(2px)' }, { opacity: 1, transform: 'none' }], { duration: duration.fast, fill: 'none' });
}

/**
 * Retarget an element toward `to` starting from wherever it is RIGHT NOW (interruptible):
 * running animations are frozen into inline style first, then a single-keyframe animation
 * (implicit start) runs. Inline style is cleared by `done` callers via `release`.
 */
export function glide(element: HTMLElement, to: Keyframe, options: Options = {}): Animation | null {
  for (const animation of element.getAnimations()) {
    try { animation.commitStyles(); } catch { /* element not rendered */ }
    animation.cancel();
  }
  const animation = run(element, [to], options);
  if (!animation) {
    Object.assign(element.style, { opacity: String(to.opacity ?? ''), transform: String(to.transform ?? '') });
  }
  return animation;
}

/** Drop inline opacity/transform left by `glide` once the element is at rest. */
export function release(element: HTMLElement): void {
  for (const animation of element.getAnimations()) animation.cancel();
  element.style.opacity = '';
  element.style.transform = '';
}
