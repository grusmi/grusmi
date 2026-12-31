export const CRANE = { left: 775, right: 1275, top: 248 };
export const MENU = 96;
export const WATER = 745;
export const TARGET = 870;
export const TURN = 2.6;
export const FINISHED = 15;

const FLOOR = 855;
const NARROW = { center: 975, width: 640, height: 695, floor: 895 };
const LOOP = 18;
const SPEED = 190;
const START = -420;
const DEPARTURES = [-3, 2, 8.4];
const OPENING = 6.2;
const HIT = DEPARTURES[1] + (TARGET - START) / SPEED;
export const INTERRUPTED = 3.6;
const BACK = 7.6;
const RESUMED = 11;
const WRITTEN = [0.8, 1.8, 13, 14.2];

export const SHOWN_STILL = HIT - OPENING + 0.6;

const clamp = (value) => Math.min(1, Math.max(0, value));
const ease = (value) => clamp(value) ** 2 * (3 - 2 * clamp(value));
const between = (time, from, to) => ease((time - from) / (to - from));
const inLoop = (time) => (time + OPENING) % LOOP;

export function frame({ width, height, inner, narrow, rtl }) {
  if (narrow) {
    const scale = Math.min(width / NARROW.width, height / NARROW.height);
    return { viewBox: [NARROW.center - width / scale / 2, NARROW.floor - height / scale, width / scale, height / scale] };
  }
  const margin = (width - inner) / 2;
  const span = CRANE.right - CRANE.left;
  const scale = Math.min((height - MENU) / (FLOOR - CRANE.top), (inner * 0.5) / span);
  const x = rtl ? CRANE.left - margin / scale : CRANE.right + (margin - width) / scale;
  return { viewBox: [x, FLOOR - height / scale, width / scale, height / scale], column: inner - span * scale - 24 };
}

export function boatsAt(time) {
  const now = inLoop(time);
  return DEPARTURES.map((departure, index) => {
    const free = START + SPEED * (now - departure);
    const stopped = index === 1 && free >= TARGET;
    const sink = stopped ? between(now, HIT + 1.5, HIT + 2.7) : 0;
    const push = stopped ? between(now, HIT, HIT + 0.3) * 7 : 0;
    return {
      x: stopped ? TARGET : free,
      y: WATER + 4 + Math.sin(time * 2 + index) * 3 + sink * 75,
      tilt: Math.sin(time * 1.7 + index) * 1.3 - push,
      flag: index === 1 ? 0 : between(free, 1020, 1110),
      stopped,
      sink,
    };
  });
}

export function guardAt(time) {
  const now = inLoop(time);
  return {
    strike: between(now, HIT - 0.38, HIT) - between(now, HIT + 1.7, HIT + 2.5),
    splash: now < HIT ? null : clamp((now - HIT) / 1.2),
  };
}

export const idleAt = (time) => ({ breath: Math.sin(time * 1.6) * 2.5, blink: time % 4.3 < 0.14 ? 0.1 : 1 });

export function lineUp(programs, models) {
  const line = Array.from({ length: programs }, (_, program) => program);
  return { running: line.slice(0, models), waiting: line.slice(models) };
}

export function passTurn({ running, waiting }, turn) {
  const slot = turn % running.length;
  const [next, ...others] = waiting;
  return { running: running.with(slot, next), waiting: [...others, running[slot]] };
}

export const progressAt = (line, lines) => (line / (lines - 1)) * 0.72;

function phaseAt(time) {
  if (time < INTERRUPTED) return 'work';
  if (time < BACK) return 'off';
  if (time < RESUMED) return 'back';
  return time < WRITTEN[3] ? 'resume' : 'done';
}

function stepAt(time, index) {
  const isWritten = time >= WRITTEN[index];
  if (isWritten) return WRITTEN[index] < INTERRUPTED && time >= BACK ? 'kept' : 'done';
  if (index > 0 && time < WRITTEN[index - 1]) return 'todo';
  if (index !== 2 || time < INTERRUPTED) return 'now';
  return time < RESUMED ? 'half' : 'again';
}

const DROPPED = BACK - 0.25;
const GRABBED = BACK + 1.7;

export function interruptionAt(time) {
  const reach = between(time, GRABBED - 0.8, GRABBED) - between(time, GRABBED + 0.1, GRABBED + 1);
  return {
    phase: phaseAt(time),
    steps: WRITTEN.map((_, index) => stepAt(time, index)),
    asleep: between(time, INTERRUPTED + 0.3, INTERRUPTED + 2) - between(time, DROPPED, DROPPED + 0.35),
    light: 1 - between(time, INTERRUPTED, INTERRUPTED + 1) + between(time, DROPPED, DROPPED + 0.9),
    stone: time < GRABBED ? clamp((time - DROPPED + 0.45) / 0.45) ** 2 : reach,
    reach,
    splash: time < DROPPED ? null : clamp((time - DROPPED) / 1.4),
  };
}
