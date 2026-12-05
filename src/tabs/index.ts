import type { TabModule } from './types';
// REGISTER-IMPORTS (one line per feature, keep alphabetical; example: import music from './music';)
import clipboard from './clipboard';
import controls from './controls';
import mic from './mic';
import music from './music';
import notifications from './notifications';
import reminders from './reminders';
import shelf from './shelf';
import tools from './tools';
import widgets from './widgets';

export const modules: TabModule[] = [
  // REGISTER-MODULES (one line per feature, e.g. `music,`)
  clipboard,
  controls,
  mic,
  music,
  notifications,
  reminders,
  shelf,
  tools,
  widgets,
];
