import { prefs } from './prefs';

let timeFormatter: Intl.DateTimeFormat | undefined;
let timeKey = '';

/** HH:mm honoring the user's 12/24 h preference (default: 24 h, es-ES). */
export function formatTime(date: Date): string {
  const hour = prefs.hour();
  if (timeKey !== hour || !timeFormatter) {
    timeKey = hour;
    timeFormatter = new Intl.DateTimeFormat('es-ES', { hour: hour === '12' ? 'numeric' : '2-digit', minute: '2-digit', hour12: hour === '12' });
  }
  return timeFormatter.format(date);
}

const shortDate = new Intl.DateTimeFormat('es-ES', { weekday: 'short', day: 'numeric', month: 'short' });
const longDate = new Intl.DateTimeFormat('es-ES', { dateStyle: 'full' });

export const formatShortDate = (date: Date): string => shortDate.format(date);
export const formatLongDate = (date: Date): string => longDate.format(date);

/** Milliseconds until the next wall-clock minute (+ small margin). */
export const untilNextMinute = (): number => 60_000 - (Date.now() % 60_000) + 30;
