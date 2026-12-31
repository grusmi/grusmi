import { ASLEEP, DROP, STRIKE, UPRIGHT, blend, headOf, legOf, mix, neckOf } from '../lib/crane.mjs';
import { FINISHED, INTERRUPTED, SHOWN_STILL, TURN, boatsAt, frame, guardAt, idleAt, lineUp, interruptionAt, passTurn, progressAt } from '../lib/scene.mjs';

type Attributes = Record<string, string | number>;
type Step = (time: number) => void;

const one = <T extends Element>(selector: string, root: ParentNode = document) => root.querySelector<T>(selector)!;
const all = <T extends Element>(selector: string, root: ParentNode = document) => [...root.querySelectorAll<T>(selector)];
const set = (element: Element, attributes: Attributes) => {
  for (const [name, value] of Object.entries(attributes)) element.setAttribute(name, String(value));
};

const narrow = matchMedia('(width < 52rem)');
const calm = matchMedia('(prefers-reduced-motion: reduce)');
const home = one<HTMLElement>('.home');
const rtl = getComputedStyle(home).direction === 'rtl';

let paused = calm.matches;
let last = performance.now();
const onScreen = new Set<Element>();
const animations: { element: Element; step: Step; time: number }[] = [];
const watcher = new IntersectionObserver((entries) => {
  for (const { target, isIntersecting } of entries) isIntersecting ? onScreen.add(target) : onScreen.delete(target);
});

function animate(element: Element, step: Step) {
  watcher.observe(element);
  animations.push({ element, step, time: 0 });
}

function tick(now: number) {
  const elapsed = Math.min(0.05, (now - last) / 1000);
  last = now;
  if (paused) return;
  for (const animation of animations) {
    if (onScreen.has(animation.element)) animation.step((animation.time += elapsed));
  }
  requestAnimationFrame(tick);
}

function craneIn(root: Element) {
  const part = (name: string) => one<SVGElement>(`[data-part="${name}"]`, root);
  const [neck, head, eye, upper, stone, leg] = ['neck', 'head', 'eye', 'upper', 'stone', 'leg'].map(part) as SVGElement[];
  return {
    hold({ stone: drop, reach }: { stone: number; reach: number }) {
      stone!.setAttribute('transform', `translate(0 ${drop * DROP})`);
      leg!.setAttribute('d', legOf(reach));
    },
    pose(pose: number[], { breath, blink }: { breath: number; blink: number }) {
      neck!.setAttribute('d', neckOf(pose));
      head!.setAttribute('transform', headOf(pose));
      eye!.setAttribute('ry', String(3.6 * blink));
      upper!.setAttribute('transform', `translate(0 ${breath})`);
    },
  };
}

function startHero() {
  const hero = one<HTMLElement>('[data-hero]');
  const scene = one<SVGSVGElement>('[data-scene]');
  const inner = one<HTMLElement>('[data-inner]');
  const guard = craneIn(one('[data-guard]'));
  const splash = one('[data-splash]');
  const [rings, glints, reeds, stars] = ['rings', 'glints', 'reeds', 'stars'].map((name) => [...one(`[data-${name}]`).children] as SVGElement[]);
  const words = [...all<HTMLElement>('header.header :is(a, button, select)'), ...all<HTMLElement>(':is(h1 span, p, a, button)', hero)];
  const boats = all<SVGGElement>('.boat').map((boat) => {
    const text = one<SVGTextElement>('text', boat);
    return { boat, text, hull: one('.boat-hull', boat), flag: boat.querySelector('.boat-flag'), asked: text.textContent ?? '', stopped: text.dataset.stopped ?? '' };
  });

  function measure({ text, hull, flag }: (typeof boats)[number]) {
    const height = narrow.matches ? 56 : 46;
    const half = text.getComputedTextLength() / 2 + 16;
    hull.setAttribute('d', `M${-half - 22} ${-height}H${half + 22}L${half} 8H${-half}Z`);
    flag?.setAttribute('d', `M${half - 8} ${-height}V${-height - 42}L${half + 26} ${-height - 29}L${half - 3} ${-height - 16}V${-height}Z`);
  }

  function clearStars() {
    const boxes = words.map((word) => word.getBoundingClientRect());
    for (const star of stars!) {
      star.style.display = '';
      const { left, right, top, bottom } = star.getBoundingClientRect();
      const isNear = boxes.some((box) => right > box.left - 12 && left < box.right + 12 && bottom > box.top - 12 && top < box.bottom + 12);
      star.style.display = isNear ? 'none' : '';
    }
  }

  function layout() {
    const { viewBox, column } = frame({ width: scene.clientWidth, height: scene.clientHeight, inner: inner.clientWidth, narrow: narrow.matches, rtl });
    scene.setAttribute('viewBox', viewBox.join(' '));
    if (column) inner.style.setProperty('--column', `${column}px`);
    boats.forEach(measure);
    requestAnimationFrame(clearStars);
  }

  function step(time: number) {
    boatsAt(time).forEach(({ x, y, tilt, flag, stopped, sink }, index) => {
      const item = boats[index]!;
      set(item.boat, { transform: `translate(${x} ${y}) rotate(${tilt})`, opacity: 1 - sink });
      item.flag?.setAttribute('opacity', String(flag));
      if (item.boat.classList.toggle('stopped', stopped) !== (item.text.textContent === item.stopped)) {
        item.text.textContent = stopped ? item.stopped : item.asked;
        measure(item);
      }
    });
    const { strike, splash: wave } = guardAt(time);
    const pose = blend(UPRIGHT, STRIKE, strike);
    pose[4]! += Math.sin(time * 0.7) * 5 * (1 - strike);
    guard.pose(pose, idleAt(time));
    set(splash, wave === null ? { opacity: 0 } : { rx: 60 + wave * 150, ry: 8 + wave * 18, opacity: 1 - wave });
    rings!.forEach((ring, index) => {
      const grown = (time * 0.3 + index * 0.5) % 1;
      set(ring, { rx: 14 + grown * 75, ry: 3 + grown * 11, opacity: (1 - grown) * 0.7 });
    });
    glints!.forEach((glint, index) => glint.setAttribute('transform', `translate(${Math.sin(time + index * 1.9) * 14} 0)`));
    reeds!.forEach((reed, index) => {
      const [x, height] = [Number(reed.dataset.x), Number(reed.dataset.height)];
      reed.setAttribute('d', `M${x} 905Q${x} ${905 - height * 0.6} ${x + 14 + Math.sin(time * 0.9 + index) * 9} ${905 - height}`);
    });
  }

  new ResizeObserver(layout).observe(scene);
  document.fonts.ready.then(layout);
  layout();
  step(paused ? SHOWN_STILL : 0);
  animate(hero, step);
}

function startReader() {
  const program = one('[data-program]');
  const buttons = all<HTMLButtonElement>('button', program);
  const answers = all<HTMLElement>('[data-answer]');
  const crane = craneIn(one('[data-reader]'));
  const FIRST = 1;
  let shown = FIRST;
  let goal = progressAt(FIRST, buttons.length);
  let look = goal;
  let isTouched = false;

  function pose(time: number) {
    look = paused ? goal : look + (goal - look) * 0.09;
    const next = blend(UPRIGHT, STRIKE, look);
    next[6] = mix(6, -22, look / 0.72);
    crane.pose(next, idleAt(time));
  }

  function select(index: number) {
    shown = index;
    goal = progressAt(index, buttons.length);
    buttons.forEach((button, at) => button.setAttribute('aria-pressed', String(at === index)));
    answers.forEach((answer, at) => (answer.hidden = at !== index));
    if (paused) pose(1);
  }

  buttons.forEach((button, index) => {
    const choose = () => {
      isTouched = true;
      select(index);
    };
    for (const event of ['click', 'focus', 'pointerenter']) button.addEventListener(event, choose);
  });
  pose(1);
  animate(program, (time) => {
    pose(time);
    const next = (FIRST + Math.floor(time / 3.2)) % buttons.length;
    if (!isTouched && next !== shown) select(next);
  });
}

function startFlock() {
  const sky = one<HTMLElement>('[data-sky]');
  const birds = all<HTMLElement>('.bird', sky);
  const models = all<HTMLElement>('[data-model]', sky);
  const amounts = one<HTMLFieldSetElement>('[data-amounts]');
  const chosen = () => Number(one<HTMLInputElement>('input:checked', amounts).value);
  const MODELS = [[[0.1, 0.24]], [[0.05, 0.02], [0.17, 0.5]], [[0.03, 0], [0.03, 0.52], [0.25, 0.26]]];
  const LINE = [[0.5, 0.27], [0.62, 0], [0.64, 0.55], [0.79, 0.27]];
  let line = lineUp(birds.length, chosen());
  let turn = 0;

  const evenly = (across: number, count: number) => Array.from({ length: count }, (_, index) => [across, (index + 0.5) / count - 0.125]);

  function put(element: HTMLElement, [across, down]: number[]) {
    const x = Math.min(across! * sky.clientWidth, sky.clientWidth - birds[0]!.offsetWidth - 8);
    element.style.transform = `translate(${x}px, ${down! * sky.clientHeight + 30}px)`;
  }

  function arrange() {
    const { running, waiting } = line;
    const places = narrow.matches ? evenly(0.04, running.length) : MODELS[running.length - 1]!;
    const queue = narrow.matches ? evenly(0.6, waiting.length) : LINE;
    models.forEach((model, slot) => {
      model.hidden = slot >= running.length;
      if (!model.hidden) put(model, places[slot]!);
    });
    birds.forEach((bird, program) => {
      const slot = running.indexOf(program);
      const place = slot < 0 ? waiting.indexOf(program) : slot;
      bird.classList.toggle('running', slot >= 0);
      for (const label of all('[data-place]', bird)) label.textContent = String(place + 1);
      put(bird, (slot < 0 ? queue : places)[place]!);
    });
  }

  sky.classList.add('flying');
  amounts.hidden = false;
  amounts.addEventListener('change', () => {
    line = lineUp(birds.length, chosen());
    arrange();
  });
  new ResizeObserver(arrange).observe(sky);
  arrange();
  animate(sky, (time) => {
    const next = Math.floor(time / TURN);
    if (next === turn) return;
    line = passTurn(line, turn);
    turn = next;
    arrange();
  });
}

function startInterruption() {
  const section = one<HTMLElement>('[data-interrupted]');
  const picture = one('[data-sleeper]');
  const ripple = one('[data-ripple]');
  const snore = one('[data-snore]');
  const board = one<HTMLElement>('[data-phases]');
  const phases = all<HTMLElement>('[data-phase]', board);
  const list = one<HTMLElement>('[data-steps]');
  const items = all<HTMLElement>('li', list);
  const again = one<HTMLButtonElement>('[data-interrupt]');
  const crane = craneIn(picture);
  let began = 0;
  let clock = 0;

  function show(time: number) {
    const { phase, steps, asleep, light, stone, reach, splash } = interruptionAt(time);
    crane.pose(blend(UPRIGHT, ASLEEP, asleep), { breath: Math.sin(time * 2) * mix(2, 4, asleep), blink: asleep > 0.5 ? 0.1 : idleAt(time).blink });
    crane.hold({ stone, reach });
    set(ripple, splash === null ? { opacity: 0 } : { rx: 20 + splash * 160, ry: 4 + splash * 30, opacity: 1 - splash });
    snore.setAttribute('opacity', String(asleep > 0.9 ? 1 : 0));
    [...snore.children].forEach((letter, index) => {
      const rise = (time * 0.45 + index / 3) % 1;
      set(letter, { x: 640 + rise * 70, y: 205 - rise * 110, opacity: Math.sin(rise * Math.PI) });
    });
    section.style.setProperty('--light', String(light));
    board.dataset.now = phase;
    for (const element of phases) element.hidden = element.dataset.phase !== phase;
    items.forEach((item, index) => {
      const state = steps[index]!;
      if (item.dataset.state === state) return;
      item.dataset.state = state;
      one('small', item).textContent = list.dataset[state] ?? '';
    });
  }

  show(paused ? FINISHED : 0);
  again.hidden = false;
  again.addEventListener('click', () => {
    began = clock - INTERRUPTED;
    show(INTERRUPTED);
    if (paused) setPaused(false);
  });
  animate(picture, (time) => {
    clock = time;
    show(time - began);
  });
}

const pause = one<HTMLButtonElement>('[data-pause]');
const labels = [pause.ariaLabel ?? '', pause.dataset.resume ?? ''] as const;

function setPaused(value: boolean) {
  const starts = paused && !value;
  paused = value;
  home.classList.toggle('still', value);
  pause.ariaLabel = pause.title = labels[value ? 1 : 0];
  if (!starts) return;
  last = performance.now();
  requestAnimationFrame(tick);
}

startHero();
startReader();
startFlock();
startInterruption();
pause.hidden = false;
pause.addEventListener('click', () => setPaused(!paused));
calm.addEventListener('change', () => setPaused(calm.matches));
setPaused(paused);
if (!paused) requestAnimationFrame(tick);
