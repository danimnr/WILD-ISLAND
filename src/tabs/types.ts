// Contract between the island shell (src/main.ts) and feature tabs (src/tabs/*.ts).
// Feature modules NEVER touch src/main.ts: they export a TabModule and are listed in
// src/tabs/index.ts. Native logic lives in src-tauri/src/<feature>.rs behind Tauri commands.

export type Snapshot = {
  media: null | {
    title: string;
    artist: string;
    album: string;
    artwork: string | null; // data: URL
    playing: boolean;
    can_play_pause: boolean;
    can_previous: boolean;
    can_next: boolean;
    // Added by the music slice (see media.rs): optional until the backend provides them.
    position_ms?: number | null;
    duration_ms?: number | null;
    can_seek?: boolean;
  };
  battery: null | { percent: number; charging: boolean };
};

export interface TabContext {
  /** True inside the Windows app; false in the plain-browser preview (invoke/listen reject). */
  readonly native: boolean;
  invoke<T = void>(command: string, args?: Record<string, unknown>): Promise<T>;
  /** Subscribe to a backend event; resolves with an unsubscribe function. */
  listen<T>(event: string, handler: (payload: T) => void): Promise<() => void>;
  /** Inline 20px stroke icon from raw SVG inner markup (24x24 viewBox, stroke="currentColor"). */
  icon(inner: string, extraClass?: string): string;
  /** Show a Spanish, user-readable error in the island's notice area. Empty string clears. */
  showError(message: string): void;
  snapshot(): Snapshot;
  onSnapshot(handler: (snapshot: Snapshot) => void): () => void;
  /** Open the island as if hovered (optionally on a tab). Use for alerts: reminders due, files dropped. */
  expand(tabId?: string): void;
  /** Keep the island open while an interaction outside the WebView's pointer events lasts (OS drag, popup). */
  holdOpen(key: string, on: boolean): void;
  selectTab(id: string): void;
  /** Small dot/number on the tab button (null clears). Animated by the shell. */
  setBadge(tabId: string, text: string | null): void;
  /**
   * Put a small persistent chip next to the tab buttons (e.g. muted-mic indicator, call timer).
   * Return value removes it with an exit animation.
   */
  addStatusChip(chip: HTMLElement): () => void;
  /** Persist/read small UI-only JSON preferences for a module (localStorage under "wi:<key>"). */
  load<T>(key: string, fallback: T): T;
  save(key: string, value: unknown): void;
  /** Current accent / theme are CSS variables on .island: --accent --foreground --muted --border --hover --control-surface --solid-surface. */
}

export interface TabHandle {
  /** Called when the tab becomes visible (after its enter animation starts). Start polling/subscriptions here. */
  onShow?(): void;
  /** Called when it is hidden or the island collapses. Stop polling here: idle CPU must stay ~0. */
  onHide?(): void;
  dispose?(): void;
}

export interface TabModule {
  /** Stable id: 'music' | 'clipboard' | 'shelf' | 'reminders' | 'widgets' | 'controls' | 'tools' | 'notifications' */
  id: string;
  /** Spanish label (tooltip + aria-label). */
  label: string;
  /** Raw SVG inner markup for the tab icon (24x24 viewBox, stroke="currentColor", no fill unless class="filled"). */
  icon: string;
  /** Sort position in the tab bar (home = 0). */
  order: number;
  /**
   * Build the tab UI inside `root` (380 x ~208 px, overflow hidden: scroll inside your own lists,
   * use class "scroll" for a styled scroll area). Called lazily the first time the tab is shown.
   */
  mount?(root: HTMLElement, context: TabContext): TabHandle | void;
  /**
   * Optional extra settings rendered in Ajustes > Funciones, one titled section per module.
   * Use the shared row classes .appearance-row / .setting and call context.save().
   */
  settings?(root: HTMLElement, context: TabContext): void;
  /**
   * Optional module that must run even when its tab was never opened (global hotkeys, due
   * reminders, drop handling). Called once at startup, before any mount().
   */
  start?(context: TabContext): void;
  /** Background-only module: no tab button/panel (mount is ignored). Use start() + addStatusChip(). */
  hidden?: boolean;
}
