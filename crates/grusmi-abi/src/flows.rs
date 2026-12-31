use std::collections::{BTreeMap, BTreeSet};

use crate::command::RUN_NODE;
use crate::copies::{COPY_NODE, copy_scope, used_copies};
use crate::device::OpClass;
use crate::exe::{Capability, Executable, Piece, Reference, Scope, Share, Step, references};
pub use crate::origin::{Held, Mark, Sink, Source, Taint, Written, is_closed, node_of, sinks_of};
use crate::places::Places;
use crate::{
    Collect, Confidentiality, Loop, SYS_MEM_READ, SYS_MEM_WRITE, SYS_REQUEST_HUMAN, Schema, Trust,
    is_syscall,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpFacts {
    pub class: OpClass,
    pub exports: bool,
    pub confidentiality: Confidentiality,
    pub destinations: Vec<String>,
    pub ceiling: Confidentiality,
}

impl OpFacts {
    pub fn unknown() -> OpFacts {
        OpFacts {
            class: OpClass::Commit,
            exports: true,
            confidentiality: Confidentiality::Confidential,
            destinations: Vec::new(),
            ceiling: Confidentiality::Confidential,
        }
    }

    pub fn leaves(&self) -> bool {
        self.exports || self.class.reaches_outside()
    }

    pub fn writes(&self) -> bool {
        self.exports || self.class != OpClass::Observe
    }

    fn takes(&self, level: Confidentiality) -> bool {
        !self.writes() || level <= self.ceiling
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Flow {
    pub source: Source,
    pub sink: Sink,
    pub line: u32,
    pub confidential: bool,
    pub untrusted: bool,
    pub shared: bool,
}

impl Flow {
    fn is_a_leak(&self) -> bool {
        self.confidential && !self.shared
    }

    fn told(&self, places: &Places) -> String {
        let Flow {
            source, sink, line, ..
        } = self;
        let (source, sink) = (places.source(source), places.sink(sink));
        format!("{} sends {source} to {sink}", places.label(*line))
    }

    fn missing_share(&self, places: &Places) -> Option<String> {
        let Flow {
            source, sink, line, ..
        } = self;
        match sink {
            Sink::Host(_) | Sink::Address { .. } => {
                Some(places.share(&Share::of(*line, source, sink)))
            }
            Sink::Anywhere(_) => None,
        }
    }

    fn refusal(&self, places: &Places) -> String {
        let remedy = self.missing_share(places).map_or_else(
            || "Share cannot cover a destination that the program does not write".to_owned(),
            |share| format!("add: {share}"),
        );
        format!("{}; {remedy}", self.told(places))
    }

    fn is_implied_by(&self, other: &Flow) -> bool {
        self.sink == other.sink
            && self.source.is_within(&other.source)
            && !other.source.is_within(&self.source)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Excess {
    line: u32,
    sink: Sink,
    node: String,
    source: Source,
}

impl Excess {
    fn told(&self, places: &Places) -> String {
        let Excess {
            line,
            sink,
            node,
            source,
        } = self;
        let (source, sink) = (places.source(source), places.sink(sink));
        format!(
            "{} sends {source} to {sink} and the node `{node}` takes only public data",
            places.label(*line)
        )
    }

    fn explains(&self, flow: &Flow) -> bool {
        self.line == flow.line && self.sink == flow.sink && self.source == flow.source
    }
}

fn leaking(
    executable: &Executable,
    ops: &impl Fn(&str) -> Option<OpFacts>,
) -> (Vec<String>, Vec<Flow>, Places) {
    let follower = follow(executable, ops);
    let mut found = flows_of(executable, follower.found);
    let places = Places::of(executable, &found, ops);
    found.retain(|flow| {
        flow.is_a_leak() && !follower.over.iter().any(|excess| excess.explains(flow))
    });
    let over = follower.over.iter();
    (
        over.map(|excess| excess.told(&places)).collect(),
        found,
        places,
    )
}

pub fn leaks(executable: &Executable, ops: &impl Fn(&str) -> Option<OpFacts>) -> Vec<String> {
    let (mut told, found, places) = leaking(executable, ops);
    told.extend(found.iter().map(|flow| flow.refusal(&places)));
    told
}

pub fn refusal(executable: &Executable, ops: &impl Fn(&str) -> Option<OpFacts>) -> Option<String> {
    let (mut told, found, places) = leaking(executable, ops);
    let (mut remedied, mut shares) = (Vec::new(), Vec::new());
    for flow in &found {
        let Some(share) = flow.missing_share(&places) else {
            told.push(flow.refusal(&places));
            continue;
        };
        let is_covered = found.iter().any(|other| flow.is_implied_by(other));
        if !is_covered && !shares.contains(&share) {
            remedied.push(flow);
            shares.push(share);
        }
    }
    if let [only] = remedied[..] {
        told.push(only.refusal(&places));
    } else if !shares.is_empty() {
        told.extend(remedied.into_iter().map(|flow| flow.told(&places)));
        told.push("add:".to_owned());
        told.append(&mut shares);
    }
    (!told.is_empty()).then(|| told.join("\n"))
}

pub fn missing_shares(
    executable: &Executable,
    ops: &impl Fn(&str) -> Option<OpFacts>,
) -> Vec<Share> {
    let (_, found, _) = leaking(executable, ops);
    let is_written = |flow: &&Flow| !matches!(flow.sink, Sink::Anywhere(_));
    found
        .iter()
        .filter(is_written)
        .map(|flow| Share::of(flow.line, &flow.source, &flow.sink))
        .collect()
}

impl Share {
    pub fn of(line: u32, source: &Source, sink: &Sink) -> Share {
        Share {
            line,
            source: source.to_string(),
            source_node: source.chosen_node().map(str::to_owned),
            destination: sink.to_string(),
            destination_node: sink.chosen_node().map(str::to_owned),
        }
    }

    pub fn covers(&self, source: &Source, sink: &Sink) -> bool {
        source.is_named(&self.source, self.source_node.as_deref())
            && sink.is_named(&self.destination, self.destination_node.as_deref())
    }
}

pub fn unshared<'t>(taint: &'t Taint, shares: &[Share], sinks: &[Sink]) -> Vec<&'t Source> {
    let is_covered =
        |source: &Source, sink: &Sink| shares.iter().any(|share| share.covers(source, sink));
    taint
        .secrets()
        .filter(|source| !sinks.iter().all(|sink| is_covered(source, sink)))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Kept {
    node: String,
    scope: Option<Scope>,
    taint: Taint,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Shared {
    notes: Taint,
    kept: Vec<Kept>,
}

impl Shared {
    fn absorb(&mut self, other: &Shared) {
        self.notes.absorb(&other.notes);
        for kept in &other.kept {
            self.keep(&kept.node, kept.scope.as_ref(), &kept.taint);
        }
    }

    fn end_the_job(&mut self) {
        self.kept.retain(|kept| kept.node != COPY_NODE);
    }

    fn keep(&mut self, node: &str, scope: Option<&Scope>, taint: &Taint) {
        let only_reads_a_copy = node == RUN_NODE && scope.is_some();
        if only_reads_a_copy {
            return;
        }
        let known = self
            .kept
            .iter_mut()
            .find(|kept| kept.node == node && kept.scope.as_ref() == scope);
        match known {
            Some(kept) => kept.taint.absorb(taint),
            None => self.kept.push(Kept {
                node: node.to_owned(),
                scope: scope.cloned(),
                taint: taint.clone(),
            }),
        }
    }

    fn found(&self, node: &str, scope: Option<&Scope>) -> Taint {
        self.kept
            .iter()
            .filter(|kept| kept.node == node && touch(kept.scope.as_ref(), scope))
            .fold(Taint::default(), |found, kept| found.with(&kept.taint))
    }
}

#[derive(Clone, Debug, Default)]
struct State {
    variables: BTreeMap<String, Held>,
    shared: Shared,
    skipped: Taint,
}

struct Work {
    result: Taint,
    shared: Shared,
}

struct Follower<'f, F> {
    ops: &'f F,
    found: BTreeMap<(u32, Sink, Source), Mark>,
    over: BTreeSet<Excess>,
    known: BTreeMap<u32, Taint>,
}

fn touch(one: Option<&Scope>, other: Option<&Scope>) -> bool {
    let (Some(Scope::Path(one)), Some(Scope::Path(other))) = (one, other) else {
        return true;
    };
    let holds = |outer: &str, inner: &str| {
        outer.trim_end_matches('/') == inner.trim_end_matches('/')
            || (outer.ends_with('/') && inner.starts_with(outer))
    };
    holds(one, other) || holds(other, one)
}

pub fn touches(one: &Capability, other: &Capability) -> bool {
    if node_of(&one.op) != node_of(&other.op) {
        return false;
    }
    match (&one.scope, &other.scope) {
        (Some(Scope::Host(one)), Some(Scope::Host(other)))
        | (Some(Scope::Address(one)), Some(Scope::Address(other))) => one == other,
        (one, other) => touch(one.as_ref(), other.as_ref()),
    }
}

fn whole_text(pieces: &[Piece]) -> Option<String> {
    pieces
        .iter()
        .map(|piece| match piece {
            Piece::Text(text) => Some(text.as_str()),
            Piece::Var(_) => None,
        })
        .collect()
}

fn scopes_of<'c>(op: &str, can: &'c [Capability]) -> Vec<Option<&'c Scope>> {
    let mut scopes: Vec<Option<&Scope>> = can
        .iter()
        .filter(|capability| capability.op == op)
        .map(|capability| capability.scope.as_ref())
        .collect();
    if scopes.is_empty() {
        scopes.push(None);
    }
    scopes
}

pub fn written(arguments: &BTreeMap<String, Vec<Piece>>) -> Written {
    arguments
        .iter()
        .map(|(name, pieces)| (name.clone(), whole_text(pieces)))
        .collect()
}

impl State {
    fn read<'n>(&self, names: impl IntoIterator<Item = &'n str>) -> Taint {
        names
            .into_iter()
            .filter_map(|name| Some((name, self.variables.get(name)?)))
            .fold(Taint::default(), |read, (name, held)| {
                let read = read.with(&held.taint);
                if held.may_be_a_copy() {
                    read.with(&self.shared.found(COPY_NODE, Some(&copy_scope(name))))
                } else {
                    read
                }
            })
    }

    fn tested(&self, reference: &Reference) -> Taint {
        self.variables
            .get(&reference.var)
            .map(|held| held.tested(reference.field.as_deref()))
            .unwrap_or_default()
    }

    fn write(&mut self, results: Vec<(&Step, Taint)>) {
        let mut written: BTreeMap<String, Held> = BTreeMap::new();
        for (step, result) in results {
            let Some((name, schema)) = target(step) else {
                continue;
            };
            let held = Held::new(result, &schema);
            match written.get_mut(name) {
                Some(known) => known.join(&held),
                None => {
                    written.insert(name.to_owned(), held);
                }
            }
        }
        self.variables.extend(written);
    }

    fn leave_the_branch(&mut self, around: &Taint) {
        for held in self.variables.values_mut() {
            held.taint = std::mem::take(&mut held.taint).out_of_the_branch(around);
        }
    }

    fn join(&mut self, other: &State) {
        for (name, held) in &other.variables {
            match self.variables.get_mut(name) {
                Some(known) => known.join(held),
                None => {
                    self.variables.insert(name.clone(), held.clone());
                }
            }
        }
        self.shared.absorb(&other.shared);
        self.skipped.absorb(&other.skipped);
    }
}

impl<F: Fn(&str) -> Option<OpFacts>> Follower<'_, F> {
    fn facts(&self, op: &str) -> OpFacts {
        (self.ops)(op).unwrap_or_else(OpFacts::unknown)
    }

    fn leave(&mut self, line: u32, sink: &Sink, taint: &Taint) {
        for (source, mark) in taint.marks() {
            self.found
                .entry((line, sink.clone(), source.clone()))
                .and_modify(|known| *known = known.join(*mark))
                .or_insert(*mark);
        }
    }

    fn check_ceiling(&mut self, line: u32, op: &str, facts: &OpFacts, sink: &Sink, given: &Taint) {
        if facts.takes(given.confidentiality()) {
            return;
        }
        self.over.extend(given.secrets().map(|source| Excess {
            line,
            sink: sink.clone(),
            node: node_of(op).to_owned(),
            source: source.clone(),
        }));
    }

    fn walk(&mut self, body: &[Step], state: &mut State, under: &Taint) {
        for step in body {
            let under = under.clone().with(&state.skipped);
            match step {
                Step::If {
                    condition,
                    then,
                    otherwise,
                    ..
                } => {
                    let tested = state.tested(&condition.of).implied();
                    let inside = under.clone().with(&tested);
                    let mut other = state.clone();
                    self.walk(then, state, &inside);
                    self.walk(otherwise, &mut other, &inside);
                    state.join(&other);
                    state.leave_the_branch(&under.with(&state.skipped));
                }
                Step::Parallel { branches, .. } => self.together(branches, state, &under),
                Step::ForEach(repeated) => self.repeat(repeated, state, &under),
                Step::Return { .. } => state.skipped.absorb(&under),
                Step::Instruct { .. }
                | Step::Act { .. }
                | Step::Agent { .. }
                | Step::Decide { .. } => {
                    self.together(std::slice::from_ref(step), state, &under);
                }
            }
        }
    }

    fn repeat(&mut self, repeated: &Loop, state: &mut State, under: &Taint) {
        let listed = state.read([repeated.over.name().as_str()]);
        let inside = under.clone().with(&listed.clone().implied());
        let item = Held::new(listed, &repeated.schema);
        let gathered = loop {
            let mut turn = state.clone();
            turn.variables.insert(repeated.each.clone(), item.clone());
            self.walk(&repeated.body, &mut turn, &inside);
            state.skipped.absorb(&turn.skipped);
            let mut shared = state.shared.clone();
            shared.absorb(&turn.shared);
            if shared == state.shared {
                break turn;
            }
            state.shared = shared;
        };
        if let Some(Collect { var, into, schema }) = &repeated.collect {
            let taint = inside
                .with(&gathered.read([var.as_str()]))
                .out_of_the_branch(under);
            state
                .variables
                .insert(into.clone(), Held::new(taint, schema));
        }
    }

    fn together(&mut self, branches: &[Step], state: &mut State, under: &Taint) {
        let mut before = state.clone();
        let (results, nested) = loop {
            let mut shared = before.shared.clone();
            let mut results = Vec::new();
            let mut nested = Vec::new();
            for branch in branches {
                if let Some(work) = self.work(branch, &before, under) {
                    shared.absorb(&work.shared);
                    results.push((branch, work.result));
                } else {
                    let mut alone = before.clone();
                    self.walk(std::slice::from_ref(branch), &mut alone, under);
                    shared.absorb(&alone.shared);
                    nested.push(alone);
                }
            }
            if shared == before.shared {
                break (results, nested);
            }
            before.shared = shared;
        };
        state.write(results);
        for alone in &nested {
            state.join(alone);
        }
        state.shared = before.shared;
    }

    fn work(&mut self, step: &Step, before: &State, under: &Taint) -> Option<Work> {
        match step {
            Step::Instruct {
                line,
                text,
                can,
                reads,
                ..
            }
            | Step::Agent {
                line,
                objective: text,
                can,
                reads,
                ..
            } => {
                let named = reads.iter().map(String::as_str).chain(references(text));
                let read = before.read(named.chain(used_copies(can)));
                Some(self.think(*line, can, read.with(under), &before.shared))
            }
            Step::Decide {
                line,
                question,
                reads,
                ..
            } => {
                let names = reads.iter().map(String::as_str).chain(references(question));
                let read = before.read(names);
                Some(self.think(*line, &[], read.with(under), &before.shared))
            }
            Step::Act {
                line,
                op,
                arguments,
                can,
                reads,
                ..
            } => {
                let written = arguments
                    .values()
                    .flatten()
                    .filter_map(|piece| match piece {
                        Piece::Var(name) => Some(name.as_str()),
                        Piece::Text(_) => None,
                    });
                let read = before.read(reads.iter().map(String::as_str).chain(written));
                let given = read.with(under);
                Some(self.act(*line, op, arguments, can, given, &before.shared))
            }
            Step::If { .. } | Step::Parallel { .. } | Step::ForEach(_) | Step::Return { .. } => {
                None
            }
        }
    }

    fn brought(&self, op: &str, scope: Option<&Scope>, shared: &Shared) -> Taint {
        let mut brought = shared.found(node_of(op), scope);
        brought.add(
            Source::at(op, scope),
            Mark::new(self.facts(op).confidentiality, Trust::Untrusted),
        );
        brought
    }

    fn act(
        &mut self,
        line: u32,
        op: &str,
        arguments: &BTreeMap<String, Vec<Piece>>,
        can: &[Capability],
        given: Taint,
        shared: &Shared,
    ) -> Work {
        if op == SYS_REQUEST_HUMAN {
            let mut result = given.trusting(Trust::Trusted);
            result.add(
                Source::Operator,
                Mark::new(Confidentiality::Confidential, Trust::Trusted),
            );
            return Work {
                result,
                shared: Shared::default(),
            };
        }
        if is_syscall(op) {
            return Work {
                result: given,
                shared: Shared::default(),
            };
        }
        let facts = self.facts(op);
        let scopes = scopes_of(op, can);
        for sink in sinks_of(op, &facts.destinations, &written(arguments), &scopes) {
            if facts.leaves() {
                self.leave(line, &sink, &given);
            }
            self.check_ceiling(line, op, &facts, &sink, &given);
        }
        let mut left = Shared::default();
        let mut result = given.clone();
        for scope in scopes {
            if facts.class != OpClass::Observe {
                left.keep(node_of(op), scope, &given.clone().at_rest());
            }
            result.absorb(&self.brought(op, scope, shared));
        }
        Work {
            result: result.mixed(),
            shared: left,
        }
    }

    fn think(&mut self, line: u32, can: &[Capability], given: Taint, shared: &Shared) -> Work {
        let mut known = given;
        known.add(
            Source::Model,
            Mark::new(Confidentiality::Public, Trust::Trusted),
        );
        for Capability { op, scope } in can {
            match op.as_str() {
                SYS_MEM_READ => {
                    known.absorb(&shared.notes);
                    known.add(
                        Source::Model,
                        Mark::new(Confidentiality::Confidential, Trust::Untrusted),
                    );
                }
                SYS_REQUEST_HUMAN => known.add(
                    Source::Operator,
                    Mark::new(Confidentiality::Confidential, Trust::Trusted),
                ),
                op if is_syscall(op) => {}
                op => known.absorb(&self.brought(op, scope.as_ref(), shared)),
            }
        }
        let known = known.mixed();
        self.known.entry(line).or_default().absorb(&known);
        let mut left = Shared::default();
        for Capability { op, scope } in can {
            if op == SYS_MEM_WRITE {
                left.notes.absorb(&known.clone().at_rest());
            }
            if is_syscall(op) {
                continue;
            }
            let facts = self.facts(op);
            if facts.leaves() {
                self.leave(line, &Sink::at(op, scope.as_ref()), &known);
            }
            if facts.class != OpClass::Observe {
                left.keep(node_of(op), scope.as_ref(), &known.clone().at_rest());
            }
        }
        Work {
            result: known,
            shared: left,
        }
    }
}

fn target(step: &Step) -> Option<(&str, Schema)> {
    match step {
        Step::Instruct { into, schema, .. }
        | Step::Act { into, schema, .. }
        | Step::Agent { into, schema, .. } => Some((into.as_deref()?, schema.clone())),
        Step::Decide { into, options, .. } => Some((into, Schema::OneOf(options.clone()))),
        Step::If { .. } | Step::Parallel { .. } | Step::ForEach(_) | Step::Return { .. } => None,
    }
}

pub fn thinking(
    executable: &Executable,
    ops: &impl Fn(&str) -> Option<OpFacts>,
) -> BTreeMap<u32, Confidentiality> {
    follow(executable, ops)
        .known
        .into_iter()
        .map(|(line, taint)| (line, taint.read_confidentiality()))
        .collect()
}

fn follow<'f, F: Fn(&str) -> Option<OpFacts>>(
    executable: &Executable,
    ops: &'f F,
) -> Follower<'f, F> {
    let mut state = State::default();
    for input in &executable.inputs {
        let mut taint = Taint::default();
        taint.add(
            Source::Input(input.name.clone()),
            Mark::new(input.level(), Trust::Untrusted),
        );
        state
            .variables
            .insert(input.name.clone(), Held::new(taint, &input.schema));
    }
    let mut follower = Follower {
        ops,
        found: BTreeMap::new(),
        over: BTreeSet::new(),
        known: BTreeMap::new(),
    };
    loop {
        let mut run = state.clone();
        follower.walk(&executable.body, &mut run, &Taint::default());
        run.shared.end_the_job();
        run.shared.absorb(&state.shared);
        if run.shared == state.shared {
            break;
        }
        state.shared = run.shared;
    }
    follower
}

pub fn flows(executable: &Executable, ops: &impl Fn(&str) -> Option<OpFacts>) -> Vec<Flow> {
    flows_of(executable, follow(executable, ops).found)
}

fn flows_of(executable: &Executable, found: BTreeMap<(u32, Sink, Source), Mark>) -> Vec<Flow> {
    found
        .into_iter()
        .map(|((line, sink, source), mark)| Flow {
            shared: executable
                .shares
                .iter()
                .any(|share| share.covers(&source, &sink)),
            source,
            sink,
            line,
            confidential: mark.confidentiality == Confidentiality::Confidential,
            untrusted: mark.trust == Trust::Untrusted,
        })
        .collect()
}
