// Mute-everything microphone shortcut (Ctrl+Alt+M) and call timer. Background module: no tab,
// only status chips next to the tab buttons. Native side: src-tauri/src/mic.rs.
import { duration, ease, motionEnabled, morphText, ms, swapContent } from '../motion';
import type { TabContext, TabModule } from './types';
import './mic.css';

type MicState = { muted: boolean; devices: number; in_call: boolean; call_seconds: number | null };
type HotkeyStatus = { enabled: boolean; registered: boolean; shortcut: string; error: string | null };

// 24x24 stroke icons. The slash is drawn with stroke-dashoffset (see mic.css).
const micIcon = '<rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5 11a7 7 0 0 0 14 0"/><path d="M12 18v3"/>'
  + '<path class="mu-slash" pathLength="1" d="M4 4l16 16"/>';
const phoneIcon = '<path d="M5 4h4l2 5-2.5 1.5a11 11 0 0 0 5 5L15 13l5 2v4a2 2 0 0 1-2 2A16 16 0 0 1 3 6a2 2 0 0 1 2-2z"/>';

/** How long the "micrófono activado" confirmation stays after unmuting before the chip leaves. */
const CONFIRM_MS = 1500;
const ERROR_MS = 5000;

interface Chip {
  host: HTMLElement;
  button: HTMLButtonElement;
  live: HTMLElement;
  remove: () => void;
  flash: Animation | null;
}

function formatClock(totalSeconds: number): string {
  const s = Math.max(0, Math.floor(totalSeconds));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const two = (n: number): string => String(n).padStart(2, '0');
  return h > 0 ? `${h}:${two(m)}:${two(s % 60)}` : `${two(m)}:${two(s % 60)}`;
}

function spokenDuration(totalSeconds: number): string {
  const s = Math.max(0, Math.floor(totalSeconds));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const parts: string[] = [];
  if (h) parts.push(`${h} ${h === 1 ? 'hora' : 'horas'}`);
  if (m) parts.push(`${m} ${m === 1 ? 'minuto' : 'minutos'}`);
  if (!h && !m || s % 60) parts.push(`${s % 60} ${s % 60 === 1 ? 'segundo' : 'segundos'}`);
  return parts.join(' ');
}

function makeChip(context: TabContext, kind: 'mute' | 'call', inner: string, onClick: () => void): Chip {
  const host = document.createElement('div');
  host.className = 'mu-host';
  const button = document.createElement('button');
  button.type = 'button';
  button.className = `mu-chip mu-${kind}`;
  button.innerHTML = inner;
  button.addEventListener('click', (event) => { event.stopPropagation(); onClick(); });
  // The button's label changes with the state; a polite live region announces the changes.
  const live = document.createElement('span');
  live.className = 'sr-only';
  live.setAttribute('role', 'status');
  live.setAttribute('aria-live', 'polite');
  host.append(button, live);
  const chip: Chip = { host, button, live, remove: () => undefined, flash: null };
  chip.remove = context.addStatusChip(host);
  return chip;
}

/** Soft spring pop + ring: feedback that the shortcut just fired. Interruptible, transform/shadow only. */
function flash(chip: Chip): void {
  if (!motionEnabled()) return;
  chip.flash?.cancel();
  chip.flash = chip.button.animate([
    { transform: 'scale(1)', boxShadow: '0 0 0 0 color-mix(in srgb, currentColor 40%, transparent)' },
    { transform: 'scale(1.16)', boxShadow: '0 0 0 4px color-mix(in srgb, currentColor 22%, transparent)', offset: .32 },
    { transform: 'scale(1)', boxShadow: '0 0 0 7px transparent' },
  ], { duration: ms(duration.slow + 120), easing: ease.spring });
}

let hotkey: HotkeyStatus | null = null;
const hotkeyPainters = new Set<(status: HotkeyStatus) => void>();

function publishHotkey(status: HotkeyStatus): void {
  hotkey = status;
  for (const paint of hotkeyPainters) paint(status);
}

const mic: TabModule = {
  id: 'mic',
  label: 'Micrófono',
  icon: '<rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5 11a7 7 0 0 0 14 0"/><path d="M12 18v3"/>',
  order: 90,
  hidden: true,

  start(context) {
    if (!context.native) return; // plain-browser preview: no native backend
    let muteChip: Chip | null = null;
    let callChip: Chip | null = null;
    let confirmTimer: number | undefined;
    let errorTimer: number | undefined;
    let tickTimer: number | undefined;
    let callStart: number | null = null;
    let digits: HTMLElement[] = [];
    let current: MicState = { muted: false, devices: 0, in_call: false, call_seconds: null };
    let initialised = false;
    let gotEvent = false;
    let busy = false;

    const toggle = (): void => {
      if (busy) return;
      busy = true;
      context.invoke<MicState>('mic_toggle')
        .then((state) => apply(state))
        .catch((error: unknown) => showError(typeof error === 'string' ? error : 'No se pudo cambiar el silencio del micrófono.'))
        .finally(() => { busy = false; });
    };

    const showError = (message: string): void => {
      context.showError(message);
      clearTimeout(errorTimer);
      errorTimer = window.setTimeout(() => context.showError(''), ERROR_MS);
    };

    // ---- mute chip -------------------------------------------------------------------------
    const paintMute = (chip: Chip, announce: boolean): void => {
      const state = current.muted ? 'muted' : 'on';
      chip.button.dataset.state = state;
      chip.button.setAttribute('aria-label', `${current.muted ? 'Micrófono silenciado' : 'Micrófono activado'}. Pulsa para ${current.muted ? 'activarlo' : 'silenciarlo'} (${hotkey?.shortcut ?? 'Ctrl+Alt+M'}).`);
      chip.button.title = current.muted ? 'Micrófono silenciado · clic para activarlo' : 'Micrófono activado · clic para silenciarlo';
      if (announce) chip.live.textContent = current.muted ? 'Micrófono silenciado' : 'Micrófono activado';
    };

    const syncMuteChip = (changed: boolean): void => {
      clearTimeout(confirmTimer);
      if (current.muted) {
        if (!muteChip) {
          const chip = makeChip(context, 'mute', context.icon(micIcon, 'mu-icon'), toggle);
          muteChip = chip;
          // Start un-muted so the slash draws itself once the chip is in place.
          paintMute(chip, true);
          chip.button.dataset.state = 'on';
          void chip.button.offsetWidth; // commit the un-muted frame so the slash transition runs
          requestAnimationFrame(() => { if (muteChip === chip && current.muted) chip.button.dataset.state = 'muted'; });
        } else {
          paintMute(muteChip, true);
          if (changed) flash(muteChip);
        }
        return;
      }
      if (!muteChip) return;
      // Unmuted: confirm for a moment (slash undraws), then leave. Muting again interrupts this.
      const chip = muteChip;
      paintMute(chip, true);
      if (changed) flash(chip);
      confirmTimer = window.setTimeout(() => {
        if (muteChip !== chip || current.muted) return;
        muteChip = null;
        chip.remove();
      }, CONFIRM_MS);
    };

    // ---- call chip -------------------------------------------------------------------------
    const callSeconds = (): number => (callStart === null ? 0 : (Date.now() - callStart) / 1000);

    const renderTime = (chip: Chip, animate: boolean): void => {
      const clock = chip.button.querySelector<HTMLElement>('.mu-time')!;
      const text = formatClock(callSeconds());
      if (digits.length !== text.length) {
        clock.replaceChildren(...(digits = [...text].map((character) => {
          const span = document.createElement('span');
          span.className = character === ':' ? 'mu-colon' : 'mu-digit';
          span.textContent = character;
          return span;
        })));
        return;
      }
      [...text].forEach((character, index) => {
        if (animate) morphText(digits[index], character);
        else digits[index].textContent = character;
      });
    };

    const paintCall = (chip: Chip): void => {
      chip.button.dataset.state = current.muted ? 'muted' : 'live';
      const spoken = spokenDuration(callSeconds());
      chip.button.setAttribute('aria-label', `Llamada en curso, ${spoken}. Micrófono ${current.muted ? 'silenciado' : 'activo'}. Pulsa para ${current.muted ? 'activarlo' : 'silenciarlo'}.`);
      chip.button.title = `Llamada en curso · ${current.muted ? 'micrófono silenciado' : 'micrófono activo'}`;
    };

    const scheduleTick = (): void => {
      clearTimeout(tickTimer);
      if (!callChip || document.hidden || callStart === null) return;
      const elapsed = Date.now() - callStart;
      tickTimer = window.setTimeout(() => {
        if (callChip) { renderTime(callChip, true); paintCall(callChip); }
        scheduleTick();
      }, 1000 - (elapsed % 1000) + 4);
    };

    const syncCallChip = (changed: boolean): void => {
      if (current.in_call) {
        callStart = Date.now() - (current.call_seconds ?? 0) * 1000;
        if (!callChip) {
          const inner = `${context.icon(phoneIcon, 'mu-icon')}<span class="mu-time wi-num" aria-hidden="true"></span>`;
          callChip = makeChip(context, 'call', inner, toggle);
          digits = [];
          renderTime(callChip, false);
          callChip.live.textContent = 'Llamada detectada';
        } else {
          renderTime(callChip, true);
          if (changed) flash(callChip);
        }
        paintCall(callChip);
        scheduleTick();
        return;
      }
      clearTimeout(tickTimer);
      callStart = null;
      if (!callChip) return;
      const chip = callChip;
      callChip = null;
      chip.live.textContent = 'Llamada terminada';
      chip.remove();
    };

    // ---- state -----------------------------------------------------------------------------
    function apply(state: MicState): void {
      const mutedChanged = initialised && state.muted !== current.muted;
      const callChanged = initialised && state.in_call !== current.in_call;
      current = state;
      initialised = true;
      syncMuteChip(mutedChanged);
      syncCallChip(callChanged || mutedChanged);
    }

    document.addEventListener('visibilitychange', () => {
      if (document.hidden) { clearTimeout(tickTimer); return; }
      if (callChip) { renderTime(callChip, false); paintCall(callChip); scheduleTick(); }
    });

    void context.listen<MicState>('mic-state', (state) => { gotEvent = true; apply(state); });
    void context.listen<string>('mic-error', (message) => showError(message));
    void context.listen<HotkeyStatus>('mic-hotkey', (status) => publishHotkey(status));

    context.invoke<MicState>('mic_state')
      .then((state) => { if (!gotEvent) apply(state); })
      .catch(() => showError('No se pudo leer el estado del micrófono.'));
    context.invoke<HotkeyStatus>('mic_hotkey_status').then(publishHotkey).catch(() => undefined);
  },

  settings(root, context) {
    root.innerHTML = `
      <div class="appearance-row mu-setting">
        <label for="mu-hotkey">Atajo activo <span class="wi-muted">Ctrl+Alt+M · silencia todos los micrófonos</span></label>
        <button id="mu-hotkey" class="wi-switch" type="button" role="switch" aria-checked="false" aria-describedby="mu-message"></button>
      </div>
      <div class="mu-message-host" id="mu-message" role="status" aria-live="polite"></div>`;
    const toggle = root.querySelector<HTMLButtonElement>('#mu-hotkey')!;
    const host = root.querySelector<HTMLElement>('#mu-message')!;
    let shown = '';
    let pending = false;

    const say = (text: string, error = false): void => {
      if (text === shown) return;
      shown = text;
      if (!text) { swapContent(host, null); return; }
      const line = document.createElement('p');
      line.className = `wi-muted mu-message${error ? ' is-error' : ''}`;
      line.textContent = text;
      swapContent(host, line);
    };

    const paint = (status: HotkeyStatus): void => {
      if (!root.isConnected) { hotkeyPainters.delete(paint); return; }
      toggle.setAttribute('aria-checked', String(status.enabled));
      say(status.error ?? '', true);
    };

    if (!context.native) {
      toggle.disabled = true;
      toggle.setAttribute('aria-checked', 'true');
      say('Solo disponible en la aplicación de Windows.');
      return;
    }

    hotkeyPainters.add(paint);
    if (hotkey) paint(hotkey);
    else context.invoke<HotkeyStatus>('mic_hotkey_status').then(publishHotkey).catch(() => say('No se pudo leer el estado del atajo.', true));

    toggle.addEventListener('click', () => {
      if (pending) return;
      pending = true;
      const next = toggle.getAttribute('aria-checked') !== 'true';
      toggle.setAttribute('aria-checked', String(next));
      toggle.setAttribute('aria-busy', 'true');
      context.invoke<HotkeyStatus>('mic_set_hotkey', { enabled: next })
        .then(publishHotkey)
        .catch((error: unknown) => {
          toggle.setAttribute('aria-checked', String(!next));
          say(typeof error === 'string' ? error : 'No se pudo cambiar el atajo.', true);
        })
        .finally(() => { pending = false; toggle.removeAttribute('aria-busy'); });
    });
  },
};

export default mic;
