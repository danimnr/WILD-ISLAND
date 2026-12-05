import { formatLongDate, formatShortDate, formatTime, untilNextMinute } from '../format';
import { morphText } from '../motion';
import { onPref } from '../prefs';
import type { Snapshot, TabHandle, TabModule } from './types';
import './home.css';

const batteryIcon = '<rect x="3" y="7" width="17" height="10" rx="2"/><path d="M23 10v4"/><rect class="battery-fill filled" x="6" y="10" width="11" height="4" rx=".5"/>';
const chargingIcon = '<path class="filled" d="m13 2-8 12h6l-1 8 9-13h-7z"/>';

const home: TabModule = {
  id: 'home',
  label: 'Inicio',
  icon: '<path d="m3 11 9-7.5L21 11"/><path d="M5.5 9.5V20h13V9.5"/><path d="M10 20v-5.5h4V20"/>',
  order: 0,
  mount(root, context): TabHandle {
    root.innerHTML = `
      <div class="home-view">
        <time class="home-clock">--:--</time>
        <time class="home-date"></time>
        <div class="home-battery" hidden></div>
      </div>`;
    const clock = root.querySelector<HTMLTimeElement>('.home-clock')!;
    const date = root.querySelector<HTMLTimeElement>('.home-date')!;
    const battery = root.querySelector<HTMLElement>('.home-battery')!;
    let timer: number | undefined;
    let visible = false;

    const tick = (): void => {
      const now = new Date();
      morphText(clock, formatTime(now));
      clock.dateTime = now.toISOString();
      morphText(date, formatShortDate(now));
      date.title = formatLongDate(now);
      clearTimeout(timer);
      if (visible) timer = window.setTimeout(tick, untilNextMinute());
    };

    const paint = (snapshot: Snapshot): void => {
      const power = snapshot.battery;
      if (!power) { battery.hidden = true; return; }
      const percent = Math.max(0, Math.min(100, Math.round(power.percent)));
      battery.hidden = false;
      battery.innerHTML = `${context.icon(power.charging ? chargingIcon : batteryIcon)}<span class="wi-num">${percent}%</span>`;
      battery.setAttribute('aria-label', `Batería al ${percent} por ciento${power.charging ? ', cargando' : ''}`);
      battery.title = power.charging ? 'Cargando' : 'Batería';
      battery.classList.toggle('low', percent <= 20 && !power.charging);
      battery.style.setProperty('--battery-level', String(percent / 100));
    };

    paint(context.snapshot());
    const unsubscribe = context.onSnapshot(paint);
    const unprefs = onPref((key) => { if (key === 'ui.hour') tick(); });
    tick();
    return {
      onShow() { visible = true; tick(); },
      onHide() { visible = false; clearTimeout(timer); },
      dispose() { unsubscribe(); unprefs(); clearTimeout(timer); },
    };
  },
};

export default home;
