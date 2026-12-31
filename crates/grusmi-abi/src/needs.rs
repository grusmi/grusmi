use std::collections::{BTreeMap, BTreeSet};

use crate::device::{OpClass, OpSpec};
use crate::exe::{Capability, Limits, Piece, Scope, Step, counted};
use crate::flows::{OpFacts, Sink, node_of};
use crate::review::{
    copied_from, origin_of, pattern, place, reached_by_a_model, reached_by_an_action,
};
use crate::{is_syscall, join_with};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Need {
    pub line: u32,
    pub permission: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Use {
    line: u32,
    what: String,
    for_each_item: bool,
    times: Option<u64>,
    messages: Option<u64>,
    sends: bool,
}

impl Use {
    fn is_the_same(&self, other: &Use) -> bool {
        self.what == other.what && self.for_each_item == other.for_each_item
    }

    fn join(&mut self, other: &Use, how: fn(u64, u64) -> u64) {
        let joined = |one: Option<u64>, other: Option<u64>| match (one, other) {
            (Some(one), Some(other)) => Some(how(one, other)),
            (one, other) => one.or(other),
        };
        self.times = joined(self.times, other.times);
        self.messages = joined(self.messages, other.messages);
    }

    fn repeated(self, line: u32, messages: Option<u64>) -> Use {
        Use {
            line: if self.sends { line } else { self.line },
            for_each_item: true,
            messages: messages.filter(|_| self.sends),
            ..self
        }
    }

    fn permission(&self) -> String {
        let mut told = self.what.clone();
        if self.for_each_item {
            told.push_str(", for each item");
        }
        if let Some(times) = self.times.filter(|times| *times > 1) {
            told.push_str(&format!(", {times} times"));
        }
        if let Some(messages) = self.messages {
            told.push_str(&format!(", up to {}", counted(messages, "message")));
        }
        told
    }
}

fn joined(mut uses: Vec<Use>, others: Vec<Use>, how: fn(u64, u64) -> u64) -> Vec<Use> {
    for other in others {
        match uses.iter_mut().find(|known| known.is_the_same(&other)) {
            Some(known) => known.join(&other, how),
            None => uses.push(other),
        }
    }
    uses
}

fn reaching(can: String, sinks: &[Sink]) -> String {
    let places: Vec<String> = sinks.iter().map(place).collect();
    if places.is_empty() {
        return can;
    }
    format!("{can} to {}", places.join(", "))
}

pub fn use_of_an_action(
    arguments: &BTreeMap<String, Vec<Piece>>,
    held: &Capability,
    facts: Option<&OpFacts>,
) -> String {
    let sinks = reached_by_an_action(&held.op, arguments, held, facts);
    reaching(held.to_string(), &sinks)
}

struct Finder<'f, F> {
    ops: &'f F,
    copies: BTreeMap<String, BTreeSet<String>>,
}

impl<'o, F: Fn(&str) -> Option<&'o OpSpec>> Finder<'_, F> {
    fn facts(&self, op: &str) -> Option<OpFacts> {
        let known = || (self.ops)(op).map_or_else(OpFacts::unknown, OpSpec::facts);
        (!is_syscall(op)).then(known)
    }

    fn note_copies(&mut self, body: &[Step]) {
        for step in body {
            match step {
                Step::Act {
                    op,
                    arguments,
                    can,
                    into: Some(into),
                    ..
                } if (self.ops)(op).is_some_and(OpSpec::gives_a_copy) => {
                    let from = copied_from(op, arguments, self.facts(op).as_ref());
                    let mut scopes = can.iter().filter_map(|held| match &held.scope {
                        Some(Scope::Path(folder)) => Some(folder.clone()),
                        _ => None,
                    });
                    let folder = scopes.next_back().unwrap_or_else(|| pattern(&from));
                    let known = self.copies.entry(into.clone()).or_default();
                    known.insert(origin_of(&folder, node_of(op)));
                }
                Step::If {
                    then, otherwise, ..
                } => {
                    self.note_copies(then);
                    self.note_copies(otherwise);
                }
                Step::Parallel { branches, .. } => self.note_copies(branches),
                Step::ForEach(repeated) => self.note_copies(&repeated.body),
                _ => {}
            }
        }
    }

    fn told(&self, held: &Capability, sinks: &[Sink]) -> String {
        let can = match held.copy() {
            Some(copy) => {
                let origins = self.copies.get(copy).into_iter().flatten();
                let origins: Vec<String> = origins.cloned().collect();
                format!("{} in a copy {}", held.op, join_with(&origins, "or"))
            }
            None => held.to_string(),
        };
        reaching(can, sinks)
    }

    fn action(
        &self,
        line: u32,
        op: &str,
        arguments: &BTreeMap<String, Vec<Piece>>,
        held: &Capability,
    ) -> Use {
        let facts = self.facts(&held.op);
        let sinks = reached_by_an_action(op, arguments, held, facts.as_ref());
        let sends = facts.is_some_and(|facts| facts.class == OpClass::Emit);
        Use {
            line,
            what: self.told(held, &sinks),
            for_each_item: false,
            times: (!sends).then_some(1),
            messages: sends.then_some(1),
            sends,
        }
    }

    fn model(&self, line: u32, can: &[Capability], limits: Option<&Limits>) -> Option<Use> {
        let mut sends = false;
        let mut tools: Vec<String> = can
            .iter()
            .map(|held| {
                let facts = self.facts(&held.op);
                let sinks = reached_by_a_model(held, facts.as_ref());
                sends |= facts.is_some_and(|facts| facts.class == OpClass::Emit);
                self.told(held, &sinks)
            })
            .collect();
        tools.sort();
        let tools = join_with(&tools, "and");
        let what = match limits {
            Some(limits) => format!("agent using {tools}, up to {limits}"),
            None if can.is_empty() => return None,
            None => format!("model using {tools}"),
        };
        Some(Use {
            line,
            what,
            for_each_item: false,
            times: Some(1),
            messages: None,
            sends,
        })
    }

    fn uses_of(&self, step: &Step) -> Vec<Use> {
        match step {
            Step::Act {
                line,
                op,
                arguments,
                can,
                ..
            } => {
                let held = can.iter();
                held.map(|held| self.action(*line, op, arguments, held))
                    .collect()
            }
            Step::Instruct { line, can, .. } => self.model(*line, can, None).into_iter().collect(),
            Step::Agent {
                line, can, limits, ..
            } => self.model(*line, can, Some(limits)).into_iter().collect(),
            Step::If {
                then, otherwise, ..
            } => joined(self.uses(then), self.uses(otherwise), u64::max),
            Step::Parallel { branches, .. } => self.uses(branches),
            Step::ForEach(repeated) => {
                let messages = repeated.messages.map(|quota| u64::from(quota.most.get()));
                let uses = self.uses(&repeated.body).into_iter();
                uses.map(|found| found.repeated(repeated.line, messages))
                    .collect()
            }
            Step::Decide { .. } | Step::Return { .. } => Vec::new(),
        }
    }

    fn uses(&self, body: &[Step]) -> Vec<Use> {
        let each = body.iter().map(|step| self.uses_of(step));
        each.fold(Vec::new(), |uses, others| {
            joined(uses, others, u64::saturating_add)
        })
    }
}

pub fn needs<'o>(body: &[Step], ops: &impl Fn(&str) -> Option<&'o OpSpec>) -> Vec<Need> {
    let mut finder = Finder {
        ops,
        copies: BTreeMap::new(),
    };
    finder.note_copies(body);
    let uses = finder.uses(body).into_iter();
    uses.map(|found| Need {
        line: found.line,
        permission: found.permission(),
    })
    .collect()
}

pub fn allow_line(part: &str, permission: &str) -> String {
    format!("Allow {part} to {permission}")
}

pub(crate) fn permissions_of<'o>(
    part: &str,
    body: &[Step],
    ops: &impl Fn(&str) -> Option<&'o OpSpec>,
) -> Vec<String> {
    let needs = needs(body, ops).into_iter();
    needs
        .map(|need| allow_line(part, &need.permission))
        .collect()
}
