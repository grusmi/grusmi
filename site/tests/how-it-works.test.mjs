import assert from 'node:assert/strict';
import { test } from 'node:test';
import { bend, gapBetween, visibilityOver } from '../src/scripts/how-it-works/math.js';
import { PROCESSES, QUANTUM_TURNS, SIDES, STEPS, TIMELINE, slotsOf } from '../src/scripts/how-it-works/steps.js';
import { catalogOf, languages } from '../src/lib/languages.mjs';
import { filled, textsFrom, written } from '../src/scripts/how-it-works/texts.js';

const LANGUAGES = languages.map(({ code }) => code);
const TEXTS = Object.fromEntries(LANGUAGES.map((code) => [code, textsFrom(catalogOf(code))]));

const frames = TIMELINE.flat();
const at = (id) => TIMELINE[STEPS.findIndex((step) => step.id === id)];
const endOf = (id) => at(id).at(-1).after;

test('every move leaves from something and lands on a slot', () => {
  for (const { before, after, moves } of frames) {
    for (const side of SIDES) {
      const [from, to] = [slotsOf(side, before[side]), slotsOf(side, after[side])];
      for (const move of moves[side]) {
        const isBorn = ['core.instruction', 'core.r1', 'gate.A'].includes(move.from);
        assert.ok(from[move.from] !== null || isBorn, `${side} ${move.from}`);
        assert.ok(move.to in to, `${side} ${move.to}`);
        if (!move.vanishes) assert.notEqual(to[move.to], null, `${side} ${move.to}`);
      }
    }
  }
});

test('every step moves both sides', () => {
  STEPS.slice(1).forEach((step) => SIDES.forEach((side) => assert.ok(step.beats.some((beat) => beat[side]), `${step.id} ${side}`)));
});

test('both processes reach their result, B after its block', () => {
  const order = STEPS.map(({ id }) => id);
  assert.ok(order.indexOf('refuse') < order.indexOf('finish'));
  for (const side of SIDES) {
    assert.equal(endOf('refuse')[side].results.B, null);
    assert.equal(endOf('finish')[side].results.B, '@result.B');
    assert.equal(endOf('save')[side].results.A, '@result.A');
    assert.deepEqual(endOf('save')[side].status, { A: 'done', B: 'done' });
  }
});

test('the numbers of the core are computed', () => {
  assert.equal(endOf('work').os.core.r1, 45);
  assert.equal(endOf('finish').os.memory.B.visits, 128);
  assert.equal(endOf('save').os.files.out, 35);
});

test('the registers of A leave and return untouched', () => {
  const saved = endOf('switch').os.saved.A;
  assert.deepEqual(saved, { pc: 5, r1: 45, r2: 5 });
  const { pc, r1, r2 } = endOf('back').os.core;
  assert.deepEqual({ pc, r1, r2 }, saved);
});

test('the context of A stays in the daemon while B has the model', () => {
  const [before, during] = [endOf('ask').agents, endOf('switch').agents];
  assert.deepEqual(during.messages.A, before.messages.A);
  assert.deepEqual(during.model.read, during.messages.B);
});

test('the model receives the whole context on every turn and keeps nothing', () => {
  const sent = frames.filter(({ moves }) => moves.agents.some(({ to }) => to.startsWith('model.read')));
  assert.equal(sent.length, 4);
  for (const { after } of sent) assert.deepEqual(after.agents.model.read, after.agents.messages[after.agents.model.owner]);
  assert.deepEqual(endOf('save').agents.model.read, []);
});

test('what no line names is blocked and never reaches a file', () => {
  for (const side of SIDES) {
    const verdicts = at('refuse').map(({ after }) => after[side].gate.B?.verdict);
    assert.ok(verdicts.includes('denied'));
    assert.ok(at('refuse').every(({ moves }) => moves[side].every(({ to }) => !to.startsWith('file.'))));
  }
});

test('nobody has two places at once and nobody passes the quantum', () => {
  for (const { after } of frames) {
    for (const side of SIDES) {
      const { status, queue } = after[side];
      assert.ok(PROCESSES.filter((process) => status[process] === 'running').length <= 1);
      for (const process of queue) assert.equal(status[process], 'ready');
    }
    assert.ok(after.agents.turns <= QUANTUM_TURNS);
  }
});

test('every value is written in every language', () => {
  for (const language of LANGUAGES) {
    for (const { after, moves } of frames) {
      for (const side of SIDES) {
        const values = [...Object.values(slotsOf(side, after[side])), ...moves[side].map(({ text }) => text)];
        for (const value of values) assert.ok(!/undefined|@/.test(`${written(TEXTS[language], side, value)}`), `${language} ${side} ${value}`);
      }
    }
    assert.deepEqual(Object.keys(TEXTS[language].steps).sort(), STEPS.map(({ id }) => id).sort());
  }
});

test('a bent path starts and ends on its places', () => {
  const [from, to] = [{ x: 0, y: 0 }, { x: 10, y: 20 }];
  assert.deepEqual([0, 1].map((amount) => bend(from, to, { x: 5, y: -8 }, { x: 9, y: 4 }, amount)), [from, to]);
});

test('a moving value is hidden over a text and shown when it is clear of it', () => {
  const text = { left: 0, right: 40, top: 0, bottom: 10, opacity: 1 };
  const valueAt = (top) => ({ left: 10, right: 30, top, bottom: top + 10 });
  assert.equal(gapBetween(valueAt(14), text), 4);
  assert.equal(visibilityOver(valueAt(5), [text]), 0);
  assert.equal(visibilityOver(valueAt(30), [text]), 1);
  assert.equal(visibilityOver(valueAt(5), [{ ...text, opacity: 0 }]), 1);
  assert.equal(visibilityOver(valueAt(5), []), 1);
});

test('keys become nested texts and values keep their dots', () => {
  assert.deepEqual(textsFrom({ 'home.start': 'x', 'how.queue': 'queue', 'how.sides.os.values.code.A.1': 'load' }), { queue: 'queue', sides: { os: { values: { 'code.A.1': 'load' } } } });
});

test('holes are filled and the unknown ones stay', () => {
  assert.equal(filled('Step {{step}} of {{total}} {{other}}', { step: 0, total: 12 }), 'Step 0 of 12 {{other}}');
});
