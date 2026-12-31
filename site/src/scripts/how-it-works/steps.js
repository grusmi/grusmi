export const SIDES = ['os', 'agents'];
export const PROCESSES = ['A', 'B'];
export const QUANTUM_TURNS = 4;

export const INSTRUCTIONS = {
  A: [
    { op: 'load', register: 'r1', address: 'price' },
    { op: 'load', register: 'r2', address: 'shipping' },
    { op: 'add' },
    { op: 'read', file: 'in', address: 'discount' },
    { op: 'load', register: 'r2', address: 'discount' },
    { op: 'sub' },
    { op: 'write', file: 'out' },
    { op: 'exit' },
  ],
  B: [
    { op: 'load', register: 'r1', address: 'visits' },
    { op: 'load', register: 'r2', address: 'fresh' },
    { op: 'add' },
    { op: 'read', file: 'closed', address: 'key' },
    { op: 'store', address: 'visits' },
    { op: 'exit' },
  ],
};

export const FILE_READERS = { in: ['A'], out: ['A'], closed: [] };
export const AGENT_FILES = { A: ['in'], B: ['ledger'] };

const OPERATIONS = { add: { sign: '+', run: (left, right) => left + right }, sub: { sign: '−', run: (left, right) => left - right } };
const REGISTERS = ['pc', 'r1', 'r2'];
const EMPTY_CORE = { owner: null, pc: null, r1: null, r2: null, instruction: null, operation: null };
const EMPTY_MODEL = { owner: null, read: [], isRead: false, reply: null };

export const INITIAL_STATE = {
  os: {
    queue: ['A', 'B'],
    status: { A: 'ready', B: 'ready' },
    core: EMPTY_CORE,
    cache: null,
    memory: { A: { price: 40, shipping: 5, discount: null }, B: { visits: 127, fresh: 1 } },
    saved: { A: { pc: 1, r1: 0, r2: 0 }, B: { pc: 3, r1: 127, r2: 1 } },
    gate: { A: null, B: null },
    files: { in: '@datum', out: null },
    log: null,
    results: { A: null, B: null },
  },
  agents: {
    queue: ['A', 'B'],
    status: { A: 'ready', B: 'ready' },
    model: EMPTY_MODEL,
    cache: null,
    turns: 0,
    messages: { A: ['@task.A', '@question'], B: ['@task.B', '@ask.ledger', '@ledger'] },
    alreadyRead: { A: 0, B: 1 },
    gate: { A: null, B: null },
    files: { in: '@datum', out: null },
    log: null,
    results: { A: null, B: null },
  },
};

const without = (list, item) => list.filter((entry) => entry !== item);
const move = (from, to, text, process, options = {}) => ({ from, to, text: String(text), process, ...options });
const after = (state, moves = []) => ({ state, moves });
const statusOf = (state, process, status) => ({ ...state.status, [process]: status });
const current = ({ core }) => INSTRUCTIONS[core.owner][core.pc - 2];
const instructionKey = (process, pc) => `@code.${process}.${pc}`;
const fetched = (state) => {
  const { owner, pc } = state.core;
  return { ...state, core: { ...state.core, pc: pc + 1, instruction: instructionKey(owner, pc), operation: null } };
};

const os = {
  dispatch: (process) => (state) => after(
    { ...state, queue: without(state.queue, process), status: statusOf(state, process, 'running'), core: { ...EMPTY_CORE, owner: process, ...state.saved[process] }, saved: { ...state.saved, [process]: null } },
    REGISTERS.map((name) => move(`saved.${process}.${name}`, `core.${name}`, `@register.${name} ${state.saved[process][name]}`, process, { leaves: true })),
  ),
  load: () => (before) => {
    const state = fetched(before);
    const { owner } = state.core;
    const { register, address } = current(state);
    const value = state.memory[owner][address];
    return after({ ...state, cache: `@name.${address} ${value}`, core: { ...state.core, [register]: value } }, [move(`memory.${owner}.${address}`, `core.${register}`, value, owner)]);
  },
  operate: () => (before) => {
    const state = fetched(before);
    const { r1, r2 } = state.core;
    const { sign, run } = OPERATIONS[current(state).op];
    return after({ ...state, core: { ...state.core, operation: `${r1} ${sign} ${r2} = ${run(r1, r2)}` } });
  },
  writeBack: () => (state) => {
    const { r1, r2, owner } = state.core;
    const result = OPERATIONS[current(state).op].run(r1, r2);
    return after({ ...state, core: { ...state.core, r1: result } }, [move('core.operation', 'core.r1', result, owner)]);
  },
  ask: () => (before) => {
    const state = fetched(before);
    const { owner, instruction } = state.core;
    return after({ ...state, gate: { ...state.gate, [owner]: { text: instruction, verdict: null } } }, [move('core.instruction', `gate.${owner}`, instruction, owner)]);
  },
  judge: () => (state) => {
    const { owner } = state.core;
    const { op, file } = current(state);
    const verdict = FILE_READERS[file].includes(owner) ? 'allowed' : 'denied';
    const log = op === 'write' ? '@log.write' : state.log;
    return after({ ...state, log, gate: { ...state.gate, [owner]: { ...state.gate[owner], verdict } } });
  },
  startReading: () => (state) => {
    const { owner } = state.core;
    return after({ ...state, status: statusOf(state, owner, 'waiting'), gate: { ...state.gate, [owner]: null } }, [move(`gate.${owner}`, 'file.in', state.gate[owner].text, owner, { leaves: true, vanishes: true })]);
  },
  save: () => (state) => {
    const { owner, pc, r1, r2 } = state.core;
    const registers = { pc, r1, r2 };
    return after(
      { ...state, core: EMPTY_CORE, saved: { ...state.saved, [owner]: registers } },
      REGISTERS.map((name) => move(`core.${name}`, `saved.${owner}.${name}`, `@register.${name} ${registers[name]}`, owner, { leaves: true })),
    );
  },
  refuse: () => (state) => {
    const { owner } = state.core;
    return after({ ...state, core: { ...state.core, r2: '@error' }, gate: { ...state.gate, [owner]: null } }, [move(`gate.${owner}`, 'core.r2', '@error', owner, { isError: true, leaves: true })]);
  },
  deliver: (process) => (state) => after(
    { ...state, memory: { ...state.memory, [process]: { ...state.memory[process], discount: 10 } } },
    [move('file.in', `memory.${process}.discount`, 10, process)],
  ),
  wake: (process) => (state) => after({ ...state, queue: [...state.queue, process], status: statusOf(state, process, 'ready') }),
  store: () => (before) => {
    const state = fetched(before);
    const { owner, r1 } = state.core;
    const { address } = current(state);
    return after({ ...state, memory: { ...state.memory, [owner]: { ...state.memory[owner], [address]: r1 } } }, [move('core.r1', `memory.${owner}.${address}`, r1, owner)]);
  },
  show: () => (state) => {
    const { owner } = state.core;
    return after({ ...state, results: { ...state.results, [owner]: `@result.${owner}` } }, [move('core.r1', `result.${owner}`, `@result.${owner}`, owner)]);
  },
  write: () => (state) => {
    const { owner, r1 } = state.core;
    return after({ ...state, gate: { ...state.gate, [owner]: null }, files: { ...state.files, out: r1 } }, [move(`gate.${owner}`, 'file.out', r1, owner, { leaves: true })]);
  },
  finish: () => (state) => after({ ...state, status: statusOf(state, state.core.owner, 'done'), core: EMPTY_CORE }),
};

const send = (state, process, turns) => {
  const messages = state.messages[process];
  return after({
    ...state,
    queue: without(state.queue, process),
    status: statusOf(state, process, 'running'),
    turns,
    cache: `@cached ${state.alreadyRead[process]} ${messages.length}`,
    alreadyRead: { ...state.alreadyRead, [process]: messages.length },
    model: { ...EMPTY_MODEL, owner: process, read: messages },
  }, messages.map((text, index) => move(`message.${process}.${index}`, `model.read.${index}`, text, process)));
};

const withMessage = (state, process, text) => ({ ...state.messages, [process]: [...state.messages[process], text] });

const agents = {
  dispatch: (process) => (state) => send(state, process, 1),
  sendAgain: () => (state) => send(state, state.model.owner, state.turns + 1),
  read: () => (state) => after({ ...state, model: { ...state.model, isRead: true } }),
  reply: (text) => (state) => after({ ...state, model: { ...state.model, reply: text } }),
  keep: () => (state) => {
    const { owner, reply } = state.model;
    return after({ ...state, messages: withMessage(state, owner, reply) }, [move('model.reply', `message.${owner}.${state.messages[owner].length}`, reply, owner)]);
  },
  ask: () => (state) => {
    const { owner, reply } = state.model;
    return after({ ...state, gate: { ...state.gate, [owner]: { text: reply, verdict: null } } }, [move(`message.${owner}.${state.messages[owner].length - 1}`, `gate.${owner}`, reply, owner)]);
  },
  judge: (process, file) => (state) => {
    const isAllowed = file === 'out' || AGENT_FILES[process].includes(file);
    return after({ ...state, log: isAllowed ? `@log.${file}` : '@log.blocked', gate: { ...state.gate, [process]: { ...state.gate[process], verdict: isAllowed ? 'allowed' : 'denied' } } });
  },
  startReading: () => (state) => {
    const { owner } = state.model;
    return after({ ...state, status: statusOf(state, owner, 'waiting'), gate: { ...state.gate, [owner]: null } }, [move(`gate.${owner}`, 'file.in', state.gate[owner].text, owner, { leaves: true, vanishes: true })]);
  },
  leave: () => (state) => after({ ...state, model: EMPTY_MODEL, turns: 0, cache: null }),
  refuse: () => (state) => {
    const { owner } = state.model;
    return after({ ...state, messages: withMessage(state, owner, '@blocked'), gate: { ...state.gate, [owner]: null } }, [move(`gate.${owner}`, `message.${owner}.${state.messages[owner].length}`, '@blocked', owner, { isError: true, leaves: true })]);
  },
  deliver: (process) => (state) => after({ ...state, messages: withMessage(state, process, state.files.in) }, [move('file.in', `message.${process}.${state.messages[process].length}`, state.files.in, process)]),
  wake: (process) => (state) => after({ ...state, queue: [...state.queue, process], status: statusOf(state, process, 'ready') }),
  show: () => (state) => {
    const { owner } = state.model;
    return after({ ...state, results: { ...state.results, [owner]: `@result.${owner}` } }, [move('model.reply', `result.${owner}`, `@result.${owner}`, owner)]);
  },
  finish: () => (state) => after({ ...state, status: statusOf(state, state.model.owner, 'done'), model: EMPTY_MODEL, turns: 0, cache: null }),
  handOver: () => (state) => after({ ...state, status: statusOf(state, state.model.owner, 'saving'), model: EMPTY_MODEL, turns: 0, cache: null }),
  askToSave: (process) => (state) => after({ ...state, gate: { ...state.gate, [process]: { text: '@ask.out', verdict: null } } }),
  write: (process) => (state) => after({ ...state, gate: { ...state.gate, [process]: null }, files: { ...state.files, out: '@answer' } }, [move(`gate.${process}`, 'file.out', '@answer', process, { leaves: true })]),
  end: (process) => (state) => after({ ...state, status: statusOf(state, process, 'done') }),
};

const beat = (seconds, left, right) => ({ seconds, os: left, agents: right });

export const STEPS = [
  { id: 'start', focus: null, beats: [] },
  { id: 'turn', focus: 'A', beats: [beat(1.8, os.dispatch('A'), agents.dispatch('A'))] },
  { id: 'work', focus: 'A', beats: [beat(1.3, os.load(), agents.read()), beat(1.3, os.load(), agents.reply('@ask.in')), beat(1.1, os.operate()), beat(1.1, os.writeBack(), agents.keep())] },
  { id: 'ask', focus: 'A', beats: [beat(1.5, os.ask(), agents.ask()), beat(1, os.judge(), agents.judge('A', 'in')), beat(1.2, os.startReading(), agents.startReading())] },
  { id: 'switch', focus: 'AB', beats: [beat(2.1, os.save(), agents.leave()), beat(2.2, os.dispatch('B'), agents.dispatch('B'))] },
  { id: 'other', focus: 'B', beats: [beat(1.2, os.operate(), agents.read()), beat(1.3, os.writeBack(), agents.reply('@ask.closed')), beat(1.1, null, agents.keep())] },
  { id: 'refuse', focus: 'B', beats: [beat(1.5, os.ask(), agents.ask()), beat(1.2, os.judge(), agents.judge('B', 'closed')), beat(1.5, os.refuse(), agents.refuse())] },
  { id: 'arrive', focus: 'A', beats: [beat(1.7, os.deliver('A'), agents.deliver('A')), beat(0.8, os.wake('A'), agents.wake('A'))] },
  { id: 'finish', focus: 'B', beats: [beat(1.5, os.store(), agents.sendAgain()), beat(1, null, agents.read()), beat(1.7, null, agents.reply('@answer.B')), beat(1.5, os.show(), agents.show()), beat(0.8, os.finish(), agents.finish())] },
  { id: 'back', focus: 'A', beats: [beat(2.2, os.dispatch('A'), agents.dispatch('A'))] },
  { id: 'use', focus: 'A', beats: [beat(1.2, os.load(), agents.read()), beat(1.8, os.operate(), agents.reply('@answer')), beat(1, os.writeBack()), beat(1.7, os.show(), agents.show())] },
  { id: 'save', focus: 'A', beats: [beat(1.4, os.ask(), agents.handOver()), beat(1, os.judge(), agents.askToSave('A')), beat(1, null, agents.judge('A', 'out')), beat(1.5, os.write(), agents.write('A')), beat(0.8, os.finish(), agents.end('A'))] },
];

const played = (state, step) => {
  const frames = [];
  let before = state;
  for (const { seconds, ...actions } of step.beats) {
    const results = Object.fromEntries(SIDES.map((side) => [side, actions[side] ? actions[side](before[side]) : after(before[side])]));
    const next = Object.fromEntries(SIDES.map((side) => [side, results[side].state]));
    frames.push({ seconds, before, after: next, moves: Object.fromEntries(SIDES.map((side) => [side, results[side].moves])) });
    before = next;
  }
  return frames.length ? frames : [{ seconds: 0.6, before, after: before, moves: { os: [], agents: [] } }];
};

export const TIMELINE = STEPS.reduce((timeline, step) => [...timeline, played(timeline.at(-1)?.at(-1).after ?? INITIAL_STATE, step)], []);

const written = (value) => (value === null || value === undefined ? null : String(value));

const COMMON_SLOTS = (state) => ({
  turn: Object.entries(state.status).find(([, status]) => status === 'running')?.[0] ?? null,
  queue: state.queue.join(', ') || null,
  cache: state.cache,
  log: state.log,
  'file.in': state.files.in,
  'file.out': written(state.files.out),
  ...Object.fromEntries(PROCESSES.flatMap((process) => [
    [`gate.${process}`, state.gate[process]?.text ?? null],
    [`verdict.${process}`, state.gate[process]?.verdict ?? null],
    [`status.${process}`, state.status[process]],
    [`result.${process}`, state.results[process]],
  ])),
});

export const slotsOf = (side, state) => (side === 'os' ? {
  ...COMMON_SLOTS(state),
  ...Object.fromEntries([...REGISTERS, 'instruction', 'operation'].map((name) => [`core.${name}`, written(state.core[name])])),
  ...Object.fromEntries(PROCESSES.flatMap((process) => [
    ...REGISTERS.map((name) => [`saved.${process}.${name}`, written(state.saved[process]?.[name])]),
    ...Object.entries(state.memory[process]).map(([name, value]) => [`memory.${process}.${name}`, written(value)]),
  ])),
} : {
  ...COMMON_SLOTS(state),
  'model.reply': state.model.reply,
  ...Object.fromEntries(Array.from({ length: 5 }, (_, index) => [`model.read.${index}`, state.model.read[index] ?? null])),
  ...Object.fromEntries(PROCESSES.flatMap((process) => Array.from({ length: 5 }, (_, index) => [`message.${process}.${index}`, state.messages[process][index] ?? null]))),
});

export const ownerOf = (side, state) => (side === 'os' ? state.core.owner : state.model.owner);
