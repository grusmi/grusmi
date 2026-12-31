use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use grusmi_abi::exe::Reference;
use grusmi_abi::exe::Step;
use grusmi_abi::flows::{Held, Taint};
use grusmi_abi::{Collect, Item, Loop, MAX_ITEMS, Over};
use serde_json::Value;

use super::{Advance, Completion, Frame, Instruction, Interpreter};
use crate::images::Images;
use crate::parts::parts;

#[derive(Debug, Default)]
pub(super) struct Outside {
    pub(super) variables: BTreeMap<String, Value>,
    pub(super) origins: BTreeMap<String, Held>,
    pub(super) images: Images,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub line: u32,
    pub text: String,
    pub done: u32,
    pub total: u32,
}

pub(super) struct Rounds {
    progress: Progress,
    each: String,
    body: Arc<[Step]>,
    collect: Option<Collect>,
    at_once: usize,
    waiting: VecDeque<Value>,
    begun: u32,
    running: BTreeMap<u32, Interpreter>,
    ready: Vec<(Item, Instruction)>,
    gathered: BTreeMap<u32, Value>,
    held_item: Held,
    under: Taint,
    origins: Taint,
    outside: Arc<Outside>,
}

impl Rounds {
    fn item(&self, number: u32) -> Item {
        Item {
            number,
            total: self.progress.total,
        }
    }

    fn keep(&mut self, number: u32, mut round: Interpreter) -> Result<(), String> {
        self.progress.done += 1;
        let Some(Collect { var, .. }) = &self.collect else {
            return Ok(());
        };
        let (Some(value), Some(held)) = (round.variables.remove(var), round.origins.remove(var))
        else {
            return Err(format!(
                "{}: it did not create {var}",
                round.place(self.progress.line)
            ));
        };
        self.origins.absorb(&held.taint);
        self.gathered.insert(number, value);
        Ok(())
    }

    fn go_on(&mut self, number: u32, mut round: Interpreter) -> Result<bool, String> {
        match round.advance() {
            Advance::Dispatch(batch) => {
                let item = self.item(number);
                self.ready
                    .extend(batch.into_iter().map(|instruction| (item, instruction)));
                self.running.insert(number, round);
                Ok(false)
            }
            Advance::Repeat(_) => Err(format!(
                "{}: a loop cannot go inside a loop",
                round.place(self.progress.line)
            )),
            Advance::Finished(Err(reason)) => Err(reason),
            Advance::Finished(Ok(_)) => self.keep(number, round).map(|()| true),
        }
    }

    fn is_over(&self) -> bool {
        self.progress.done == self.progress.total
    }

    fn into_list(self) -> Option<(String, Value, Held)> {
        let Collect { into, schema, .. } = self.collect?;
        let mut list = Vec::new();
        for value in self.gathered.into_values() {
            match value {
                Value::Array(values) => list.extend(values),
                value => list.push(value),
            }
        }
        Some((into, Value::from(list), Held::new(self.origins, &schema)))
    }
}

impl Interpreter {
    pub fn limit_items(&mut self, at_once: usize) {
        self.widest = at_once.max(1);
    }

    pub fn take_progress(&mut self) -> Vec<Progress> {
        std::mem::take(&mut self.progress)
    }

    pub(super) fn place(&self, line: u32) -> String {
        match self.item {
            Some(item) => format!("{}, {item}", self.line_table.label(line)),
            None => self.line_table.label(line),
        }
    }

    pub(super) fn start_rounds(&mut self, repeated: Loop) -> Result<(), String> {
        let name = repeated.over.name();
        let waiting: VecDeque<Value> = match (&repeated.over, self.held(name)) {
            (Over::Items(_), Some(Value::Array(items))) => items.iter().cloned().collect(),
            (Over::Parts(_), Some(Value::String(text))) => {
                parts(text).into_iter().map(Value::from).collect()
            }
            _ => {
                return Err(format!(
                    "{}: {{{name}}} has nothing to go through",
                    self.line_table.label(repeated.line)
                ));
            }
        };
        let total = u32::try_from(waiting.len())
            .ok()
            .filter(|_| waiting.len() <= MAX_ITEMS)
            .ok_or_else(|| {
                format!(
                    "{}: {{{name}}} has more than {MAX_ITEMS} items, the most a loop can go through",
                    self.line_table.label(repeated.line)
                )
            })?;
        if let Some(quota) = repeated.messages {
            quota
                .check(total)
                .map_err(|reason| format!("{}: {reason}", self.line_table.label(repeated.line)))?;
        }
        let under = self.decided_by(&Reference {
            var: name.clone(),
            field: None,
        });
        let listed = self.origins_of(name).map(|held| held.taint.clone());
        let item = Held::new(listed.unwrap_or_default(), &repeated.schema);
        let progress = Progress {
            line: repeated.line,
            text: repeated.to_string(),
            done: 0,
            total,
        };
        self.progress.push(progress.clone());
        self.rounds = Some(Rounds {
            progress,
            at_once: (repeated.at_once.get() as usize).min(self.widest),
            each: repeated.each,
            body: repeated.body.into(),
            collect: repeated.collect,
            waiting,
            begun: 0,
            running: BTreeMap::new(),
            ready: Vec::new(),
            gathered: BTreeMap::new(),
            held_item: item,
            origins: under.clone(),
            under,
            outside: Arc::new(Outside {
                variables: self.variables.clone(),
                origins: self.origins.clone(),
                images: self.images.clone(),
            }),
        });
        Ok(())
    }

    fn round(&self, rounds: &Rounds, number: u32, value: Value) -> Interpreter {
        let collected = rounds.collect.iter().map(|collect| collect.var.clone());
        Interpreter {
            name: self.name.clone(),
            goal: self.goal.clone(),
            can: Vec::new(),
            shares: Vec::new(),
            line_table: self.line_table.clone(),
            stack: vec![Frame {
                block: rounds.body.clone(),
                next: 0,
                outer: collected.collect(),
                under: Taint::default(),
            }],
            variables: [(rounds.each.clone(), value)].into(),
            origins: [(rounds.each.clone(), rounds.held_item.clone())].into(),
            images: Images::default(),
            outside: rounds.outside.clone(),
            skipped: rounds.under.clone(),
            pending: Vec::new(),
            blamed: None,
            outcome: None,
            returned: None,
            rounds: None,
            progress: Vec::new(),
            item: Some(rounds.item(number)),
            widest: self.widest,
        }
    }

    pub(super) fn repeat(&mut self) -> Option<Advance> {
        let mut rounds = self.rounds.take()?;
        while rounds.running.len() < rounds.at_once
            && let Some(value) = rounds.waiting.pop_front()
        {
            rounds.begun += 1;
            let number = rounds.begun;
            let round = self.round(&rounds, number, value);
            match rounds.go_on(number, round) {
                Ok(true) => self.progress.push(rounds.progress.clone()),
                Ok(false) => {}
                Err(reason) => return Some(self.finish(Err(reason))),
            }
        }
        if rounds.is_over() {
            if let Some((into, list, held)) = rounds.into_list() {
                let held = held.out_of_the_branch(&self.under());
                self.origins.insert(into.clone(), held);
                self.variables.insert(into, list);
            }
            return None;
        }
        let ready = std::mem::take(&mut rounds.ready);
        self.rounds = Some(rounds);
        Some(Advance::Repeat(ready))
    }

    pub fn complete_item(&mut self, item: Item, completion: Completion) {
        let Some(mut rounds) = self.rounds.take() else {
            return;
        };
        if let Some(mut round) = rounds.running.remove(&item.number) {
            round.complete(vec![completion]);
            match rounds.go_on(item.number, round) {
                Ok(true) => self.progress.push(rounds.progress.clone()),
                Ok(false) => {}
                Err(reason) => {
                    self.finish(Err(reason));
                    return;
                }
            }
        }
        self.rounds = Some(rounds);
    }
}
