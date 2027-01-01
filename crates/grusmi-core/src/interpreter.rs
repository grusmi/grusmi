mod rounds;

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::sync::Arc;

use grusmi_abi::SYS_REQUEST_HUMAN;
use grusmi_abi::copies::{changed_copies, used_copies};
use grusmi_abi::exe::{
    Capability, Executable, Input, Limits, Piece, Reference, Share, Step, Value, counted,
    show_references_as,
};
use grusmi_abi::flows::{Held, Mark, Source, Taint, Written, written};
use grusmi_abi::{Confidentiality, ImageRef, Item, LineTable, MessageImage, Schema, Trust};

use crate::ending::Closing;
use crate::images::{Images, Loaded};
use crate::listing::{Given, read_answer};
use crate::places::places;
pub use rounds::Progress;
use rounds::{Outside, Rounds};

const URL: &str = "url";
const AGENTS_SEE_THE_GOAL: bool = false;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Order {
    pub op: String,
    pub arguments: serde_json::Value,
    pub written: Written,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instruction {
    pub line: u32,
    pub text: String,
    pub prompt: String,
    pub images: Vec<MessageImage>,
    pub schema: Schema,
    pub into: Option<String>,
    pub can: Vec<Capability>,
    pub reads: Vec<String>,
    pub origins: Taint,
    pub order: Option<Order>,
    pub limits: Option<Limits>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub line: u32,
    pub result: Result<String, String>,
    pub origins: Taint,
    pub lists_a_folder: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Advance {
    Dispatch(Vec<Instruction>),
    Repeat(Vec<(Item, Instruction)>),
    Finished(Result<String, String>),
}

struct Frame {
    block: Arc<[Step]>,
    next: usize,
    outer: BTreeSet<String>,
    under: Taint,
}

pub struct Interpreter {
    name: String,
    goal: Option<String>,
    can: Vec<Capability>,
    shares: Vec<Share>,
    line_table: LineTable,
    stack: Vec<Frame>,
    variables: BTreeMap<String, serde_json::Value>,
    origins: BTreeMap<String, Held>,
    outside: Arc<Outside>,
    images: Images,
    skipped: Taint,
    pending: Vec<Instruction>,
    blamed: Option<u32>,
    outcome: Option<Result<String, String>>,
    returned: Option<serde_json::Value>,
    rounds: Option<Rounds>,
    progress: Vec<Progress>,
    item: Option<Item>,
    widest: usize,
}

impl Interpreter {
    pub fn new(
        exe: Executable,
        arguments: BTreeMap<String, String>,
        marked: &[String],
    ) -> Result<Interpreter, String> {
        let variables = exe.read_arguments(&arguments)?;
        if let Some(line) = misplaced_branch(&exe.body) {
            return Err(format!(
                "{}: only instructions, actions and agents can run in parallel",
                exe.label(line)
            ));
        }
        let origins = exe
            .inputs
            .iter()
            .map(|input| (input.name.clone(), given(input, marked)))
            .collect();
        Ok(Interpreter {
            name: exe.name,
            goal: exe.goal,
            can: exe.can,
            shares: exe.shares,
            line_table: exe.line_table,
            stack: vec![Frame {
                block: exe.body.into(),
                next: 0,
                outer: variables.keys().cloned().collect(),
                under: Taint::default(),
            }],
            variables,
            origins,
            outside: Arc::default(),
            images: Images::default(),
            skipped: Taint::default(),
            pending: Vec::new(),
            blamed: None,
            outcome: None,
            returned: None,
            rounds: None,
            progress: Vec::new(),
            item: None,
            widest: usize::MAX,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn can(&self) -> &[Capability] {
        &self.can
    }

    pub fn shares(&self) -> &[Share] {
        &self.shares
    }

    pub fn variable(&self, name: &str) -> Option<&serde_json::Value> {
        self.variables.get(name)
    }

    pub fn returned(&self) -> Option<&serde_json::Value> {
        self.returned.as_ref()
    }

    pub(crate) fn release_variables(&mut self) {
        self.variables = BTreeMap::new();
        self.origins = BTreeMap::new();
        self.outside = Arc::default();
        self.images = Images::default();
    }

    pub fn is_confidential(&self, name: &str) -> Option<bool> {
        self.origins
            .get(name)
            .map(|held| held.taint.confidentiality() == Confidentiality::Confidential)
    }

    pub fn advance(&mut self) -> Advance {
        if let Some(outcome) = &self.outcome {
            return Advance::Finished(outcome.clone());
        }
        if !self.pending.is_empty() {
            return Advance::Dispatch(self.pending.clone());
        }
        loop {
            if let Some(advance) = self.repeat() {
                return advance;
            }
            let Some(frame) = self.stack.last_mut() else {
                return self.give_back(serde_json::Value::from(""));
            };
            let Some(step) = frame.block.get(frame.next).cloned() else {
                self.close_branch();
                continue;
            };
            frame.next += 1;
            match step {
                Step::Instruct { .. }
                | Step::Act { .. }
                | Step::Agent { .. }
                | Step::Decide { .. } => {
                    self.pending = self.instruction(&step).into_iter().collect();
                    return Advance::Dispatch(self.pending.clone());
                }
                Step::Parallel { branches, .. } => {
                    self.pending = branches
                        .iter()
                        .filter_map(|branch| self.instruction(branch))
                        .collect();
                    return Advance::Dispatch(self.pending.clone());
                }
                Step::If {
                    condition,
                    then,
                    otherwise,
                    ..
                } => {
                    let holds = self
                        .value_of(&condition.of)
                        .is_some_and(|value| condition.test.holds(value));
                    let (taken, left) = if holds {
                        (then, otherwise)
                    } else {
                        (otherwise, then)
                    };
                    let under = self.decided_by(&condition.of);
                    if returns(&taken) || returns(&left) {
                        self.skipped.absorb(&under);
                    }
                    self.leave_out(&left, &under);
                    self.stack.push(Frame {
                        block: taken.into(),
                        next: 0,
                        outer: self.variables.keys().cloned().collect(),
                        under,
                    });
                }
                Step::ForEach(repeated) => {
                    if let Err(reason) = self.start_rounds(repeated) {
                        return self.finish(Err(reason));
                    }
                }
                Step::Return { value, .. } => {
                    let value = match value {
                        Value::Var(reference) => self.value_of(&reference).cloned(),
                        Value::Text(text) => Some(serde_json::Value::from(text)),
                    };
                    return self.give_back(value.unwrap_or_else(|| serde_json::Value::from("")));
                }
            }
        }
    }

    pub fn blame(&mut self, line: u32) {
        self.blamed = Some(line);
    }

    pub fn complete(&mut self, completions: Vec<Completion>) {
        let batch = std::mem::take(&mut self.pending);
        let blamed = self.blamed.take();
        let branches = batch.len();
        let mut failure = None;
        for (index, instruction) in batch.into_iter().enumerate() {
            let completion = completions
                .iter()
                .find(|completion| completion.line == instruction.line);
            let origins = completion.map_or_else(unknown, |completion| completion.origins.clone());
            let result = completion.map_or_else(
                || Err("no result".to_owned()),
                |completion| completion.result.clone(),
            );
            for copy in changed_copies(&instruction.can) {
                if let Some(held) = self.origins.get_mut(copy) {
                    held.taint.absorb(&origins);
                }
            }
            let by = match (&instruction.order, completion) {
                (None, _) => Given::Model,
                (Some(order), _) if order.op == SYS_REQUEST_HUMAN => Given::Operator,
                (_, Some(completion)) if completion.lists_a_folder => Given::Folder,
                _ => Given::Operation,
            };
            let outcome = result.and_then(|answer| read_answer(by, &instruction.schema, answer));
            match outcome {
                Ok(value) => {
                    if let Some(name) = instruction.into {
                        let held = Held::new(origins, &instruction.schema);
                        self.origins.insert(name.clone(), held);
                        self.images.hold(&name, &instruction.schema, &value);
                        self.variables.insert(name, value);
                    }
                }
                Err(reason) => {
                    let place = self.place(instruction.line);
                    if blamed == Some(instruction.line) && branches > 1 {
                        let branch = index + 1;
                        failure = Some(format!("{place}, branch {branch} of {branches}: {reason}"));
                        continue;
                    }
                    failure.get_or_insert(format!("{place}: {reason}"));
                }
            }
        }
        if let Some(reason) = failure {
            self.finish(Err(reason));
        }
    }

    fn give_back(&mut self, value: serde_json::Value) -> Advance {
        let text = Schema::render(&value);
        self.returned = Some(value);
        self.finish(Ok(text))
    }

    fn close_branch(&mut self) {
        if let Some(Frame { outer, .. }) = self.stack.pop() {
            self.variables.retain(|name, _| outer.contains(name));
            let around = self.under();
            self.origins = std::mem::take(&mut self.origins)
                .into_iter()
                .filter(|(name, _)| outer.contains(name))
                .map(|(name, held)| (name, held.out_of_the_branch(&around)))
                .collect();
            self.images.keep_only(&outer);
        }
    }

    fn finish(&mut self, result: Result<String, String>) -> Advance {
        self.stack.clear();
        self.rounds = None;
        self.outcome = Some(result.clone());
        Advance::Finished(result)
    }

    fn held(&self, name: &str) -> Option<&serde_json::Value> {
        let own = self.variables.get(name);
        own.or_else(|| self.outside.variables.get(name))
    }

    fn image_of(&self, name: &str) -> Option<&ImageRef> {
        if self.variables.contains_key(name) {
            return self.images.get(name);
        }
        self.outside.images.get(name)
    }

    fn origins_of(&self, name: &str) -> Option<&Held> {
        let own = self.origins.get(name);
        own.or_else(|| self.outside.origins.get(name))
    }

    fn value_of(&self, reference: &Reference) -> Option<&serde_json::Value> {
        let value = self.held(&reference.var)?;
        match &reference.field {
            Some(field) => value.get(field),
            None => Some(value),
        }
    }

    fn instruction(&self, step: &Step) -> Option<Instruction> {
        let instruction = match step {
            Step::Instruct {
                line,
                text,
                schema,
                into,
                can,
                reads,
            } => {
                let order = format!("Instruction: {}", self.shown(text));
                let prompt = self.prompt(self.goal.as_deref(), reads, *line, &order, schema);
                Instruction {
                    line: *line,
                    text: text.clone(),
                    prompt: prompt.text,
                    images: prompt.images,
                    schema: schema.clone(),
                    into: into.clone(),
                    can: can.clone(),
                    reads: reads.clone(),
                    origins: self.known(named(reads)),
                    order: None,
                    limits: None,
                }
            }
            Step::Act {
                line,
                text,
                op,
                arguments,
                can,
                reads,
                schema,
                into,
            } => Instruction {
                line: *line,
                text: text.clone(),
                prompt: String::new(),
                images: Vec::new(),
                schema: schema.clone(),
                into: into.clone(),
                can: can.clone(),
                reads: reads.clone(),
                origins: self.known(named(reads).chain(named_in(arguments))),
                order: Some(Order {
                    op: op.clone(),
                    arguments: self.arguments(arguments),
                    written: written(arguments),
                }),
                limits: None,
            },
            Step::Decide {
                line,
                question,
                options,
                into,
                reads,
            } => {
                let schema = Schema::OneOf(options.clone());
                let order = format!(
                    "Question: {}\nOptions: {}",
                    self.shown(question),
                    options.join(", ")
                );
                let prompt = self.prompt(self.goal.as_deref(), reads, *line, &order, &schema);
                Instruction {
                    line: *line,
                    text: question.clone(),
                    prompt: prompt.text,
                    images: prompt.images,
                    schema,
                    into: Some(into.clone()),
                    can: Vec::new(),
                    reads: reads.clone(),
                    origins: self.known(named(reads)),
                    order: None,
                    limits: None,
                }
            }
            Step::Agent {
                line,
                objective,
                can,
                limits,
                reads,
                schema,
                into,
            } => {
                let order = format!(
                    "Objective: {}{}{}{}",
                    self.shown(objective),
                    places(can),
                    workplace(can),
                    allowance(limits)
                );
                let goal = self.goal.as_deref().filter(|_| AGENTS_SEE_THE_GOAL);
                let prompt = self.prompt(goal, reads, *line, &order, schema);
                Instruction {
                    line: *line,
                    text: objective.clone(),
                    prompt: prompt.text,
                    images: prompt.images,
                    schema: schema.clone(),
                    into: into.clone(),
                    can: can.clone(),
                    reads: reads.clone(),
                    origins: self.known(named(reads).chain(used_copies(can))),
                    order: None,
                    limits: Some(*limits),
                }
            }
            Step::If { .. } | Step::Parallel { .. } | Step::ForEach(_) | Step::Return { .. } => {
                return None;
            }
        };
        Some(instruction)
    }

    fn arguments(&self, written: &BTreeMap<String, Vec<Piece>>) -> serde_json::Value {
        written
            .iter()
            .map(|(name, pieces)| {
                let text: String = pieces
                    .iter()
                    .map(|piece| self.filled(piece, name == URL))
                    .collect();
                (name.clone(), serde_json::Value::from(text))
            })
            .collect::<serde_json::Map<String, serde_json::Value>>()
            .into()
    }

    fn filled(&self, piece: &Piece, is_url: bool) -> String {
        match piece {
            Piece::Text(text) => text.clone(),
            Piece::Var(name) => {
                let value = self.held(name).map(Schema::render).unwrap_or_default();
                if is_url {
                    percent_encoded(&value)
                } else {
                    value
                }
            }
        }
    }

    fn shown(&self, text: &str) -> String {
        show_references_as(text, |name| match self.image_of(name) {
            Some(_) => "image",
            None => "variable",
        })
    }

    fn prompt(
        &self,
        goal: Option<&str>,
        reads: &[String],
        line: u32,
        order: &str,
        schema: &Schema,
    ) -> Loaded {
        let goal = goal
            .map(|goal| format!("Goal: {goal}\n"))
            .unwrap_or_default();
        let start = format!("Program {}.\n{goal}", self.name);
        let mut prompt = self.loaded(reads).after(&start);
        prompt.text.push_str(&format!(
            "Line {line}.\n{order}\n{}",
            Closing::Call.order(schema)
        ));
        prompt
    }

    fn loaded(&self, reads: &[String]) -> Loaded {
        let mut loaded = Loaded::default();
        for name in reads.iter().collect::<BTreeSet<_>>() {
            if let Some(image) = self.image_of(name) {
                loaded.show(name, image);
            } else if let Some(value) = self.held(name) {
                loaded.load(name, &Schema::render(value));
            }
        }
        loaded
    }

    fn under(&self) -> Taint {
        let inside = self.stack.last().map(|frame| &frame.under);
        inside.cloned().unwrap_or_default().with(&self.skipped)
    }

    fn decided_by(&self, reference: &Reference) -> Taint {
        let tested = self
            .origins_of(&reference.var)
            .map(|held| held.tested(reference.field.as_deref()));
        tested.unwrap_or_default().implied().with(&self.under())
    }

    fn leave_out(&mut self, block: &[Step], under: &Taint) {
        for (name, schema) in targets(block) {
            if let Some(held) = self.origins.get_mut(name) {
                held.join(&Held::new(under.clone(), &schema));
            }
        }
    }

    fn known<'n>(&self, names: impl Iterator<Item = &'n str>) -> Taint {
        names
            .filter_map(|name| self.origins_of(name))
            .fold(self.under(), |known, held| known.with(&held.taint))
    }
}

fn given(input: &Input, marked: &[String]) -> Held {
    let level = if marked.contains(&input.name) {
        Confidentiality::Confidential
    } else {
        input.level()
    };
    let mark = Mark::new(level, Trust::Untrusted);
    let source = Source::Input(input.name.clone());
    Held::new(Taint::of(source, mark), &input.schema)
}

fn unknown() -> Taint {
    let mark = Mark::new(Confidentiality::Confidential, Trust::Untrusted);
    Taint::of(Source::Unknown, mark)
}

fn named(reads: &[String]) -> impl Iterator<Item = &str> {
    reads.iter().map(String::as_str)
}

fn named_in(arguments: &BTreeMap<String, Vec<Piece>>) -> impl Iterator<Item = &str> {
    arguments
        .values()
        .flatten()
        .filter_map(|piece| match piece {
            Piece::Var(name) => Some(name.as_str()),
            Piece::Text(_) => None,
        })
}

fn returns(block: &[Step]) -> bool {
    block.iter().any(|step| match step {
        Step::Return { .. } => true,
        Step::If {
            then, otherwise, ..
        } => returns(then) || returns(otherwise),
        _ => false,
    })
}

fn targets(block: &[Step]) -> Vec<(&str, Schema)> {
    block
        .iter()
        .flat_map(|step| match step {
            Step::Instruct { into, schema, .. } | Step::Act { into, schema, .. } => into
                .iter()
                .map(|into| (into.as_str(), schema.clone()))
                .collect(),
            Step::Agent {
                into, schema, can, ..
            } => {
                let copies = changed_copies(can).map(|copy| (copy, Schema::Resource));
                into.iter()
                    .map(|into| (into.as_str(), schema.clone()))
                    .chain(copies)
                    .collect()
            }
            Step::Decide { into, options, .. } => {
                vec![(into.as_str(), Schema::OneOf(options.clone()))]
            }
            Step::Parallel { branches, .. } => targets(branches),
            Step::If {
                then, otherwise, ..
            } => [targets(then), targets(otherwise)].concat(),
            Step::ForEach(repeated) => repeated
                .collect
                .iter()
                .map(|collect| (collect.into.as_str(), collect.schema.clone()))
                .collect(),
            Step::Return { .. } => Vec::new(),
        })
        .collect()
}

fn misplaced_branch(body: &[Step]) -> Option<u32> {
    body.iter().find_map(|step| match step {
        Step::Parallel { branches, .. } => branches.iter().find_map(|branch| match branch {
            Step::Instruct { .. } | Step::Act { .. } | Step::Agent { .. } => None,
            Step::Decide { line, .. }
            | Step::If { line, .. }
            | Step::Parallel { line, .. }
            | Step::Return { line, .. } => Some(*line),
            Step::ForEach(repeated) => Some(repeated.line),
        }),
        Step::If {
            then, otherwise, ..
        } => misplaced_branch(then).or_else(|| misplaced_branch(otherwise)),
        _ => None,
    })
}

fn workplace(can: &[Capability]) -> String {
    used_copies(can)
        .collect::<BTreeSet<&str>>()
        .into_iter()
        .map(|name| {
            format!("\n{name}/ is your own copy of a folder: every path in it starts with {name}/.")
        })
        .collect()
}

fn allowance(limits: &Limits) -> String {
    let told = |limit: Option<NonZeroU32>, unit: &str, may: &str| {
        limit.map_or_else(String::new, |limit| {
            format!("\nYou may {may} at most {}.", counted(limit.get(), unit))
        })
    };
    told(limits.actions, "action", "use") + &told(limits.messages, "message", "send")
}

fn percent_encoded(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}
