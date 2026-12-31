import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { SHAPES, STRIKE, UPRIGHT, blend } from '../src/lib/crane.mjs';
import { CRANE, FINISHED, INTERRUPTED, MENU, SHOWN_STILL, TARGET, boatsAt, frame, guardAt, lineUp, interruptionAt, passTurn, progressAt } from '../src/lib/scene.mjs';

const WINDOWS = [[850, 900], [1024, 768], [1280, 720], [1366, 768], [1440, 900], [1920, 950], [1920, 1080], [2560, 1300], [3440, 1300]];
const inner = (width) => Math.min(width - 40, 1232);
const LOOP = Array.from({ length: 360 }, (_, step) => step / 20);

for (const rtl of [false, true]) {
  test(`the crane leaves room for the text and the menu, ${rtl ? 'right to left' : 'left to right'}`, () => {
    for (const [width, height] of WINDOWS) {
      const { viewBox, column } = frame({ width, height, inner: inner(width), narrow: false, rtl });
      const [x, y, across] = viewBox;
      const scale = width / across;
      const margin = (width - inner(width)) / 2;
      const [left, right] = [(CRANE.left - x) * scale, (CRANE.right - x) * scale];
      const free = rtl ? width - margin - right : left - margin;
      assert.ok(column >= 300, `${width}x${height}: the column is ${column}`);
      assert.ok(free >= column, `${width}x${height}: the crane covers the text`);
      assert.ok((CRANE.top - y) * scale >= MENU - 1, `${width}x${height}: the crane covers the menu`);
      assert.ok(left >= 0 && right <= width, `${width}x${height}: the crane is cut`);
    }
  });
}

test('a narrow window shows the whole crane', () => {
  for (const [width, height] of [[360, 480], [390, 480], [600, 480], [831, 480]]) {
    const [x, y, across] = frame({ width, height, inner: width - 40, narrow: true, rtl: false }).viewBox;
    assert.ok(x <= CRANE.left && x + across >= CRANE.right && y <= CRANE.top);
  }
});

test('only the boat without permission is stopped', () => {
  const stopped = new Set(LOOP.flatMap((time) => boatsAt(time).flatMap((boat, index) => (boat.stopped ? [index] : []))));
  assert.deepEqual([...stopped], [1]);
  assert.ok(LOOP.every((time) => boatsAt(time)[1].x <= TARGET));
  assert.ok(LOOP.some((time) => boatsAt(time)[0].flag === 1) && LOOP.some((time) => boatsAt(time)[2].flag === 1));
});

test('the crane strikes while the boat is stopped', () => {
  assert.equal(guardAt(SHOWN_STILL).strike, 1);
  assert.equal(boatsAt(SHOWN_STILL)[1].stopped, true);
  assert.ok(LOOP.filter((time) => guardAt(time).strike === 1).every((time) => boatsAt(time)[1].stopped));
});

for (const models of [1, 2, 3]) {
  test(`five programs share ${models} models in the order of the line`, () => {
    let line = lineUp(5, models);
    const served = new Set(line.running);
    for (let turn = 0; turn < 10; turn += 1) {
      const next = passTurn(line, turn);
      assert.equal(next.running.length, models);
      assert.deepEqual([...next.running, ...next.waiting].toSorted(), [0, 1, 2, 3, 4]);
      const [entered, ...others] = next.running.filter((program) => !line.running.includes(program));
      assert.equal(entered, line.waiting[0]);
      assert.equal(others.length, 0);
      served.add(entered);
      line = next;
    }
    assert.equal(served.size, 5);
  });
}

test('an interruption keeps the steps that were written down and repeats the unfinished one', () => {
  assert.deepEqual(interruptionAt(3).steps, ['done', 'done', 'now', 'todo']);
  assert.deepEqual([interruptionAt(6).phase, interruptionAt(6).light, interruptionAt(6).asleep], ['off', 0, 1]);
  assert.deepEqual(interruptionAt(6).steps, ['done', 'done', 'half', 'todo']);
  assert.deepEqual([interruptionAt(9).phase, interruptionAt(9).light, interruptionAt(9).asleep], ['back', 1, 0]);
  assert.deepEqual(interruptionAt(9).steps, ['kept', 'kept', 'half', 'todo']);
  assert.deepEqual(interruptionAt(12).steps, ['kept', 'kept', 'again', 'todo']);
  assert.deepEqual(interruptionAt(FINISHED).steps, ['kept', 'kept', 'done', 'done']);
  assert.equal(interruptionAt(FINISHED).phase, 'done');
});

test('the moment that the button shows is already the interruption', () => {
  assert.equal(interruptionAt(INTERRUPTED).phase, 'off');
  assert.deepEqual(interruptionAt(INTERRUPTED).steps, ['done', 'done', 'half', 'todo']);
});

test('each part of the interruption stays long enough to be read', () => {
  const phases = Array.from({ length: FINISHED * 10 }, (_, step) => interruptionAt(step / 10).phase);
  for (const phase of ['work', 'off', 'back', 'resume']) assert.ok(phases.filter((name) => name === phase).length >= 30, phase);
});

test('the stone falls, stays in the water and comes back in the foot', () => {
  const at = (time) => interruptionAt(time);
  assert.deepEqual([at(6).stone, at(8).stone, at(FINISHED).stone], [0, 1, 0]);
  const times = Array.from({ length: FINISHED * 50 }, (_, step) => step / 50);
  for (const time of times) {
    assert.ok(Math.abs(at(time + 0.02).stone - at(time).stone) < 0.12, `the stone jumps at ${time}`);
    if (time > 9.3) assert.equal(at(time).stone, at(time).reach);
  }
  assert.equal(at(7.3).asleep, 1, 'it sleeps until the stone reaches the water');
  assert.equal(at(7.8).asleep, 0, 'the stone wakes it');
});

test('the crane follows the chosen line with its head', () => {
  const heights = [0, 1, 2, 3, 4, 5].map((line) => blend(UPRIGHT, STRIKE, progressAt(line, 6))[5]);
  assert.deepEqual(heights, heights.toSorted((a, b) => a - b));
});

test('the symbol files are drawn with the crane of the home page', () => {
  for (const name of ['symbol', 'symbol-one-color']) {
    const file = readFileSync(new URL(`../public/brand/${name}.svg`, import.meta.url), 'utf8');
    for (const shape of ['body', 'tail', 'raised', 'standing']) assert.ok(file.includes(SHAPES[shape]), `${name} does not have the ${shape}`);
  }
});
