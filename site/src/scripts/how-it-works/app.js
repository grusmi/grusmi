import { createBeams } from './beams.js';
import { clamp, part, smooth } from './math.js';
import { PROCESSES, STEPS, TIMELINE, ownerOf } from './steps.js';
import { PAIRS, filled } from './texts.js';
import { createView } from './view.js';

const LONGEST_FRAME = 0.1;
const REST = 1.1;
const WORDS_PER_SECOND = 6.5;

const root = document.querySelector('[data-how]');
const texts = JSON.parse(root.querySelector('[data-texts]').textContent);
const find = (name) => root.querySelector(`[data-part="${name}"]`);
const stage = find('stage');
const page = document.documentElement;
const calm = matchMedia('(prefers-reduced-motion: reduce)');

const state = {
  step: 0,
  time: 0,
  speed: 1,
  isPlaying: false,
  isShowing: false,
  pair: null,
};

let view = null;
let beams = null;
let scenes = [];
let cue = null;
let request = 0;
let lastTick = 0;
let clock = 0;

const isDark = () => page.dataset.theme === 'dark';
const motionOf = (step) => TIMELINE[step].reduce((sum, { seconds }) => sum + seconds, 0);
const wordsOf = (step) => {
  const { os, agents, difference } = texts.steps[STEPS[step].id];
  return `${os} ${agents} ${difference}`.split(' ').length;
};
const lengthOf = (step) => Math.max(motionOf(step) + REST, wordsOf(step) / WORDS_PER_SECOND);

const frameAt = (time) => {
  const frames = TIMELINE[state.step];
  let start = 0;
  for (const [index, frame] of frames.entries()) {
    if (time < start + frame.seconds || index === frames.length - 1) return { index, frame, amount: clamp((time - start) / frame.seconds) };
    start += frame.seconds;
  }
  return null;
};

const verdictsAt = (side, frame, amount) => Object.fromEntries(PROCESSES.map((process) => {
  const [before, after] = [frame.before[side].gate[process]?.verdict, frame.after[side].gate[process]?.verdict];
  if (after) return [process, before ? 1 : smooth(part(amount, 0.1, 0.6))];
  return [process, before ? 1 - smooth(part(amount, 0.5, 1)) : 0];
}));

const sceneOf = (side, frame, amount, flights) => {
  const [before, after] = [ownerOf(side, frame.before[side]), ownerOf(side, frame.after[side])];
  const entering = smooth(part(amount, 0.6, 1));
  const leaving = 1 - smooth(part(amount, 0, 0.6));
  const activity = before && after ? 1 : after ? entering : before ? leaving : 0;
  const isWorking = side === 'os'
    ? frame.after.os.core.operation !== null && frame.before.os.core.operation === null
    : (frame.after.agents.model.isRead && !frame.before.agents.model.isRead) || (frame.after.agents.model.reply && !frame.before.agents.model.reply);
  return { flights, activity, owner: after ?? before, wave: isWorking ? amount : null, verdicts: verdictsAt(side, frame, amount) };
};

const draw = () => {
  const { index, frame, amount } = frameAt(state.time);
  const key = `${state.step}.${index}`;
  if (cue !== key) {
    cue = key;
    view.sides.forEach((side) => side.enter({ ...frame, focus: STEPS[state.step].focus }));
    beams.veil();
  }
  scenes = view.sides.map((side) => sceneOf(side.side, frame, amount, side.draw(amount)));
  beams.draw(scenes, clock, state.isPlaying || state.isShowing);
  const bars = find('timeline').querySelectorAll('button');
  bars.forEach((bar, step) => bar.style.setProperty('--played', step < state.step ? 1 : step > state.step ? 0 : clamp(state.time / lengthOf(step)).toFixed(3)));
};

const note = () => {
  find('note-name').textContent = `${state.pair ? texts.pair : texts.difference}:`;
  find('note').textContent = state.pair ? texts.pairs[state.pair] : texts.steps[STEPS[state.step].id].difference;
  view.sides.forEach((side) => side.pair(state.pair));
};

const tell = ({ isSpoken = false } = {}) => {
  const { id } = STEPS[state.step];
  const { title, os, agents, difference } = texts.steps[id];
  find('count').textContent = `${state.step + 1}/${STEPS.length}`;
  find('step-title').textContent = title;
  view.sides.forEach((side) => side.tell(id));
  find('timeline').querySelectorAll('button').forEach((bar, step) => (step === state.step ? bar.setAttribute('aria-current', 'step') : bar.removeAttribute('aria-current')));
  if (isSpoken) find('spoken').textContent = `${title}. ${texts.sides.os.name}: ${os} ${texts.sides.agents.name}: ${agents} ${difference}`;
  note();
};

const isAtEnd = () => state.step === STEPS.length - 1 && state.time >= lengthOf(state.step);

const showPlaying = () => {
  const button = find('play');
  button.dataset.state = state.isPlaying ? 'playing' : 'paused';
  button.setAttribute('aria-label', texts.controls[state.isPlaying ? 'pause' : 'play']);
};

const advance = (seconds) => {
  clock += seconds;
  state.time += seconds * state.speed;
  if (state.isShowing && state.time >= motionOf(state.step)) {
    state.time = motionOf(state.step);
    state.isShowing = false;
  }
  if (!state.isPlaying || state.time < lengthOf(state.step)) return;
  if (state.step === STEPS.length - 1) {
    state.time = lengthOf(state.step);
    state.isPlaying = false;
    showPlaying();
    return;
  }
  state.step += 1;
  state.time = 0;
  tell();
};

const tick = (now) => {
  const seconds = Math.min((now - lastTick) / 1000, LONGEST_FRAME);
  lastTick = now;
  advance(seconds);
  draw();
  request = state.isPlaying || state.isShowing ? requestAnimationFrame(tick) : 0;
};

const wake = () => {
  if (request || !(state.isPlaying || state.isShowing)) return;
  lastTick = performance.now();
  request = requestAnimationFrame(tick);
};

const setPlaying = (isPlaying) => {
  if (isPlaying && isAtEnd()) {
    state.step = 0;
    state.time = 0;
    tell();
  }
  state.isPlaying = isPlaying;
  state.isShowing = false;
  showPlaying();
  wake();
};

const goTo = (step) => {
  state.step = clamp(step, 0, STEPS.length - 1);
  state.time = calm.matches && !state.isPlaying ? motionOf(state.step) : 0;
  state.isShowing = !state.isPlaying && !calm.matches;
  tell({ isSpoken: true });
  draw();
  wake();
};

const labelControls = () => {
  find('timeline').innerHTML = STEPS.map(({ id }, step) => `<li><button type="button" data-step="${step}" aria-label="${filled(texts.controls.step, { step: step + 1, total: STEPS.length })}: ${texts.steps[id].title}" title="${texts.steps[id].title}">${step + 1}</button></li>`).join('');
  showPlaying();
};

const refit = () => {
  cue = null;
  const { frame } = frameAt(state.time);
  view.sides.forEach((side) => side.enter({ ...frame, focus: STEPS[state.step].focus }));
  beams.layout();
  draw();
};

const build = () => {
  labelControls();
  view = createView(stage, texts);
  beams = createBeams(stage, view, isDark());
  tell();
  refit();
};

const showPair = (target) => {
  const pair = target?.closest?.('[data-pair]')?.dataset.pair ?? null;
  if (pair === state.pair) return;
  state.pair = PAIRS.includes(pair) ? pair : null;
  note();
};

find('play').addEventListener('click', () => setPlaying(!state.isPlaying));
find('previous').addEventListener('click', () => goTo(state.step - 1));
find('next').addEventListener('click', () => goTo(state.step + 1));
find('speed').addEventListener('change', ({ target }) => { state.speed = Number(target.value); });
find('timeline').addEventListener('click', ({ target }) => {
  const step = target.closest('[data-step]')?.dataset.step;
  if (step) goTo(Number(step));
});
stage.addEventListener('pointerover', ({ target }) => showPair(target));
stage.addEventListener('pointerleave', () => showPair(null));
stage.addEventListener('focusin', ({ target }) => showPair(target));
stage.addEventListener('focusout', () => showPair(null));
new MutationObserver(build).observe(page, { attributeFilter: ['data-theme'] });
root.addEventListener('keydown', (event) => {
  if (event.ctrlKey || event.metaKey || event.altKey || event.target.matches('select')) return;
  const actions = { ArrowRight: () => goTo(state.step + 1), ArrowLeft: () => goTo(state.step - 1), Home: () => goTo(0), End: () => goTo(STEPS.length - 1) };
  if (event.key === ' ' && !event.target.matches('button')) actions[' '] = () => setPlaying(!state.isPlaying);
  if (!actions[event.key]) return;
  event.preventDefault();
  actions[event.key]();
});

await Promise.all(['640 1rem "Atkinson Hyperlegible Next Variable"', '500 1rem "Atkinson Hyperlegible Mono Variable"'].map((font) => document.fonts.load(font)));
build();
new ResizeObserver(refit).observe(stage);
if (calm.matches) {
  state.time = motionOf(state.step);
  draw();
} else setPlaying(true);
root.dataset.ready = 'true';
