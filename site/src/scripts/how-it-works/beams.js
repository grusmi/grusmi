import { bend, clamp, mix, part, smooth, visibilityOver } from './math.js';

const TAU = Math.PI * 2;
const SEGMENTS = 28;
const MAX_RATIO = 2;
const GOLDEN_ANGLE = Math.PI * (3 - Math.sqrt(5));
const DOT_GAP = 13;
const LEVELS = [{ strands: 34, sparks: 60, ratio: 2 }, { strands: 22, sparks: 32, ratio: 1.5 }, { strands: 14, sparks: 16, ratio: 1 }];
const SLOW_FRAME = 21;
const FRAMES_TO_JUDGE = 24;
const OPENING = 13;
const PERIOD = 14;

const noise = (seed) => {
  const value = Math.sin(seed * 127.1 + 311.7) * 43758.5453;
  return value - Math.floor(value);
};

const boxIn = (origin, node) => {
  const box = node.getBoundingClientRect();
  const [left, top] = [box.left - origin.left, box.top - origin.top];
  return { left, top, right: left + box.width, bottom: top + box.height, width: box.width, height: box.height, x: left + box.width / 2, y: top + box.height / 2 };
};

const routeOf = (knots) => {
  const legs = knots.slice(1).map((knot, index) => {
    const from = knots[index];
    const pull = Math.hypot(knot.x - from.x, knot.y - from.y) * 0.46;
    const [out, into] = [from.heading ?? [0, -1], knot.heading ?? [0, -1]];
    return (amount) => bend(from, knot, { x: from.x + out[0] * pull, y: from.y + out[1] * pull }, { x: knot.x - into[0] * pull, y: knot.y - into[1] * pull }, amount);
  });
  return (amount) => {
    const scaled = clamp(amount) * legs.length;
    const index = Math.min(legs.length - 1, Math.floor(scaled));
    return legs[index](scaled - index);
  };
};

const sampled = (route) => Array.from({ length: SEGMENTS + 1 }, (_, index) => {
  const amount = index / SEGMENTS;
  const [before, after] = [route(Math.max(0, amount - 0.01)), route(Math.min(1, amount + 0.01))];
  const length = Math.hypot(after.x - before.x, after.y - before.y) || 1;
  return { ...route(amount), normal: { x: -(after.y - before.y) / length, y: (after.x - before.x) / length } };
});

const widthAt = (widths, amount) => {
  const scaled = clamp(amount) * (widths.length - 1);
  const index = Math.min(widths.length - 2, Math.floor(scaled));
  return mix(widths[index], widths[index + 1], smooth(scaled - index));
};

const colorsOf = (stage) => {
  const probe = document.createElement('i');
  stage.append(probe);
  const read = (name) => {
    probe.style.color = `var(${name})`;
    const channels = getComputedStyle(probe).color.match(/[\d.]+/g).slice(0, 3).join(' ');
    return (alpha) => `rgb(${channels} / ${alpha})`;
  };
  const colors = { A: [read('--process-a-start'), read('--process-a-end')], B: [read('--process-b-start'), read('--process-b-end')], line: read('--ink'), ground: read('--paper'), ink: read('--ink')(1), stop: read('--state-stopped') };
  probe.remove();
  return colors;
};

const zoneOf = (name) => {
  if (name.startsWith('core') || name.startsWith('model')) return 'unit';
  if (name.startsWith('memory') || name.startsWith('saved') || name.startsWith('message')) return 'store';
  return name.split('.')[0];
};

const PATHS = {
  'store unit': [['load', 1]],
  'unit store': [['load', -1]],
  'unit gate': [['load', -1], ['down', 1]],
  'store gate': [['down', 1]],
  'gate file.in': [['reach', 1]],
  'gate file.out': [['write', 1]],
  'file.in store': [['reach', -1], ['down', -1]],
  'gate unit': [['down', -1], ['load', 1]],
  'gate store': [['down', -1]],
  'unit result': [['leave', 1]],
};

const pathOf = ({ from, to }) => {
  const [start, end] = [zoneOf(from), zoneOf(to)];
  if (start === 'unit' && end === 'unit') return [];
  return PATHS[`${start === 'file' ? from : start} ${end === 'file' ? to : end}`];
};

const createSide = (stage, view, look) => {
  const { root, side } = view;
  let places = {};
  let bundles = {};
  let dots = [];
  let texts = [];

  const layout = (origin) => {
    const find = (selector) => boxIn(origin, root.querySelector(selector));
    const own = boxIn(origin, root);
    const unit = find('.unit');
    const gate = find('.gate');
    const line = gate.top + gate.height * 0.5;
    const sides = Object.fromEntries(['A', 'B'].map((process) => {
      const mirror = process === 'A' ? 1 : -1;
      const store = find(`.store[data-process="${process}"]`);
      const goal = find(`.goal[data-process="${process}"] .outcome`);
      const outer = process === 'A' ? own.left : own.right;
      const edge = process === 'A' ? unit.left : unit.right;
      const room = Math.abs(edge - outer);
      const column = outer + mirror * own.width * 0.155;
      const file = find(`.file[data-file="${process === 'A' ? 'in' : 'closed'}"]`);
      const out = find('.file[data-file="out"]');
      const rule = find('.rule');
      const routes = {
        load: routeOf([{ x: outer + mirror * room * 0.42, y: store.top - 3 }, { x: edge + mirror * 6, y: unit.top + unit.height * 0.6, heading: [mirror, -0.12] }]),
        leave: routeOf([{ x: edge + mirror * 6, y: unit.top + unit.height * 0.36, heading: [-mirror, -0.1] }, { x: outer + mirror * room * 0.5, y: goal.bottom - 4, heading: [0, -1] }]),
        down: routeOf([{ x: column, y: store.bottom + 2, heading: [0, 1] }, { x: column, y: line, heading: [0, 1] }]),
        reach: routeOf([{ x: column, y: line, heading: [0, 1] }, { x: file.x, y: file.top - 1, heading: [0, 1] }]),
        ...(process === 'A' ? { write: routeOf([{ x: column, y: line, heading: [0, 1] }, { x: Math.min(out.left, rule.left) - 14, y: rule.bottom - 2, heading: [mirror, 0] }]) } : {}),
      };
      return [process, { routes, column, mirror, file }];
    }));
    places = { own, unit, line, sides, scale: own.width / 640 };
    const { scale } = places;
    const widths = { load: [12, 26, 30, unit.height * 0.24], leave: [unit.height * 0.2, 24, 18, 10], down: [26, 20, 8], reach: [8, 20, 24, 10], write: [8, 16, 12, 6] };
    bundles = Object.fromEntries(['A', 'B'].flatMap((process) => Object.entries(sides[process].routes).map(([name, route], index) => [`${process}.${name}`, {
      process, route, points: sampled(route), seed: index * 7 + (process === 'A' ? 1 : 50),
      widths: widths[name].map((width) => width * Math.min(1, scale * 1.05)),
    }])));
    bundles['B.reach'].isStopped = true;
    bundles['B.reach'].widths = [30, 14, 10].map((width) => width * Math.min(1, scale));
    dots = side === 'os' ? lattice(unit) : cloud(unit);
    texts = [...root.querySelectorAll('.unit [data-slot], .unit .piece, .registers small')];
  };

  const lattice = ({ width, height, left, top }) => {
    const [columns, rows] = [Math.floor(width / DOT_GAP), Math.floor(height / DOT_GAP)];
    const inset = { x: (width - (columns - 1) * DOT_GAP) / 2, y: (height - (rows - 1) * DOT_GAP) / 2 };
    return Array.from({ length: columns * rows }, (_, index) => {
      const [column, row] = [index % columns, Math.floor(index / columns)];
      return { x: left + inset.x + column * DOT_GAP, y: top + inset.y + row * DOT_GAP, order: (column / columns + row / rows) / 2 };
    });
  };

  const cloud = ({ width, height, x, y }) => {
    const count = Math.round((width * height) / (DOT_GAP * DOT_GAP * 0.92));
    return Array.from({ length: count }, (_, index) => {
      const reach = Math.sqrt((index + 0.5) / count);
      const turn = index * GOLDEN_ANGLE;
      const [cos, sin] = [Math.cos(turn), Math.sin(turn)];
      const round = 1 / (Math.abs(cos) ** 3.2 + Math.abs(sin) ** 3.2) ** (1 / 3.2);
      return { x: x + cos * reach * round * width * 0.5, y: y + sin * reach * round * height * 0.5, order: reach };
    });
  };

  const veil = (origin) => {
    const boxes = texts.filter((node) => node.textContent.trim()).map((node) => boxIn(origin, node));
    dots.forEach((dot) => {
      const near = Math.min(20, ...boxes.map((box) => Math.max(box.left - dot.x, dot.x - box.right, box.top - dot.y, dot.y - box.bottom)));
      dot.veil = smooth(clamp((near - 2) / 9));
    });
  };

  const strandAt = ({ points, widths, seed }, strand, strands, turn, index) => {
    const { x, y, normal } = points[index];
    const amount = index / SEGMENTS;
    const place = (strand / (strands - 1) - 0.5) * 2;
    const drift = Math.sin(TAU * (turn + noise(strand + seed * 40)) + amount * 5 + strand * 0.35) * 0.3;
    const offset = (place * 0.8 + drift) * widthAt(widths, amount);
    return { x: x + normal.x * offset, y: y + normal.y * offset };
  };

  const drawBundle = (context, bundle, { strands, sparks }, weight, turn, direction = 1) => {
    if (weight < 0.02) return;
    const [first, last] = [bundle.points[0], bundle.points[SEGMENTS]];
    const paint = context.createLinearGradient(first.x, first.y, last.x, last.y);
    const [start, end] = look[bundle.process];
    const [firstStop, lastStop] = bundle.isStopped ? [1, 0.1] : [0.15, 0.15];
    paint.addColorStop(0, start(firstStop));
    paint.addColorStop(0.2, start(1));
    paint.addColorStop(0.8, end(1));
    paint.addColorStop(1, end(lastStop));
    const mist = context.createLinearGradient(first.x, first.y, last.x, last.y);
    mist.addColorStop(0, start(0));
    mist.addColorStop(0.35, start(1));
    mist.addColorStop(0.65, end(1));
    mist.addColorStop(1, end(0));
    context.strokeStyle = mist;
    for (const [wide, alpha] of [[2.4, 0.03], [1.5, 0.045], [0.8, 0.06]]) {
      context.globalAlpha = alpha * weight * look.glow;
      context.lineWidth = Math.max(...bundle.widths) * wide;
      context.beginPath();
      bundle.points.forEach(({ x, y }) => context.lineTo(x, y));
      context.stroke();
    }
    context.strokeStyle = paint;
    for (let strand = 0; strand < strands; strand += 1) {
      context.globalAlpha = weight * mix(look.faint, look.strong, noise(strand * 3 + bundle.seed));
      context.lineWidth = mix(0.7, 1.6, noise(strand * 7 + bundle.seed));
      context.beginPath();
      for (let index = 0; index <= SEGMENTS; index += 1) {
        const { x, y } = strandAt(bundle, strand, strands, turn, index);
        context.lineTo(x, y);
      }
      context.stroke();
    }
    for (let spark = 0; spark < sparks; spark += 1) {
      const pace = 4 + Math.floor(noise(spark + bundle.seed * 9) * 6);
      const run = (noise(spark * 5 + bundle.seed) + turn * pace) % 1;
      const amount = direction > 0 ? run : 1 - run;
      const index = Math.min(SEGMENTS - 1, Math.floor(amount * SEGMENTS));
      const [from, to] = [strandAt(bundle, spark % strands, strands, turn, index), strandAt(bundle, spark % strands, strands, turn, index + 1)];
      const rest = amount * SEGMENTS - index;
      context.globalAlpha = weight * Math.sin(Math.PI * run);
      context.fillStyle = (amount > 0.5 ? end : start)(1);
      context.beginPath();
      context.arc(mix(from.x, to.x, rest), mix(from.y, to.y, rest), mix(1, 2.3, noise(spark * 11)), 0, TAU);
      context.fill();
    }
  };

  const drawIdle = (context, level) => {
    Object.values(bundles).forEach((bundle) => drawBundle(context, bundle, { strands: Math.round(level.strands * 0.6), sparks: 0 }, bundle.isStopped ? 0.55 : look.idle, 0));
  };

  const drawLine = (context, { verdicts }) => {
    const { own, line, sides } = places;
    const { A, B } = sides;
    context.globalAlpha = 0.9;
    context.strokeStyle = look.line(1);
    context.lineWidth = 1.75;
    context.beginPath();
    context.moveTo(own.left, line);
    context.lineTo(A.column - OPENING, line);
    context.moveTo(A.column + OPENING, line);
    context.lineTo(own.right, line);
    context.stroke();
    if (verdicts.A > 0) {
      context.globalAlpha = verdicts.A;
      context.strokeStyle = look.A[0](1);
      context.lineWidth = 3;
      context.beginPath();
      context.arc(A.column, line, OPENING, -Math.PI / 2, -Math.PI / 2 + TAU * verdicts.A);
      context.stroke();
    }
    const reach = mix(26, 44, verdicts.B);
    context.globalAlpha = mix(0.75, 1, verdicts.B);
    context.strokeStyle = look.stop(1);
    context.lineWidth = mix(3, 5.5, verdicts.B);
    context.lineCap = 'round';
    context.beginPath();
    context.moveTo(B.column - reach, line);
    context.lineTo(B.column + reach, line);
    context.stroke();
  };

  const drawDots = (context, { owner, activity, wave }) => {
    const [start, end] = owner ? look[owner] : [look.line, look.line];
    const [calm, faded] = [look.line(1), mix(0.24, 0.42, activity)];
    context.fillStyle = calm;
    const lit = [];
    context.globalAlpha = faded;
    context.beginPath();
    for (const dot of dots) {
      const pulse = wave === null ? 0 : side === 'os' ? Math.exp(-(((dot.order - wave * 1.4 + 0.2) / 0.1) ** 2)) : (0.5 + 0.5 * Math.sin(dot.order * 9 - wave * 16)) ** 3;
      const bright = Math.max(pulse * activity, 0);
      if (dot.veil < 0.05) continue;
      if (bright > 0.12) lit.push({ dot, bright });
      else {
        const radius = 1.15 * dot.veil;
        context.moveTo(dot.x + radius, dot.y);
        context.arc(dot.x, dot.y, radius, 0, TAU);
      }
    }
    context.fill();
    lit.forEach(({ dot, bright }, index) => {
      context.globalAlpha = mix(0.4, 1, bright) * dot.veil;
      context.fillStyle = (index % 3 ? start : end)(1);
      context.beginPath();
      context.arc(dot.x, dot.y, mix(1.2, 2.7, bright), 0, TAU);
      context.fill();
    });
  };

  const trackOf = (move) => {
    const spans = pathOf(move).map(([name, direction]) => {
      const { route } = bundles[`${move.process}.${name}`];
      return (amount) => route(direction > 0 ? amount : 1 - amount);
    });
    return (amount) => {
      const scaled = clamp(amount) * spans.length;
      const index = Math.min(spans.length - 1, Math.floor(scaled));
      return spans[index](scaled - index);
    };
  };

  const middleOf = (points) => {
    const [across, down] = ['x', 'y'].map((axis) => points.map((point) => point[axis]));
    return { x: (Math.min(...across) + Math.max(...across)) / 2, y: (Math.min(...down) + Math.max(...down)) / 2 };
  };

  const blockAt = (flights, amount) => {
    const [source, target] = [middleOf(flights.map((move) => move.source.center)), middleOf(flights.map((move) => move.target.center))];
    if (!pathOf(flights[0]).length) return { source, target, x: mix(source.x, target.x, amount), y: mix(source.y, target.y, amount) };
    const track = trackOf(flights[0]);
    const [begin, finish, point] = [track(0), track(1), track(amount)];
    const [leaving, landing] = [1 - smooth(part(amount, 0, 0.24)), smooth(part(amount, 0.7, 1))];
    return {
      source,
      target,
      x: point.x + (source.x - begin.x) * leaving + (target.x - finish.x) * landing,
      y: point.y + (source.y - begin.y) * leaving + (target.y - finish.y) * landing,
    };
  };

  const fontOf = (size) => `650 ${size}px "Atkinson Hyperlegible Next Variable", sans-serif`;

  const linesOf = (context, move, block, amount) => {
    const size = mix(move.source.size, move.vanishes ? move.source.size : move.target.size, amount);
    const center = {
      x: block.x + mix(move.source.center.x - block.source.x, move.target.center.x - block.target.x, amount),
      y: block.y + mix(move.source.center.y - block.source.y, move.target.center.y - block.target.y, amount),
    };
    const ratio = size / move.target.size;
    context.font = fontOf(size);
    return (move.lines ?? [{ text: move.text, ...move.target.center }]).map((line) => {
      const { width, actualBoundingBoxAscent: above, actualBoundingBoxDescent: below, fontBoundingBoxAscent: high, fontBoundingBoxDescent: low } = context.measureText(line.text);
      const [x, y] = [center.x + (line.x - move.target.center.x) * ratio, center.y + (line.y - move.target.center.y) * ratio + (high - low) / 2];
      return { move, size, text: line.text, x, y, left: x - width / 2, right: x + width / 2, top: y - above, bottom: y + below };
    });
  };

  const drawFlights = (context, flights, written) => {
    if (!flights.length) return;
    const { own } = places;
    const amount = smooth(clamp(flights[0].amount));
    const block = blockAt(flights, amount);
    context.textAlign = 'center';
    context.lineJoin = 'round';
    const lines = flights.flatMap((move) => linesOf(context, move, block, amount));
    const [left, right] = [Math.min(...lines.map((line) => line.left)), Math.max(...lines.map((line) => line.right))];
    const shift = Math.max(0, own.left - left) - Math.max(0, right - own.right);
    lines.forEach((line) => {
      line.x += shift;
      line.left += shift;
      line.right += shift;
    });
    for (const move of flights) {
      const ownLines = lines.filter((line) => line.move === move);
      const visibility = Math.min(...ownLines.map((line) => visibilityOver(line, written)));
      const alpha = visibility * (move.vanishes ? 1 - smooth(part(amount, 0.75, 1)) : 1);
      if (alpha < 0.02) continue;
      for (const { text, size, x, y } of ownLines) {
        context.globalAlpha = alpha;
        context.font = fontOf(size);
        context.lineWidth = size * 0.42;
        context.strokeStyle = look.ground(0.92);
        context.strokeText(text, x, y);
        context.fillStyle = move.isError ? look.stop(1) : look[move.process][look.isDark ? 0 : 1](1);
        context.fillText(text, x, y);
      }
    }
  };

  const activeOf = (flights) => {
    const active = {};
    for (const move of flights) {
      const legs = pathOf(move);
      legs.forEach(([name, direction], index) => {
        const local = clamp(move.amount * legs.length - index + 0.35, 0, 1.6);
        const weight = smooth(clamp(local * 3)) * (1 - smooth(clamp((local - 1.2) / 0.4)));
        const key = `${move.process}.${name}`;
        if (!active[key] || active[key].weight < weight) active[key] = { weight, direction };
      });
    }
    return active;
  };

  const draw = (context, level, { flights, written, activity, wave, owner, verdicts, turn, active }) => {
    context.globalCompositeOperation = look.blend;
    for (const [name, { weight, direction }] of Object.entries(active)) drawBundle(context, bundles[name], level, weight, turn, direction);
    if (verdicts.B > 0) drawBundle(context, bundles['B.reach'], level, verdicts.B * 0.8, turn, -1);
    context.globalCompositeOperation = 'source-over';
    drawDots(context, { owner, activity, wave });
    drawLine(context, { verdicts });
    drawFlights(context, flights, written);
  };

  return { layout, veil, draw, drawIdle, activeOf };
};

export const createBeams = (stage, { canvas, sides }, isDark) => {
  const context = canvas.getContext('2d');
  if (!context) return { layout: () => {}, veil: () => {}, draw: () => {} };
  const look = { ...colorsOf(stage), isDark, ...(isDark ? { glow: 1.4, blend: 'lighter', faint: 0.2, strong: 0.75, idle: 0.2 } : { glow: 1.5, blend: 'source-over', faint: 0.4, strong: 0.95, idle: 0.24 }) };
  const drawn = sides.map((view) => createSide(stage, view, look));
  const idle = document.createElement('canvas');
  let level = 0;
  let ratio = 1;
  let gaps = [];
  let last = 0;

  const layout = () => {
    ratio = Math.min(devicePixelRatio, MAX_RATIO, LEVELS[level].ratio);
    for (const surface of [canvas, idle]) {
      surface.width = Math.round(stage.clientWidth * ratio);
      surface.height = Math.round(stage.clientHeight * ratio);
    }
    const origin = stage.getBoundingClientRect();
    const quiet = idle.getContext('2d');
    quiet.setTransform(ratio, 0, 0, ratio, 0, 0);
    quiet.lineCap = 'butt';
    quiet.lineJoin = 'round';
    drawn.forEach((side) => {
      side.layout(origin);
      side.drawIdle(quiet, LEVELS[level]);
    });
  };

  const veil = () => {
    const origin = stage.getBoundingClientRect();
    drawn.forEach((side) => side.veil(origin));
  };

  const watchPace = (isMoving) => {
    const now = performance.now();
    if (isMoving && now - last < 400) gaps.push(now - last);
    last = now;
    if (gaps.length < FRAMES_TO_JUDGE) return;
    const typical = gaps.sort((a, b) => a - b)[FRAMES_TO_JUDGE / 2];
    gaps = [];
    if (typical < SLOW_FRAME || level === LEVELS.length - 1) return;
    level += 1;
    layout();
    veil();
  };

  const draw = (scenes, turn, isMoving) => {
    watchPace(isMoving);
    context.setTransform(1, 0, 0, 1, 0, 0);
    context.clearRect(0, 0, canvas.width, canvas.height);
    context.globalAlpha = 1;
    context.drawImage(idle, 0, 0);
    context.setTransform(ratio, 0, 0, ratio, 0, 0);
    context.lineJoin = 'round';
    context.lineCap = 'butt';
    drawn.forEach((side, index) => side.draw(context, LEVELS[level], { ...scenes[index], written: sides[index].textsNow(), turn: (turn / PERIOD) % 1, active: side.activeOf(scenes[index].flights) }));
  };

  return { layout, veil, draw, levelNow: () => level };
};
