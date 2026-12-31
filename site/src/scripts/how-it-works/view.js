import { part, smooth } from './math.js';
import { PROCESSES, SIDES, ownerOf, slotsOf } from './steps.js';
import { filled, written } from './texts.js';

const CROSS = '<svg viewBox="0 0 24 24" aria-hidden="true"><rect x="5" y="10.500" width="14" height="9.500" rx="2"/><path d="M8 10.500V8a4 4 0 0 1 8 0v2.500"/></svg>';
const ROWS = [0, 1, 2, 3, 4];
const LANDING = 0.94;
const TEXTS = '[data-slot], .piece, small, h3, .missing, code, .caption, header, .rule span';
const LETTER_MARGIN = 0.18;

const slot = (name, attributes = '') => `<span data-slot="${name}" ${attributes}></span>`;
const piece = (own, pair, text = own.pieces[pair]) => `<button type="button" class="piece" data-pair="${pair}">${text}</button>`;

const goalMarkup = (texts, own, process) => `<div class="goal" data-process="${process}">
  <p class="state">${piece(own, 'process', process)}<span>·</span>${slot(`status.${process}`)}</p>
  <h3>${own.goals[process]}</h3>
  <p class="outcome"><span class="missing">${own.missing[process]}</span>${slot(`result.${process}`)}</p>
</div>`;

const coreMarkup = (texts) => `<div class="core">
  <span class="instruction">${slot('core.instruction')}</span>
  <span class="operation">${slot('core.operation')}</span>
  <div class="registers">${['pc', 'r1', 'r2'].map((name) => `<span>${slot(`core.${name}`)}<small>${texts.registers[name]}</small></span>`).join('')}</div>
</div>`;

const modelMarkup = () => `<div class="model">
  <div class="reading">${ROWS.map((index) => slot(`model.read.${index}`)).join('')}</div>
  <p class="reply">${slot('model.reply')}</p>
</div>`;

const memoryMarkup = (texts, own, process) => `<div class="store" data-process="${process}">
  ${piece(own, 'context', `${own.pieces.context} ${process}`)}
  <div class="saved"><small>${own.saved}</small><p>${['pc', 'r1', 'r2'].map((name) => `<span><small>${texts.registers[name]}</small>${slot(`saved.${process}.${name}`)}</span>`).join('')}</p></div>
  ${(process === 'A' ? ['price', 'shipping', 'discount'] : ['visits', 'fresh']).map((name) => `<p class="row pairs"><small>${own.names[name]}</small>${slot(`memory.${process}.${name}`, 'class="value"')}</p>`).join('')}
</div>`;

const contextMarkup = (own, process) => `<div class="store context" data-process="${process}">
  ${piece(own, 'context', `${own.pieces.context} ${process}`)} <small class="place">${own.place}</small>
  ${ROWS.map((index) => `<p class="row">${slot(`message.${process}.${index}`)}</p>`).join('')}
</div>`;

const middleMarkup = (own) => `<div class="middle">
  <div>${piece(own, 'scheduler')}${slot('turn')}${slot('queue')}</div>
  <div>${piece(own, 'cache')}${slot('cache')}</div>
  <div>${piece(own, 'log')}${slot('log')}</div>
</div>`;

const requestMarkup = (process) => `<p class="request" data-process="${process}">${slot(`gate.${process}`)}${slot(`verdict.${process}`, 'class="verdict"')}</p>`;

const sideMarkup = (side, texts) => {
  const own = texts.sides[side];
  const store = (process) => (side === 'os' ? memoryMarkup(texts, own, process) : contextMarkup(own, process));
  return `<section class="side" data-side="${side}" aria-label="${own.name}">
    <header><strong>${own.name}</strong> ${own.detail}</header>
    <div class="goals">${PROCESSES.map((process) => goalMarkup(texts, own, process)).join('')}</div>
    <div class="unit">${piece(own, 'core')}<span class="idle">${slot('idle')}</span>${side === 'os' ? coreMarkup(texts) : modelMarkup()}</div>
    <div class="stores">${store('A')}${middleMarkup(own)}${store('B')}</div>
    <div class="gate">${requestMarkup('A')}<p class="rule">${piece(own, 'permissions')}<span>${texts.rule}</span></p>${requestMarkup('B')}</div>
    <div class="files">
      <div class="file" data-file="in">${slot('file.in')}<code>${own.files.in}</code></div>
      <div class="file" data-file="out">${slot('file.out')}<code>${own.files.out}</code>${piece(own, 'driver')}</div>
      <div class="file" data-file="closed">${CROSS}<code>${own.files.closed}</code></div>
    </div>
    <p class="caption"></p>
  </section>`;
};

const shownText = (texts, side, name, value, state) => {
  if (name === 'turn') return value ? filled(texts.turnOf, { process: value }) : texts.free;
  if (name === 'idle') return ownerOf(side, state) ? '' : texts.free;
  if (name === 'cache' || name === 'log') return value === null ? texts.none : written(texts, side, value);
  if (name === 'queue') return `${texts.queue}: ${value ?? texts.nobody}`;
  if (name.startsWith('status')) return texts.status[value];
  if (name.startsWith('verdict')) return value ? texts.verdict[value] : '';
  return written(texts, side, value);
};

const linesOf = (node, origin) => {
  const range = document.createRange();
  const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
  const lines = [];
  while (walker.nextNode()) {
    const { data } = walker.currentNode;
    for (const { 0: word, index } of data.matchAll(/\S+/g)) {
      range.setStart(walker.currentNode, index);
      range.setEnd(walker.currentNode, index + word.length);
      const box = range.getBoundingClientRect();
      const last = lines.at(-1);
      if (last && Math.abs(last.top - box.top) < box.height * 0.5) {
        last.words.push(word);
        last.right = box.right;
      } else lines.push({ words: [word], top: box.top, left: box.left, right: box.right, height: box.height });
    }
  }
  return lines.map(({ words, top, left, right, height }) => ({ text: words.join(' '), x: (left + right) / 2 - origin.left, y: top + height / 2 - origin.top, width: right - left }));
};

const boxesOf = (node, origin) => {
  if (!node.textContent.trim()) return [];
  const range = document.createRange();
  range.selectNodeContents(node);
  return [...range.getClientRects()].map(({ left, right, top, bottom, height }) => ({ node, left: left - origin.left, right: right - origin.left, top: top - origin.top + height * LETTER_MARGIN, bottom: bottom - origin.top - height * LETTER_MARGIN }));
};

const middleOf = (lines) => ({
  x: (Math.min(...lines.map(({ x, width }) => x - width / 2)) + Math.max(...lines.map(({ x, width }) => x + width / 2))) / 2,
  y: (lines[0].y + lines.at(-1).y) / 2,
});

const createSide = (frame, root, texts) => {
  const side = root.dataset.side;
  const own = texts.sides[side];
  const nodes = Object.fromEntries([...root.querySelectorAll('[data-slot]')].map((node) => [node.dataset.slot, node]));
  const missing = Object.fromEntries(PROCESSES.map((process) => [process, root.querySelector(`.goal[data-process="${process}"] .missing`)]));
  const caption = root.querySelector('.caption');
  const labels = [...root.querySelectorAll(TEXTS)];
  const shown = {};
  let words = [];
  let scene = null;

  const textOf = (name, state) => {
    return shownText(texts, side, name, slotsOf(side, state)[name] ?? null, state);
  };

  const write = (name, text) => {
    if (shown[name] === text) return;
    shown[name] = text;
    const node = nodes[name];
    if (name === 'model.reply' && text) {
      node.replaceChildren(...text.split(' ').flatMap((word, index) => {
        const holder = document.createElement('span');
        holder.textContent = word;
        return index ? [' ', holder] : [holder];
      }));
      words = [...node.children];
    } else node.textContent = text;
  };

  const lastWordOf = (node, origin) => {
    const text = node.lastChild;
    const range = document.createRange();
    range.setStart(text, text.data.lastIndexOf(' ') + 1);
    range.setEnd(text, text.data.length);
    const box = range.getBoundingClientRect();
    return { x: box.left + box.width / 2 - origin.left, y: box.top + box.height / 2 - origin.top };
  };

  const measure = (name, origin) => {
    const node = nodes[name];
    const size = Number.parseFloat(getComputedStyle(node).fontSize);
    const lines = node.textContent.trim() ? linesOf(node, origin) : [];
    if (name === 'core.operation' && lines.length) return { size, lines, center: lastWordOf(node, origin) };
    const box = (name.startsWith('saved') ? node.parentElement : node).getBoundingClientRect();
    return { size, lines, center: lines.length && !name.startsWith('saved') ? middleOf(lines) : { x: box.left + box.width / 2 - origin.left, y: box.top + box.height / 2 - origin.top } };
  };

  const enter = (cue) => {
    const [before, after] = [cue.before[side], cue.after[side]];
    const moves = cue.moves[side];
    const origin = frame.getBoundingClientRect();
    const names = Object.keys(nodes);
    names.forEach((name) => write(name, textOf(name, before)));
    const sources = moves.map(({ from }) => measure(from, origin));
    const oldBoxes = labels.flatMap((node) => boxesOf(node, origin));
    names.forEach((name) => write(name, textOf(name, after)));
    const flights = moves.map((move, index) => {
      const target = measure(move.to, origin);
      const isWhole = target.lines.length > 1 || move.to.startsWith('result');
      return { ...move, text: written(texts, side, move.text), source: sources[index], target, lines: isWhole ? target.lines : null };
    });
    const newBoxes = labels.flatMap((node) => boxesOf(node, origin));
    const changes = names.filter((name) => textOf(name, before) !== textOf(name, after)).map((name) => ({ name, old: textOf(name, before), next: textOf(name, after), flight: flights.find(({ to }) => to === name), leaves: moves.some(({ from, leaves }) => leaves && from === name) }));
    names.forEach((name) => {
      nodes[name].style.opacity = 1;
      if (name.startsWith('saved')) nodes[name].previousElementSibling.style.opacity = 1;
    });
    scene = { before, after, moves: flights, changes, boxes: [...oldBoxes, ...newBoxes] };
    const [readBefore, readAfter] = [before.model?.isRead, after.model?.isRead];
    scene.isReading = Boolean(!readBefore && readAfter);
    const owner = ownerOf(side, after) ?? ownerOf(side, before);
    for (const process of PROCESSES) {
      const takesPart = cue.focus === null || owner === process || cue.focus.includes(process) || moves.some((move) => move.process === process);
      root.querySelectorAll(`.goal[data-process="${process}"], .store[data-process="${process}"]`).forEach((node) => node.classList.toggle('away', !takesPart));
    }
    names.filter((name) => name.startsWith('verdict')).forEach((name) => { nodes[name].dataset.value = after.gate[name.at(-1)]?.verdict ?? ''; });
    names.filter((name) => name.startsWith('message')).forEach((name) => nodes[name].toggleAttribute('data-stopped', shown[name] === own.values.blocked));
    return scene;
  };

  const draw = (amount) => {
    const { changes, moves, isReading, after } = scene;
    for (const { name, old, next, flight, leaves } of changes) {
      const node = nodes[name];
      if (name === 'model.reply' && next && !flight) {
        write(name, next);
        node.style.opacity = 1;
        words.forEach((word, index) => { word.style.opacity = smooth(part(amount, (index / words.length) * 0.82, (index / words.length) * 0.82 + 0.14)); });
      } else if (flight && !flight.vanishes) {
        const landed = amount >= LANDING;
        const isOld = old && !landed && amount < 0.3;
        write(name, isOld ? old : next);
        node.style.opacity = landed ? 1 : isOld ? 1 - smooth(part(amount, 0, 0.28)) : 0;
      } else {
        const isOld = amount < 0.42 && (old || !next);
        write(name, isOld ? old : next);
        const gone = leaves ? (amount > 0.02 ? 0 : 1) : 1 - smooth(part(amount, 0.1, 0.4));
        node.style.opacity = isOld ? gone : smooth(part(amount, old ? 0.42 : 0.15, old ? 0.8 : 0.6));
      }
      if (name.startsWith('saved')) node.previousElementSibling.style.opacity = node.style.opacity;
    }
    for (const process of PROCESSES) {
      const isDone = after.results[process] !== null;
      const arriving = changes.some(({ name }) => name === `result.${process}`);
      missing[process].style.opacity = isDone ? (arriving ? 1 - smooth(part(amount, 0.4, 0.75)) : 0) : 1;
    }
    if (side === 'agents') {
      ROWS.forEach((index) => {
        const node = nodes[`model.read.${index}`];
        const count = after.model.read.length || 1;
        const lit = isReading ? Math.sin(Math.PI * part(amount, (index / count) * 0.7, (index / count) * 0.7 + 0.45)) : 0;
        node.style.color = lit > 0.02 ? `color-mix(in oklab, var(--ink) ${Math.round(lit * 100)}%, var(--ink-soft))` : '';
      });
    }
    return amount > 0 && amount < LANDING ? moves.map((move) => ({ ...move, amount: amount / LANDING })) : [];
  };

  const textsNow = () => scene.boxes.map(({ node, ...box }) => ({ ...box, opacity: Number(node.style.opacity || 1) })).filter(({ opacity }) => opacity > 0);

  const tell = (id) => { caption.textContent = texts.steps[id][side]; };
  const pair = (name) => root.querySelectorAll('.piece').forEach((node) => node.toggleAttribute('data-paired', node.dataset.pair === name));

  return { side, root, enter, draw, textsNow, tell, pair };
};

export const createView = (stage, texts) => {
  stage.innerHTML = `<canvas aria-hidden="true"></canvas>${SIDES.map((side) => sideMarkup(side, texts)).join('')}`;
  const sides = [...stage.querySelectorAll('.side')].map((root) => createSide(stage, root, texts));
  return { canvas: stage.querySelector('canvas'), sides };
};
