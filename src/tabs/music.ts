import './music.css';
import { animateIn, animateOut, duration, ease, ms, morphText, motionEnabled, swapContent } from '../motion';
import type { Snapshot, TabContext, TabHandle, TabModule } from './types';

// playback_rate is emitted by media.rs but is not part of the shared Snapshot type.
type Media = NonNullable<Snapshot['media']> & { playback_rate?: number };
type SpeedKey = 'slow' | 'normal' | 'fast';

const ICON_TAB = '<path d="M9 18V5l11-2v13"/><circle cx="6.5" cy="18" r="2.5"/><circle cx="17.5" cy="16" r="2.5"/>';
const SCROLL_SPEED: Record<SpeedKey, number> = { slow: 22, normal: 36, fast: 56 }; // px per second
const SCROLL_HOLD = 1800; // ms resting at the start of every marquee loop
const EMPTY_GRACE = 450; // ms a vanished session may take to reappear (app switches) before "Nada sonando"
const KEY_STEP = 5000;
const KEY_BIG_STEP = 15000;

const PREF_HIDE_ALBUM = 'music.hideAlbum';
const PREF_SPEED = 'music.scrollSpeed';

// Preferences are shared between mount() and settings() (same module instance).
const prefs = { hideAlbum: false, speed: 'normal' as SpeedKey };
const prefListeners = new Set<() => void>();

function loadPrefs(context: TabContext): void {
  prefs.hideAlbum = context.load<boolean>(PREF_HIDE_ALBUM, false) === true;
  const speed = context.load<string>(PREF_SPEED, 'normal');
  prefs.speed = speed === 'slow' || speed === 'fast' ? speed : 'normal';
}

function svg(inner: string, className = ''): string {
  return `<svg class="mu-ico ${className}" viewBox="0 0 24 24" aria-hidden="true">${inner}</svg>`;
}

const ICON_PREV = svg('<path d="M6.5 6v12"/><path d="M18 6v12L9.5 12z"/>');
const ICON_NEXT = svg('<path d="M17.5 6v12"/><path d="M6 6v12l8.5-6z"/>');
const ICON_PLAY = svg('<path class="mu-morph" d="M8 5 L12.5 8 L12.5 16 L8 19 Z M12.5 8 L18.5 12 L18.5 12 L12.5 16 Z"/>', 'mu-ico-play');

function format(ms_: number): string {
  const total = Math.max(0, Math.floor(ms_ / 1000));
  const s = total % 60;
  const m = Math.floor(total / 60) % 60;
  const h = Math.floor(total / 3600);
  const ss = String(s).padStart(2, '0');
  return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${ss}` : `${m}:${ss}`;
}

function errorText(error: unknown): string {
  if (typeof error === 'string' && error) return error;
  if (error instanceof Error && error.message) return error.message;
  return 'No se pudo controlar la reproducción.';
}

/** Dominant, vivid colour of an already decoded image, or null when it is grey/black/white. */
function dominantColor(image: HTMLImageElement): [number, number, number] | null {
  const size = 24;
  const canvas = document.createElement('canvas');
  canvas.width = size;
  canvas.height = size;
  const g = canvas.getContext('2d', { willReadFrequently: true });
  if (!g) return null;
  g.drawImage(image, 0, 0, size, size);
  let data: Uint8ClampedArray;
  try { data = g.getImageData(0, 0, size, size).data; } catch { return null; }
  const weight = new Float32Array(512);
  const sums = new Float32Array(512 * 3);
  for (let i = 0; i < data.length; i += 4) {
    if (data[i + 3] < 125) continue;
    const r = data[i], gr = data[i + 1], b = data[i + 2];
    const max = Math.max(r, gr, b);
    const min = Math.min(r, gr, b);
    const saturation = max === 0 ? 0 : (max - min) / max;
    const luma = (r * 299 + gr * 587 + b * 114) / 1000;
    if (luma < 20 || luma > 238) continue;
    const mid = Math.max(.1, 1 - Math.abs(luma - 128) / 150);
    const w = (.12 + saturation) ** 2 * mid;
    const bucket = ((r >> 5) << 6) | ((gr >> 5) << 3) | (b >> 5);
    weight[bucket] += w;
    sums[bucket * 3] += r * w;
    sums[bucket * 3 + 1] += gr * w;
    sums[bucket * 3 + 2] += b * w;
  }
  let best = -1;
  let bestWeight = 0;
  for (let i = 0; i < 512; i++) if (weight[i] > bestWeight) { best = i; bestWeight = weight[i]; }
  if (best < 0) return null;
  const rgb = [sums[best * 3], sums[best * 3 + 1], sums[best * 3 + 2]].map((v) => v / bestWeight);
  const boost = Math.max(1, 170 / Math.max(...rgb, 1));
  return rgb.map((v) => Math.min(255, Math.round(v * boost))) as [number, number, number];
}

/** One-line text that scrolls only when it does not fit. Animated with WAAPI (no timers, no per-frame JS). */
class Marquee {
  readonly el = document.createElement('div');
  private readonly inner = document.createElement('div');
  private readonly label = document.createElement('span');
  private clone: HTMLSpanElement | null = null;
  private animation: Animation | null = null;
  private signature = '';

  constructor(className: string, text: string) {
    this.el.className = `mu-marq ${className}`;
    this.inner.className = 'mu-marq-in';
    this.label.textContent = text;
    this.inner.append(this.label);
    this.el.append(this.inner);
  }

  refresh(speed: SpeedKey, running: boolean): void {
    const width = this.el.clientWidth;
    if (width === 0) return; // hidden: measured again on the next show / resize
    const signature = `${width}|${speed}|${motionEnabled()}`;
    if (signature === this.signature) return;
    this.signature = signature;
    this.reset();
    const overflows = this.label.scrollWidth > this.label.clientWidth + 1;
    this.el.title = overflows ? (this.label.textContent ?? '') : '';
    if (!overflows || !motionEnabled()) return;
    this.el.classList.add('is-scroll');
    this.clone = this.label.cloneNode(true) as HTMLSpanElement;
    this.clone.setAttribute('aria-hidden', 'true');
    this.inner.append(this.clone);
    const distance = this.label.getBoundingClientRect().width; // text + gap: the clone lands exactly on the start
    const travel = (distance / SCROLL_SPEED[speed]) * 1000;
    const total = SCROLL_HOLD + travel;
    this.animation = this.inner.animate([
      { transform: 'translateX(0)', offset: 0 },
      { transform: 'translateX(0)', offset: SCROLL_HOLD / total },
      { transform: `translateX(${-distance}px)`, offset: 1 },
    ], { duration: total, iterations: Infinity, easing: 'linear' });
    if (!running) this.animation.pause();
  }

  setRunning(running: boolean): void {
    if (!this.animation) return;
    if (running) this.animation.play(); else this.animation.pause();
  }

  private reset(): void {
    this.animation?.cancel();
    this.animation = null;
    this.clone?.remove();
    this.clone = null;
    this.el.classList.remove('is-scroll');
  }
}

function mount(root: HTMLElement, context: TabContext): TabHandle {
  loadPrefs(context);
  root.classList.add('tab-root', 'mu-root');
  root.innerHTML = `
    <div class="mu-stage">
      <div class="mu-player" role="group" aria-label="Reproductor de música">
        <div class="mu-art-wrap" data-playing="false">
          <div class="mu-glow-host" aria-hidden="true"></div>
          <div class="mu-art"></div>
        </div>
        <div class="mu-info">
          <div class="mu-meta-host"></div>
          <div class="mu-controls">
            <button class="wi-icon-btn mu-skip mu-prev" type="button" aria-label="Anterior" title="Anterior">${ICON_PREV}</button>
            <button class="mu-play" type="button" aria-label="Reproducir" title="Reproducir" data-playing="false">${ICON_PLAY}</button>
            <button class="wi-icon-btn mu-skip mu-next" type="button" aria-label="Siguiente" title="Siguiente">${ICON_NEXT}</button>
          </div>
        </div>
        <div class="mu-progress">
          <span class="mu-time mu-elapsed wi-num" aria-hidden="true">--:--</span>
          <div class="mu-track" role="slider" tabindex="0" aria-label="Posición de reproducción" aria-valuemin="0" aria-valuemax="0" aria-valuenow="0" aria-valuetext="Posición desconocida" aria-disabled="true" data-seek="false">
            <div class="mu-rail"><div class="mu-fill"></div></div>
            <div class="mu-thumb"></div>
          </div>
          <span class="mu-time mu-total wi-num" aria-hidden="true">--:--</span>
        </div>
      </div>
    </div>
    <p class="sr-only mu-live" role="status" aria-live="polite" aria-atomic="true"></p>`;

  const stage = root.querySelector<HTMLElement>('.mu-stage')!;
  const player = root.querySelector<HTMLElement>('.mu-player')!;
  const artWrap = root.querySelector<HTMLElement>('.mu-art-wrap')!;
  const glowHost = root.querySelector<HTMLElement>('.mu-glow-host')!;
  const artHost = root.querySelector<HTMLElement>('.mu-art')!;
  const info = root.querySelector<HTMLElement>('.mu-info')!;
  const metaHost = root.querySelector<HTMLElement>('.mu-meta-host')!;
  const prev = root.querySelector<HTMLButtonElement>('.mu-prev')!;
  const next = root.querySelector<HTMLButtonElement>('.mu-next')!;
  const play = root.querySelector<HTMLButtonElement>('.mu-play')!;
  const track = root.querySelector<HTMLElement>('.mu-track')!;
  const fill = root.querySelector<HTMLElement>('.mu-fill')!;
  const thumb = root.querySelector<HTMLElement>('.mu-thumb')!;
  const elapsed = root.querySelector<HTMLElement>('.mu-elapsed')!;
  const total = root.querySelector<HTMLElement>('.mu-total')!;
  const live = root.querySelector<HTMLElement>('.mu-live')!;
  stage.replaceChildren(); // the player enters through swapContent / replaceChildren

  // ---------- state ----------
  let visible = false;
  let disposed = false;
  let lastMedia: Media | null = null;
  let showingPlayer = false;
  let emptyTimer = 0;
  let trackKey: string | null = null; // identity of the track (title, artist, album)
  let metaKey: string | null = null; // what the meta host currently shows (track + preferences)
  let artSrc: string | null | undefined; // undefined: nothing rendered yet
  let artToken = 0;
  let marquees: Marquee[] = [];

  // Timeline: position = basePos + (now - baseAt) * rate while playing.
  let playing = false;
  let basePos: number | null = null;
  let baseAt = 0;
  let rate = 1;
  let duration_: number | null = null;
  let canSeek = false;
  let lastRawPos: number | null | undefined;
  let lastRawPlaying: boolean | undefined;
  let lastRawDuration: number | null | undefined;
  let lastRawRate: number | undefined;

  let raf = 0;
  let scrubbing = false;
  let scrubPos = 0;
  let trackWidth = 0;
  let paintedPx = Number.NaN;
  let paintedSec = -2;
  let shownRatio = 0;
  let seekBusy = false;
  let seekPending: number | null = null;

  // ---------- timeline painting ----------
  const nowPosition = (time = performance.now()): number | null => {
    if (basePos === null || duration_ === null) return null;
    const position = playing ? basePos + (time - baseAt) * rate : basePos;
    return Math.min(duration_, Math.max(0, position));
  };

  const glide = (from: number, to: number): void => {
    if (!motionEnabled() || Math.abs(from - to) < .002 || trackWidth === 0) return;
    const options = { duration: ms(duration.base), easing: ease.out };
    fill.animate([{ transform: `scaleX(${from})` }, { transform: `scaleX(${to})` }], options);
    thumb.animate([{ transform: `translateX(${from * trackWidth}px)` }, { transform: `translateX(${to * trackWidth}px)` }], options);
  };

  const paint = (position: number | null, smooth = false): void => {
    const ratio = position === null || !duration_ ? 0 : Math.min(1, position / duration_);
    const px = ratio * trackWidth;
    if (smooth) glide(shownRatio, ratio);
    if (smooth || !(Math.abs(px - paintedPx) < .1)) {
      fill.style.transform = `scaleX(${ratio})`;
      thumb.style.transform = `translateX(${px}px)`;
      paintedPx = px;
      shownRatio = ratio;
    }
    const second = position === null ? -1 : Math.floor(position / 1000);
    if (second !== paintedSec) {
      paintedSec = second;
      elapsed.textContent = position === null ? '--:--' : format(position);
      if (position !== null && duration_ !== null) {
        track.setAttribute('aria-valuenow', String(second));
        track.setAttribute('aria-valuetext', `${format(position)} de ${format(duration_)}`);
      }
    }
  };

  const shouldRun = (): boolean => {
    if (!visible || !playing || scrubbing || duration_ === null || basePos === null) return false;
    const position = nowPosition();
    return position !== null && position < duration_;
  };

  const frame = (time: number): void => {
    raf = 0;
    if (!shouldRun()) { paint(nowPosition(time)); return; }
    paint(nowPosition(time));
    raf = requestAnimationFrame(frame);
  };

  /** Start/stop the single RAF loop according to visibility and playback. */
  const sync = (): void => {
    if (shouldRun()) {
      if (!raf) raf = requestAnimationFrame(frame);
    } else if (raf) {
      cancelAnimationFrame(raf);
      raf = 0;
    }
  };

  const repaint = (smooth = false): void => {
    paint(scrubbing ? scrubPos : nowPosition(), smooth);
    sync();
  };

  const setTimeline = (position: number | null, smooth: boolean): void => {
    basePos = position;
    baseAt = performance.now();
    repaint(smooth);
  };

  // ---------- seek ----------
  // Where the playback really was before an in-flight seek: restored if the provider refuses it.
  let seekOrigin: { position: number | null; at: number } | null = null;

  const sendSeek = async (position: number): Promise<void> => {
    if (seekBusy) { seekPending = position; return; }
    seekBusy = true;
    try {
      await context.invoke('media_action', { action: { action: 'seek', position_ms: Math.round(position) } });
    } catch (error) {
      context.showError(errorText(error));
      seekPending = null;
      if (seekOrigin) {
        basePos = seekOrigin.position;
        baseAt = seekOrigin.at;
        repaint(true);
      }
    } finally {
      seekBusy = false;
      if (seekPending !== null) {
        const pending = seekPending;
        seekPending = null;
        void sendSeek(pending);
      } else {
        seekOrigin = null;
      }
    }
  };

  const commitSeek = (position: number): void => {
    if (duration_ === null) return;
    const target = Math.min(duration_, Math.max(0, position));
    if (!seekOrigin) seekOrigin = { position: nowPosition(), at: performance.now() };
    setTimeline(target, true);
    void sendSeek(target);
  };

  const scrubTo = (clientX: number): void => {
    if (duration_ === null) return;
    const rect = track.getBoundingClientRect();
    const ratio = rect.width > 0 ? Math.min(1, Math.max(0, (clientX - rect.left) / rect.width)) : 0;
    scrubPos = ratio * duration_;
    paint(scrubPos);
  };

  const endScrub = (commit: boolean, clientX?: number): void => {
    if (!scrubbing) return;
    if (commit && clientX !== undefined) scrubTo(clientX);
    scrubbing = false;
    track.classList.remove('is-scrubbing');
    elapsed.classList.remove('is-scrubbing');
    if (commit) commitSeek(scrubPos); else repaint(true);
  };

  track.addEventListener('pointerdown', (event) => {
    if (event.button !== 0 || !canSeek || duration_ === null) return;
    track.setPointerCapture(event.pointerId);
    scrubbing = true;
    track.classList.add('is-scrubbing');
    elapsed.classList.add('is-scrubbing');
    scrubTo(event.clientX);
    sync();
  });
  track.addEventListener('pointermove', (event) => { if (scrubbing) scrubTo(event.clientX); });
  track.addEventListener('pointerup', (event) => endScrub(true, event.clientX));
  track.addEventListener('pointercancel', () => endScrub(false));
  track.addEventListener('lostpointercapture', () => endScrub(false));
  track.addEventListener('keydown', (event) => {
    if (!canSeek || duration_ === null) return;
    const position = nowPosition() ?? 0;
    const step = event.shiftKey ? KEY_BIG_STEP : KEY_STEP;
    let target: number;
    switch (event.key) {
      case 'ArrowLeft': case 'ArrowDown': target = position - step; break;
      case 'ArrowRight': case 'ArrowUp': target = position + step; break;
      case 'PageDown': target = position - KEY_BIG_STEP; break;
      case 'PageUp': target = position + KEY_BIG_STEP; break;
      case 'Home': target = 0; break;
      case 'End': target = duration_; break;
      default: return;
    }
    event.preventDefault();
    commitSeek(target);
  });

  const resizes = new ResizeObserver((entries) => {
    for (const entry of entries) {
      if (entry.target === track) {
        trackWidth = track.clientWidth;
        paintedPx = Number.NaN;
        repaint();
      } else {
        refreshMarquees();
      }
    }
  });
  resizes.observe(track);
  resizes.observe(info);

  // ---------- marquee ----------
  function refreshMarquees(): void {
    for (const marquee of marquees) marquee.refresh(prefs.speed, visible);
  }

  // ---------- content ----------
  const announce = (text: string): void => { live.textContent = text; };

  const buildMeta = (media: Media): HTMLElement => {
    const meta = document.createElement('div');
    meta.className = 'mu-meta';
    marquees = marquees.filter((marquee) => marquee.el.isConnected);
    const lines: Array<[string, string]> = [['mu-title', media.title.trim() || 'Sin título']];
    if (media.artist.trim()) lines.push(['mu-artist', media.artist.trim()]);
    if (!prefs.hideAlbum && media.album.trim()) lines.push(['mu-album', media.album.trim()]);
    for (const [className, text] of lines) {
      const marquee = new Marquee(className, text);
      marquees.push(marquee);
      meta.append(marquee.el);
    }
    return meta;
  };

  /** Crossfade the title/artist/album block when the track or the display options changed. */
  function renderMeta(media: Media, animated: boolean): void {
    const key = `${media.title}\n${media.artist}\n${media.album}\n${prefs.hideAlbum}`;
    if (key === metaKey) return;
    metaKey = key;
    crossfade(metaHost, buildMeta(media), animated, { y: 7 }, { y: -5 });
    refreshMarquees();
  }

  const crossfade = (host: HTMLElement, nextEl: HTMLElement, animated: boolean, from: { scale?: number; y?: number }, to: { scale?: number; y?: number }): void => {
    for (const child of [...host.children] as HTMLElement[]) {
      if (child.dataset.exiting) continue;
      if (!animated) { child.remove(); continue; }
      void animateOut(child, to).then((done) => { if (done) child.remove(); });
    }
    host.append(nextEl);
    if (animated) void animateIn(nextEl, from);
  };

  const setGlow = (color: [number, number, number] | null, animated: boolean): void => {
    let layer: HTMLElement | null = null;
    if (color) {
      layer = document.createElement('div');
      layer.className = 'mu-glow';
      layer.style.setProperty('--c', `rgb(${color[0]} ${color[1]} ${color[2]})`);
    }
    for (const child of [...glowHost.children] as HTMLElement[]) {
      if (child.dataset.exiting) continue;
      if (!animated) { child.remove(); continue; }
      void animateOut(child, {}, { duration: duration.slow }).then((done) => { if (done) child.remove(); });
    }
    if (layer) {
      glowHost.append(layer);
      if (animated) void animateIn(layer, {}, { duration: duration.slow });
    }
  };

  const fallbackArt = (): HTMLElement => {
    const tile = document.createElement('div');
    tile.className = 'mu-art-fallback';
    tile.innerHTML = context.icon(ICON_TAB, 'mu-art-icon');
    return tile;
  };

  const renderArtwork = async (src: string | null, animated: boolean): Promise<void> => {
    if (src === artSrc) return;
    artSrc = src;
    const token = ++artToken;
    if (src === null) {
      crossfade(artHost, fallbackArt(), animated, { scale: .94 }, { scale: 1.04 });
      setGlow(null, animated);
      return;
    }
    const image = new Image();
    image.className = 'mu-art-img';
    image.alt = '';
    image.draggable = false;
    image.src = src;
    try {
      await image.decode();
    } catch {
      if (token !== artToken || disposed) return;
      crossfade(artHost, fallbackArt(), animated, { scale: .94 }, { scale: 1.04 });
      setGlow(null, animated);
      return;
    }
    if (token !== artToken || disposed) return; // a newer track already replaced this one
    crossfade(artHost, image, animated, { scale: .94 }, { scale: 1.04 });
    setGlow(dominantColor(image), animated); // sampled only when the artwork changes
  };

  const setPlayingState = (value: boolean): void => {
    artWrap.dataset.playing = String(value);
    play.dataset.playing = String(value);
    const label = value ? 'Pausar' : 'Reproducir';
    play.setAttribute('aria-label', label);
    play.title = label;
  };

  function applyTimeline(media: Media, force = false): void {
    const position = media.position_ms ?? null;
    const length = media.duration_ms ?? null;
    const speed = media.playback_rate && media.playback_rate > 0 ? media.playback_rate : 1;
    const changed = force || position !== lastRawPos || media.playing !== lastRawPlaying
      || length !== lastRawDuration || speed !== lastRawRate;
    lastRawPos = position;
    lastRawPlaying = media.playing;
    lastRawDuration = length;
    lastRawRate = speed;

    const lengthChanged = length !== duration_;
    duration_ = length;
    canSeek = media.can_seek === true && length !== null;
    track.dataset.seek = String(canSeek);
    track.setAttribute('aria-disabled', String(!canSeek));
    track.tabIndex = canSeek ? 0 : -1;
    track.setAttribute('aria-valuemax', String(length === null ? 0 : Math.floor(length / 1000)));
    if (length === null) track.setAttribute('aria-valuetext', 'Posición desconocida');
    if (lengthChanged) morphText(total, length === null ? '--:--' : format(length));

    if (!changed && !lengthChanged) return;
    playing = media.playing;
    rate = speed;
    paintedSec = -2;
    if (scrubbing && !canSeek) endScrub(false);
    setTimeline(position, true);
  }

  const showPlayer = (animated: boolean): void => {
    window.clearTimeout(emptyTimer);
    emptyTimer = 0;
    if (showingPlayer) return;
    showingPlayer = true;
    if (animated) swapContent(stage, player); else { stage.replaceChildren(player); }
  };

  const buildEmpty = (): HTMLElement => {
    const empty = document.createElement('div');
    empty.className = 'wi-empty mu-empty';
    empty.setAttribute('role', 'status');
    empty.innerHTML = `${context.icon(ICON_TAB)}<span class="wi-text">Nada sonando</span><span class="wi-muted">Reproduce música o un vídeo y aparecerá aquí.</span>`;
    return empty;
  };

  const showEmpty = (animated: boolean): void => {
    if (!showingPlayer && stage.querySelector('.mu-empty:not([data-exiting])')) return;
    showingPlayer = false;
    lastMedia = null;
    if (scrubbing) endScrub(false);
    playing = false;
    basePos = null;
    duration_ = null;
    lastRawPos = lastRawPlaying = lastRawDuration = lastRawRate = undefined;
    sync();
    const empty = buildEmpty();
    if (animated) swapContent(stage, empty); else stage.replaceChildren(empty);
    announce('Nada sonando');
  };

  const apply = (snapshot: Snapshot, animated: boolean): void => {
    const media = snapshot.media;
    if (!media) {
      if (showingPlayer && !emptyTimer && animated) {
        emptyTimer = window.setTimeout(() => { emptyTimer = 0; if (!disposed) showEmpty(true); }, EMPTY_GRACE);
      } else if (!showingPlayer && !stage.firstElementChild) {
        showEmpty(false);
      }
      return;
    }
    const wasEmpty = !showingPlayer;
    lastMedia = media;
    const key = `${media.title}\n${media.artist}\n${media.album}`;
    const trackChanged = key !== trackKey;
    trackKey = key;
    const contentAnimated = animated && !wasEmpty;
    renderMeta(media, contentAnimated);
    if (trackChanged && animated) {
      announce(`${media.playing ? 'Reproduciendo' : 'En pausa'}: ${media.title}${media.artist ? `, de ${media.artist}` : ''}`);
    } else if (animated && media.playing !== lastRawPlaying) {
      announce(media.playing ? 'Reproduciendo' : 'En pausa');
    }
    void renderArtwork(media.artwork, contentAnimated);

    const wasPlaying = playing;
    setPlayingState(media.playing);
    prev.disabled = !media.can_previous;
    next.disabled = !media.can_next;
    play.disabled = !media.can_play_pause;
    applyTimeline(media, trackChanged);
    if (wasPlaying !== media.playing) pulse(play);
    showPlayer(animated);
  };

  // ---------- controls ----------
  const run = async (action: 'toggle' | 'previous' | 'next'): Promise<boolean> => {
    try {
      await context.invoke('media_action', { action });
      return true;
    } catch (error) {
      context.showError(errorText(error));
      return false;
    }
  };

  const nudge = (button: HTMLElement, direction: 1 | -1): void => {
    if (!motionEnabled()) return;
    const icon = button.querySelector('svg');
    icon?.animate([
      { transform: 'translateX(0)' },
      { transform: `translateX(${direction * 5}px)`, offset: .35 },
      { transform: 'translateX(0)' },
    ], { duration: ms(duration.base + 80), easing: ease.out });
  };

  function pulse(button: HTMLElement): void {
    if (!motionEnabled()) return;
    button.animate([{ transform: 'scale(.9)' }, { transform: 'scale(1)' }], { duration: ms(duration.slow), easing: ease.spring });
  }

  prev.addEventListener('click', () => { nudge(prev, -1); void run('previous'); });
  next.addEventListener('click', () => { nudge(next, 1); void run('next'); });
  play.addEventListener('click', () => {
    // Optimistic: the icon and the bar react at once; the backend event confirms or corrects.
    const before = { playing, position: nowPosition(), at: performance.now() };
    playing = !playing;
    setPlayingState(playing);
    if (before.position !== null) { basePos = before.position; baseAt = before.at; }
    sync();
    void run('toggle').then((ok) => {
      if (ok || disposed || playing === before.playing) return;
      playing = before.playing;
      setPlayingState(playing);
      basePos = before.position;
      baseAt = before.at;
      repaint(true);
    });
  });

  // ---------- wiring ----------
  const onPrefs = (): void => { if (lastMedia) renderMeta(lastMedia, true); };
  prefListeners.add(onPrefs);

  const unsubscribe = context.onSnapshot((snapshot) => apply(snapshot, true));
  apply(context.snapshot(), false);

  return {
    onShow() {
      visible = true;
      trackWidth = track.clientWidth;
      paintedPx = Number.NaN;
      refreshMarquees();
      for (const marquee of marquees) marquee.setRunning(true);
      repaint();
    },
    onHide() {
      visible = false;
      if (raf) { cancelAnimationFrame(raf); raf = 0; }
      for (const marquee of marquees) marquee.setRunning(false);
    },
    dispose() {
      disposed = true;
      visible = false;
      window.clearTimeout(emptyTimer);
      if (raf) cancelAnimationFrame(raf);
      resizes.disconnect();
      prefListeners.delete(onPrefs);
      unsubscribe();
    },
  };
}

function settings(root: HTMLElement, context: TabContext): void {
  loadPrefs(context);
  const speeds: Array<[SpeedKey, string]> = [['slow', 'Lenta'], ['normal', 'Normal'], ['fast', 'Rápida']];
  root.innerHTML = `
    <div class="appearance-row">
      <label for="mu-hide-album">Ocultar el álbum</label>
      <button class="wi-switch" id="mu-hide-album" type="button" role="switch" aria-checked="${prefs.hideAlbum}"></button>
    </div>
    <div class="appearance-row">
      <span id="mu-speed-label">Velocidad del texto largo</span>
      <div class="wi-segmented" role="group" aria-labelledby="mu-speed-label">
        ${speeds.map(([key, label]) => `<button type="button" data-speed="${key}" aria-pressed="${prefs.speed === key}">${label}</button>`).join('')}
      </div>
    </div>`;
  const toggle = root.querySelector<HTMLButtonElement>('#mu-hide-album')!;
  toggle.addEventListener('click', () => {
    prefs.hideAlbum = toggle.getAttribute('aria-checked') !== 'true';
    toggle.setAttribute('aria-checked', String(prefs.hideAlbum));
    context.save(PREF_HIDE_ALBUM, prefs.hideAlbum);
    prefListeners.forEach((listener) => listener());
  });
  const buttons = [...root.querySelectorAll<HTMLButtonElement>('[data-speed]')];
  for (const button of buttons) {
    button.addEventListener('click', () => {
      prefs.speed = button.dataset.speed as SpeedKey;
      for (const other of buttons) other.setAttribute('aria-pressed', String(other === button));
      context.save(PREF_SPEED, prefs.speed);
      prefListeners.forEach((listener) => listener());
    });
  }
}

const music: TabModule = { id: 'music', label: 'Música', icon: ICON_TAB, order: 10, mount, settings };
export default music;
