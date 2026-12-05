// Tool widgets: Tareas, Nota rápida, Temporizador, Cronómetro, Calculadora.
import { keyedList, morphText, swapContent } from '../../motion';
import { I, clamp, countdownText, dtf, h, pad2, pulse, ticker, uid } from './core';
import type { Def, Runtime, TickSub } from './core';

const isObject = (value: unknown): value is Record<string, unknown> => typeof value === 'object' && value !== null;

// ================================================================= Tareas
interface Task { id: string; text: string; done: boolean }
interface TodoData { tasks: Task[] }
const MAX_TASKS = 60;

export const todoDef: Def<TodoData> = {
  kind: 'todo',
  name: 'Tareas',
  desc: 'Lista de pendientes',
  icon: I.todo,
  sizes: [2, 1],
  fix(raw) {
    const tasks = isObject(raw) && Array.isArray(raw.tasks) ? raw.tasks : [];
    return {
      tasks: tasks.filter((task): task is Task => isObject(task) && typeof task.id === 'string' && typeof task.text === 'string')
        .map((task) => ({ id: task.id, text: task.text.slice(0, 200), done: task.done === true }))
        .slice(0, MAX_TASKS),
    };
  },
  mount(env): Runtime {
    const { ctx, data } = env;
    const root = h('div', 'wg-todo');
    root.innerHTML = `
      <div class="wg-todo-add">
        <input class="wi-input" type="text" maxlength="200" placeholder="Nueva tarea…" aria-label="Nueva tarea" autocomplete="off" spellcheck="false" />
        <button class="wi-icon-btn" type="button" aria-label="Añadir tarea" title="Añadir tarea">${ctx.icon(I.plus)}</button>
        <span class="wi-chip wg-todo-count wi-num" aria-label="Tareas completadas"></span>
      </div>
      <div class="wg-todo-body">
        <ul class="wg-todo-list scroll" aria-label="Tareas"></ul>
        <div class="wg-todo-empty-host"></div>
      </div>`;
    const input = root.querySelector<HTMLInputElement>('input')!;
    const addButton = root.querySelector<HTMLButtonElement>('.wi-icon-btn')!;
    const count = root.querySelector<HTMLElement>('.wg-todo-count')!;
    const listEl = root.querySelector<HTMLElement>('.wg-todo-list')!;
    const emptyHost = root.querySelector<HTMLElement>('.wg-todo-empty-host')!;
    const empty = h('p', 'wg-todo-empty wi-muted', {}, 'Sin tareas. ¡Todo al día!');

    const find = (id: string): Task | undefined => data.tasks.find((task) => task.id === id);

    const paintRow = (row: HTMLElement, task: Task): void => {
      row.dataset.done = String(task.done);
      const check = row.querySelector<HTMLElement>('.wg-task-check')!;
      check.setAttribute('aria-checked', String(task.done));
      check.setAttribute('aria-label', `${task.done ? 'Marcar como pendiente' : 'Completar'}: ${task.text}`);
    };

    const list = keyedList<Task>(listEl, {
      mode: 'list',
      key: (task) => task.id,
      create(task) {
        const row = h('li', 'wg-task');
        row.dataset.id = task.id;
        const check = h('button', 'wg-task-check', { type: 'button', role: 'checkbox' });
        check.innerHTML = ctx.icon(I.check);
        const text = h('span', 'wg-task-text wi-ellipsis', { title: task.text }, task.text);
        const del = h('button', 'wi-icon-btn wg-task-del', { type: 'button', 'aria-label': `Eliminar «${task.text}»`, title: 'Eliminar' });
        del.innerHTML = ctx.icon(I.close);
        check.addEventListener('click', () => {
          const target = find(task.id);
          if (!target) return;
          target.done = !target.done;
          render();
          env.announce(target.done ? `Completada: ${target.text}` : `Pendiente: ${target.text}`);
          void env.save();
        });
        del.addEventListener('click', () => {
          const index = data.tasks.findIndex((candidate) => candidate.id === task.id);
          if (index < 0) return;
          data.tasks.splice(index, 1);
          render();
          env.announce(`Tarea eliminada: ${task.text}`);
          void env.save();
        });
        row.append(check, text, del);
        paintRow(row, task);
        return row;
      },
      update: paintRow,
    });

    const render = (): void => {
      // Pending first; completed ones glide to the bottom.
      list.sync([...data.tasks.filter((task) => !task.done), ...data.tasks.filter((task) => task.done)]);
      const done = data.tasks.filter((task) => task.done).length;
      count.dataset.empty = String(data.tasks.length === 0);
      morphText(count, `${done}/${data.tasks.length}`);
      swapContent(emptyHost, data.tasks.length === 0 ? empty : null);
    };

    const add = (): void => {
      const text = input.value.trim();
      if (!text) { pulse(input, 'wg-shake'); return; }
      if (data.tasks.length >= MAX_TASKS) {
        pulse(input, 'wg-shake');
        env.announce(`Máximo ${MAX_TASKS} tareas.`);
        return;
      }
      const task: Task = { id: uid(), text, done: false };
      data.tasks.push(task);
      input.value = '';
      render();
      list.element(task.id)?.scrollIntoView({ block: 'nearest' });
      env.announce(`Tarea añadida: ${text}`);
      void env.save();
    };

    input.addEventListener('keydown', (event) => {
      if (event.key === 'Enter') { event.preventDefault(); add(); }
    });
    addButton.addEventListener('click', () => { add(); input.focus({ preventScroll: true }); });
    render();
    return { el: root, dispose() { list.clear(); } };
  },
};

// ================================================================= Nota rápida
interface NoteData { text: string }

export const noteDef: Def<NoteData> = {
  kind: 'note',
  name: 'Nota rápida',
  desc: 'Se guarda sola',
  icon: I.note,
  sizes: [1, 2],
  fix: (raw) => ({ text: isObject(raw) && typeof raw.text === 'string' ? raw.text.slice(0, 5000) : '' }),
  mount(env): Runtime {
    const { data } = env;
    const root = h('div', 'wg-note');
    root.innerHTML = `
      <textarea class="wg-note-area" placeholder="Escribe una nota…" aria-label="Nota rápida" maxlength="5000" spellcheck="false"></textarea>
      <span class="wg-note-status wi-muted" aria-hidden="true">Guardado</span>`;
    const area = root.querySelector<HTMLTextAreaElement>('textarea')!;
    const status = root.querySelector<HTMLElement>('.wg-note-status')!;
    area.value = data.text;
    area.addEventListener('input', () => {
      data.text = area.value;
      void env.save().then(() => pulse(status, 'wg-flash'));
    });
    // Keep Escape for the tab (leave the field) instead of the island.
    area.addEventListener('keydown', (event) => {
      if (event.key === 'Escape') { event.stopPropagation(); area.blur(); }
    });
    return { el: root };
  },
};

// ================================================================= Temporizador
interface TimerData {
  mode: 'min' | 'date';
  minutes: number;
  state: 'idle' | 'running' | 'paused' | 'done';
  endAt: number;
  total: number;
  left: number;
}

const RING = 2 * Math.PI * 21;
const PRESETS = [1, 5, 10, 15, 25, 45, 60] as const;

const localInput = (at: number): string => {
  const d = new Date(at);
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}T${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
};

export const timerDef: Def<TimerData> = {
  kind: 'timer',
  name: 'Temporizador',
  desc: 'Cuenta atrás por minutos o fecha',
  icon: I.timer,
  sizes: [1, 2],
  fix(raw) {
    const d: Record<string, unknown> = isObject(raw) ? raw : {};
    const minutes = typeof d.minutes === 'number' && Number.isFinite(d.minutes) ? clamp(Math.round(d.minutes), 1, 5999) : 5;
    const finite = (value: unknown): number => (typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 0);
    const state = d.state === 'running' || d.state === 'paused' || d.state === 'done' ? d.state : 'idle';
    const total = finite(d.total) || minutes * 60000;
    const out: TimerData = { mode: d.mode === 'date' ? 'date' : 'min', minutes, state, endAt: finite(d.endAt), total, left: Math.min(total, finite(d.left) || total) };
    if (out.state === 'running' && !out.endAt) out.state = 'idle';
    return out;
  },
  mount(env): Runtime {
    const { ctx, data } = env;
    const root = h('div', 'wg-timer');
    root.innerHTML = `
      <div class="wg-ring-wrap">
        <svg class="wg-ring" viewBox="0 0 48 48" aria-hidden="true">
          <circle class="wg-ring-bg" cx="24" cy="24" r="21"/>
          <circle class="wg-ring-fg" cx="24" cy="24" r="21" transform="rotate(-90 24 24)"/>
        </svg>
        <span class="wg-ring-icon" aria-hidden="true">${ctx.icon(I.timer, 'on-idle')}${ctx.icon(I.bell, 'on-done')}</span>
      </div>
      <div class="wg-timer-info">
        <span class="wg-timer-time wi-num"></span>
        <span class="wg-timer-label wi-muted wi-ellipsis"></span>
        <div class="wg-timer-actions">
          <button class="wi-icon-btn wg-timer-go" type="button">${ctx.icon(I.play, 'is-play')}${ctx.icon(I.pause, 'is-pause')}</button>
          <button class="wi-icon-btn wg-timer-reset" type="button" aria-label="Reiniciar" title="Reiniciar">${ctx.icon(I.reset)}</button>
          <button class="wi-icon-btn wg-timer-cfg" type="button" aria-label="Configurar" title="Configurar">${ctx.icon(I.tune)}</button>
        </div>
      </div>
      <span class="sr-only wg-timer-sr" role="status"></span>`;
    const ring = root.querySelector<SVGElement>('.wg-ring-fg')!;
    ring.style.strokeDasharray = String(RING);
    const timeEl = root.querySelector<HTMLElement>('.wg-timer-time')!;
    const labelEl = root.querySelector<HTMLElement>('.wg-timer-label')!;
    const go = root.querySelector<HTMLButtonElement>('.wg-timer-go')!;
    const reset = root.querySelector<HTMLButtonElement>('.wg-timer-reset')!;
    const cfg = root.querySelector<HTMLButtonElement>('.wg-timer-cfg')!;
    const sr = root.querySelector<HTMLElement>('.wg-timer-sr')!;
    let sub: TickSub | null = null;

    const dateLabel = (): string => `Hasta ${dtf({ day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' }).format(data.endAt)}`;

    const render = (): void => {
      const now = Date.now();
      let left = data.minutes * 60000;
      let fraction = 1;
      if (data.state === 'running') {
        left = Math.max(0, data.endAt - now);
        fraction = data.total > 0 ? left / data.total : 0;
      } else if (data.state === 'paused') {
        left = data.left;
        fraction = data.total > 0 ? left / data.total : 0;
      } else if (data.state === 'done') {
        left = 0;
        fraction = 0;
      }
      const text = countdownText(left);
      if (timeEl.textContent !== text) timeEl.textContent = text;
      timeEl.dataset.long = String(text.length > 5);
      ring.style.strokeDashoffset = String(RING * (1 - fraction));
      const label = data.state === 'idle' ? 'Preparado' : data.state === 'paused' ? 'En pausa' : data.state === 'done' ? '¡Terminado!'
        : data.mode === 'date' ? dateLabel() : 'En marcha';
      if (labelEl.textContent !== label) labelEl.textContent = label;
      const mode = data.state === 'running' && data.mode === 'date' ? 'none' : data.state === 'running' ? 'pause' : data.state === 'done' ? 'none' : 'play';
      if (root.dataset.go !== mode) {
        root.dataset.go = mode;
        go.setAttribute('aria-label', mode === 'pause' ? 'Pausar' : 'Empezar');
        go.title = mode === 'pause' ? 'Pausar' : 'Empezar';
        go.inert = mode === 'none';
      }
      root.dataset.state = data.state;
      reset.disabled = data.state === 'idle';
    };

    const syncSub = (): void => {
      if (data.state === 'running' && !sub) sub = ticker.add(tick);
      else if (data.state !== 'running' && sub) { sub.remove(); sub = null; }
    };

    function tick(at: number): void {
      if (data.state === 'running' && at >= data.endAt) {
        data.state = 'done';
        data.left = 0;
        void env.save();
        syncSub();
        render();
        pulse(root, 'wg-ring-done');
        sr.textContent = 'Cuenta atrás terminada';
        return;
      }
      render();
    }

    const apply = (): void => {
      syncSub();
      render();
      void env.save();
    };

    go.addEventListener('click', () => {
      const now = Date.now();
      if (data.state === 'running') {
        data.left = Math.max(0, data.endAt - now);
        data.state = 'paused';
      } else if (data.state === 'paused') {
        data.endAt = now + data.left;
        data.state = 'running';
      } else {
        data.total = data.minutes * 60000;
        data.left = data.total;
        data.endAt = now + data.total;
        data.mode = 'min';
        data.state = 'running';
      }
      sr.textContent = data.state === 'running' ? 'Cuenta atrás en marcha' : 'Cuenta atrás en pausa';
      apply();
    });

    reset.addEventListener('click', () => {
      data.state = 'idle';
      data.mode = 'min';
      data.total = data.minutes * 60000;
      data.left = data.total;
      data.endAt = 0;
      sr.textContent = 'Cuenta atrás reiniciada';
      apply();
    });

    cfg.addEventListener('click', () => {
      env.sheet.open('Temporizador', (close) => {
        let mode: 'min' | 'date' = 'min';
        const wrap = h('div', 'wg-cfg');
        const segmented = h('div', 'wi-segmented wg-cfg-modes', { role: 'group', 'aria-label': 'Tipo de cuenta atrás' });
        const modeButtons = new Map<'min' | 'date', HTMLButtonElement>();
        for (const [value, text] of [['min', 'Minutos'], ['date', 'Fecha y hora']] as const) {
          const button = h('button', '', { type: 'button' }, text);
          modeButtons.set(value, button);
          segmented.append(button);
        }
        const panels = h('div', 'wg-cfg-panels');

        const minutesPanel = h('div', 'wg-cfg-panel');
        const minutesInput = h('input', 'wi-input wg-cfg-minutes', { type: 'number', min: '1', max: '5999', step: '1', inputmode: 'numeric', 'aria-label': 'Minutos' });
        minutesInput.value = String(data.minutes);
        const presets = h('div', 'wg-cfg-presets');
        for (const minutes of PRESETS) {
          const chip = h('button', 'wi-chip', { type: 'button', 'aria-label': `${minutes} minutos` }, minutes >= 60 ? `${minutes / 60} h` : `${minutes} min`);
          chip.addEventListener('click', () => { minutesInput.value = String(minutes); pulse(minutesInput, 'wg-flash'); });
          presets.append(chip);
        }
        minutesPanel.append(minutesInput, presets);

        const datePanel = h('div', 'wg-cfg-panel');
        const dateInput = h('input', 'wi-input', { type: 'datetime-local', 'aria-label': 'Fecha y hora de destino' });
        const soon = Date.now() + 3600000;
        dateInput.min = localInput(Date.now());
        dateInput.value = localInput(soon - (soon % 60000));
        dateInput.addEventListener('focus', () => ctx.holdOpen('widgets-date', true));
        dateInput.addEventListener('blur', () => ctx.holdOpen('widgets-date', false));
        datePanel.append(dateInput, h('p', 'wi-muted', {}, 'Cuenta atrás hasta ese momento exacto.'));

        const error = h('p', 'wg-cfg-error', { role: 'alert' });
        const actions = h('div', 'wg-cfg-actions');
        const cancel = h('button', 'wi-btn', { type: 'button' }, 'Cancelar');
        const start = h('button', 'wi-btn primary', { type: 'button' }, 'Empezar');
        cancel.addEventListener('click', close);
        actions.append(error, cancel, start);

        const setMode = (next: 'min' | 'date'): void => {
          mode = next;
          for (const [value, button] of modeButtons) button.setAttribute('aria-pressed', String(value === next));
          error.textContent = '';
          swapContent(panels, next === 'min' ? minutesPanel : datePanel);
        };
        for (const [value, button] of modeButtons) button.addEventListener('click', () => setMode(value));
        setMode('min');

        const fail = (message: string): void => {
          error.textContent = message;
          pulse(error, 'wg-shake');
        };
        const submit = (): void => {
          const now = Date.now();
          if (mode === 'min') {
            const minutes = Number(minutesInput.value);
            if (!Number.isInteger(minutes) || minutes < 1 || minutes > 5999) { fail('Introduce entre 1 y 5999 minutos.'); return; }
            data.mode = 'min';
            data.minutes = minutes;
            data.total = minutes * 60000;
            data.endAt = now + data.total;
          } else {
            const target = new Date(dateInput.value).getTime();
            if (!Number.isFinite(target)) { fail('Elige una fecha y hora válidas.'); return; }
            if (target - now < 1000) { fail('Elige un momento futuro.'); return; }
            data.mode = 'date';
            data.total = target - now;
            data.endAt = target;
          }
          data.left = data.total;
          data.state = 'running';
          sr.textContent = 'Cuenta atrás en marcha';
          apply();
          close();
        };
        start.addEventListener('click', submit);
        wrap.addEventListener('keydown', (event) => {
          if (event.key === 'Enter' && (event.target as HTMLElement).tagName === 'INPUT') { event.preventDefault(); submit(); }
        });
        wrap.append(segmented, panels, actions);
        return wrap;
      });
    });

    syncSub();
    render();
    return {
      el: root,
      hide() { ctx.holdOpen('widgets-date', false); },
      dispose() { sub?.remove(); sub = null; },
    };
  },
};

// ================================================================= Cronómetro
interface WatchData { running: boolean; startedAt: number; elapsed: number; laps: number[] }
const MAX_LAPS = 99;

function watchParts(at: number): { main: string; tenth: string } {
  const total = Math.max(0, Math.floor(at / 100));
  const tenth = total % 10;
  const seconds = Math.floor(total / 10);
  const s = seconds % 60;
  const m = Math.floor(seconds / 60) % 60;
  const hours = Math.floor(seconds / 3600);
  return { main: hours > 0 ? `${hours}:${pad2(m)}:${pad2(s)}` : `${pad2(m)}:${pad2(s)}`, tenth: `,${tenth}` };
}

const watchText = (at: number): string => {
  const parts = watchParts(at);
  return parts.main + parts.tenth;
};

export const stopwatchDef: Def<WatchData> = {
  kind: 'stopwatch',
  name: 'Cronómetro',
  desc: 'Con vueltas',
  icon: I.stopwatch,
  sizes: [1, 2],
  fix(raw) {
    const d: Record<string, unknown> = isObject(raw) ? raw : {};
    const finite = (value: unknown): number => (typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 0);
    const laps = Array.isArray(d.laps) ? d.laps.filter((lap): lap is number => typeof lap === 'number' && Number.isFinite(lap) && lap >= 0).slice(0, MAX_LAPS) : [];
    const out: WatchData = { running: d.running === true, startedAt: finite(d.startedAt), elapsed: finite(d.elapsed), laps };
    if (out.running && !out.startedAt) out.running = false;
    return out;
  },
  mount(env): Runtime {
    const { ctx, data } = env;
    const root = h('div', 'wg-watch');
    root.innerHTML = `
      <div class="wg-watch-main">
        <div class="wg-watch-readout wi-num" role="timer" aria-live="off"><span class="wg-watch-time"></span><span class="wg-watch-tenth"></span></div>
        <span class="wg-watch-lapinfo wi-muted wi-num"></span>
        <div class="wg-watch-actions">
          <button class="wi-icon-btn wg-watch-go" type="button">${ctx.icon(I.play, 'is-play')}${ctx.icon(I.pause, 'is-pause')}</button>
          <button class="wi-icon-btn wg-watch-lap" type="button" aria-label="Vuelta" title="Vuelta">${ctx.icon(I.flag)}</button>
          <button class="wi-icon-btn wg-watch-reset" type="button" aria-label="Reiniciar" title="Reiniciar">${ctx.icon(I.reset)}</button>
        </div>
      </div>
      <ul class="wg-laps scroll" aria-label="Vueltas"></ul>`;
    const time = root.querySelector<HTMLElement>('.wg-watch-time')!;
    const tenth = root.querySelector<HTMLElement>('.wg-watch-tenth')!;
    const lapInfo = root.querySelector<HTMLElement>('.wg-watch-lapinfo')!;
    const go = root.querySelector<HTMLButtonElement>('.wg-watch-go')!;
    const lap = root.querySelector<HTMLButtonElement>('.wg-watch-lap')!;
    const reset = root.querySelector<HTMLButtonElement>('.wg-watch-reset')!;
    const lapsEl = root.querySelector<HTMLElement>('.wg-laps')!;
    let sub: TickSub | null = null;

    const total = (at: number): number => data.elapsed + (data.running ? at - data.startedAt : 0);

    interface Lap { n: number; split: number; at: number }
    const lapRows = (): Lap[] => data.laps.map((at, index) => ({ n: index + 1, split: at - (index > 0 ? data.laps[index - 1] : 0), at })).reverse();
    const laps = keyedList<Lap>(lapsEl, {
      mode: 'list',
      key: (item) => String(item.n),
      create(item) {
        const row = h('li', 'wg-lap wi-num');
        row.append(h('span', 'wg-lap-n wi-muted', {}, `V${item.n}`), h('span', 'wg-lap-split', {}, watchText(item.split)), h('span', 'wg-lap-total wi-muted', {}, watchText(item.at)));
        return row;
      },
    });

    const paintTime = (at: number): void => {
      const parts = watchParts(total(at));
      if (time.textContent !== parts.main) time.textContent = parts.main;
      if (tenth.textContent !== parts.tenth) tenth.textContent = parts.tenth;
    };

    const paint = (): void => {
      paintTime(Date.now());
      root.dataset.running = String(data.running);
      go.setAttribute('aria-label', data.running ? 'Pausar' : 'Iniciar');
      go.title = data.running ? 'Pausar' : 'Iniciar';
      lap.disabled = !data.running || data.laps.length >= MAX_LAPS;
      reset.disabled = data.running || (data.elapsed === 0 && data.laps.length === 0);
      const last = data.laps.length;
      const info = last > 0 ? `V${last} · ${watchText(data.laps[last - 1] - (last > 1 ? data.laps[last - 2] : 0))}` : '';
      if (lapInfo.textContent !== info) lapInfo.textContent = info;
      root.dataset.laps = String(last);
      laps.sync(lapRows());
    };

    const syncSub = (): void => {
      if (data.running && !sub) {
        sub = ticker.add(paintTime);
        sub.setFast(true);
      } else if (!data.running && sub) {
        sub.remove();
        sub = null;
      }
    };

    go.addEventListener('click', () => {
      const now = Date.now();
      if (data.running) {
        data.elapsed = total(now);
        data.running = false;
      } else {
        data.startedAt = now;
        data.running = true;
      }
      syncSub();
      paint();
      void env.save();
    });
    lap.addEventListener('click', () => {
      if (!data.running || data.laps.length >= MAX_LAPS) return;
      data.laps.push(total(Date.now()));
      paint();
      void env.save();
    });
    reset.addEventListener('click', () => {
      data.running = false;
      data.elapsed = 0;
      data.startedAt = 0;
      data.laps = [];
      syncSub();
      paint();
      void env.save();
    });

    syncSub();
    paint();
    return { el: root, dispose() { sub?.remove(); sub = null; laps.clear(); } };
  },
};

// ================================================================= Calculadora
interface CalcData { unused?: never }
type Op = '+' | '-' | '*' | '/';
const OP_SYMBOL: Record<Op, string> = { '+': '+', '-': '−', '*': '×', '/': '÷' };

const KEYS: ReadonlyArray<{ key: string; label: string; aria: string; kind: 'num' | 'op' | 'fn' | 'eq' }> = [
  { key: '7', label: '7', aria: '7', kind: 'num' }, { key: '8', label: '8', aria: '8', kind: 'num' }, { key: '9', label: '9', aria: '9', kind: 'num' },
  { key: '/', label: '÷', aria: 'dividir', kind: 'op' }, { key: 'C', label: 'C', aria: 'Borrar todo', kind: 'fn' },
  { key: '4', label: '4', aria: '4', kind: 'num' }, { key: '5', label: '5', aria: '5', kind: 'num' }, { key: '6', label: '6', aria: '6', kind: 'num' },
  { key: '*', label: '×', aria: 'multiplicar', kind: 'op' }, { key: 'Backspace', label: '⌫', aria: 'Borrar último dígito', kind: 'fn' },
  { key: '1', label: '1', aria: '1', kind: 'num' }, { key: '2', label: '2', aria: '2', kind: 'num' }, { key: '3', label: '3', aria: '3', kind: 'num' },
  { key: '-', label: '−', aria: 'restar', kind: 'op' }, { key: '=', label: '=', aria: 'igual', kind: 'eq' },
  { key: '0', label: '0', aria: '0', kind: 'num' }, { key: '.', label: ',', aria: 'coma decimal', kind: 'num' }, { key: '%', label: '%', aria: 'porcentaje', kind: 'fn' },
  { key: '+', label: '+', aria: 'sumar', kind: 'op' },
];

function compute(a: number, op: Op, b: number): number {
  switch (op) {
    case '+': return a + b;
    case '-': return a - b;
    case '*': return a * b;
    case '/': return b === 0 ? Number.NaN : a / b;
  }
}

function formatValue(value: number): string {
  if (!Number.isFinite(value)) return 'No definido';
  let text = String(Number(value.toPrecision(12)));
  if (text.length > 13) text = value.toExponential(5).replace(/\.?0+e/, 'e');
  return text.replace('.', ',');
}

export const calcDef: Def<CalcData> = {
  kind: 'calc',
  name: 'Calculadora',
  desc: 'Con teclado',
  icon: I.calc,
  sizes: [2],
  fix: () => ({}),
  mount(): Runtime {
    const root = h('div', 'wg-calc', { tabindex: '0', role: 'group', 'aria-label': 'Calculadora. Escribe con el teclado.' });
    const screen = h('div', 'wg-calc-screen');
    const expr = h('span', 'wg-calc-expr wi-muted wi-ellipsis wi-num');
    const out = h('output', 'wg-calc-out wi-num', { 'aria-label': 'Resultado' });
    screen.append(expr, out);
    const pad = h('div', 'wg-calc-pad');
    const buttons = new Map<string, HTMLButtonElement>();
    for (const key of KEYS) {
      const button = h('button', `wg-key ${key.kind}`, { type: 'button', 'aria-label': key.aria, tabindex: '-1' }, key.label);
      button.dataset.key = key.key;
      buttons.set(key.key, button);
      pad.append(button);
    }
    root.append(screen, pad);

    let acc: number | null = null;
    let op: Op | null = null;
    let entry = '0';
    let fresh = true;
    let error = false;
    let expression = '';

    const show = (): void => {
      const text = error ? 'No definido' : entry.replace('.', ',');
      if (out.textContent !== text) out.textContent = text;
      out.dataset.len = text.length > 11 ? 'xl' : text.length > 7 ? 'l' : 'm';
      if (expr.textContent !== expression) expr.textContent = expression;
    };

    const clear = (): void => { acc = null; op = null; entry = '0'; fresh = true; error = false; expression = ''; };
    const pristine = (): boolean => acc === null && op === null && entry === '0' && !error;

    const press = (key: string): void => {
      if (error && key !== 'C' && key !== 'Backspace') clear();
      if (/^[0-9]$/.test(key)) {
        if (fresh) { entry = key; fresh = false; }
        else if (entry.replace(/[-.]/g, '').length < 12) entry = entry === '0' ? key : entry + key;
      } else if (key === '.') {
        if (fresh) { entry = '0.'; fresh = false; }
        else if (!entry.includes('.')) entry += '.';
      } else if (key === 'C') {
        clear();
      } else if (key === 'Backspace') {
        if (error) clear();
        else if (!fresh && entry.length > 1) entry = entry.slice(0, -1);
        else { entry = '0'; fresh = true; }
      } else if (key === '%') {
        const value = Number(entry);
        const percent = acc !== null && op && (op === '+' || op === '-') ? acc * value / 100 : value / 100;
        entry = String(Number(percent.toPrecision(12)));
        fresh = false;
      } else if (key === '+' || key === '-' || key === '*' || key === '/') {
        if (acc !== null && op && !fresh) {
          const result = compute(acc, op, Number(entry));
          if (!Number.isFinite(result)) { clear(); error = true; show(); return; }
          acc = Number(result.toPrecision(12));
          entry = String(acc);
        } else if (acc === null || !op) {
          acc = Number(entry);
        }
        op = key;
        fresh = true;
        expression = `${formatValue(acc ?? 0)} ${OP_SYMBOL[key]}`;
      } else if (key === '=') {
        if (acc !== null && op) {
          const right = Number(entry);
          const result = compute(acc, op, right);
          expression = `${formatValue(acc)} ${OP_SYMBOL[op]} ${formatValue(right)} =`;
          acc = null;
          op = null;
          if (!Number.isFinite(result)) { error = true; entry = '0'; } else entry = String(Number(result.toPrecision(12)));
          fresh = true;
        }
      }
      show();
    };

    pad.addEventListener('click', (event) => {
      const button = (event.target as Element).closest<HTMLButtonElement>('.wg-key');
      if (button?.dataset.key) press(button.dataset.key);
    });

    root.addEventListener('keydown', (event) => {
      if (event.ctrlKey || event.metaKey || event.altKey) return;
      const onButton = (event.target as HTMLElement).closest('button') !== null;
      let key: string | null = null;
      if (/^[0-9]$/.test(event.key)) key = event.key;
      else if (event.key === '.' || event.key === ',') key = '.';
      else if (event.key === '+' || event.key === '-' || event.key === '*' || event.key === '/') key = event.key;
      else if (event.key === 'x' || event.key === 'X') key = '*';
      else if (event.key === '%') key = '%';
      else if (event.key === 'Backspace') key = 'Backspace';
      else if (event.key === 'Delete') key = 'C';
      else if ((event.key === 'Enter' || event.key === '=') && !(onButton && event.key === 'Enter')) key = '=';
      else if (event.key === 'Escape' && !pristine()) key = 'C';
      if (!key) return;
      event.preventDefault();
      event.stopPropagation();
      press(key);
      const button = buttons.get(key);
      if (button) pulse(button, 'is-hit');
    });

    show();
    return { el: root };
  },
};
