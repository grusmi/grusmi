use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::command::{RUN_NODE, operation};
use grusmi_abi::copies::COPY_NODE;
use grusmi_abi::destinations::{Listed, WrittenDestination, goes_to, not_admitted};
use grusmi_abi::device::{OpClass, OpSpec, Phrase, read_phrases};
use grusmi_abi::flows::{OpFacts, node_of};
use grusmi_abi::{Confidentiality, FILES_NODE, FILES_PREFIX, SYS_REQUEST_HUMAN, SYS_TELL, Schema};
use serde_json::json;

use crate::CompileError;
use crate::calls::named_neighbours;
use crate::parts::{MOST_PARTS, Parts, check_length, is_part, valid_part_name};

const KERNEL: &str = "the kernel";
pub(crate) const PATH: &str = "path";
pub(crate) const URL: &str = "url";
const RUN: &str = "run";
const PLACES: [&str; 2] = [PATH, URL];

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub(crate) op: String,
    pub(crate) phrase: Phrase,
    class: OpClass,
    destinations: Vec<String>,
    pub(crate) returns: Option<Schema>,
    copy: Option<String>,
}

impl Entry {
    pub(crate) fn chooses_a_place(&self, hole: &str) -> bool {
        PLACES.contains(&hole) || self.destinations.iter().any(|name| name == hole)
    }

    pub(crate) fn takes_a_copy(&self, hole: &str) -> bool {
        self.copy.as_deref() == Some(hole)
    }

    pub(crate) fn needs_a_copy(&self) -> bool {
        self.copy.is_some()
    }

    pub(crate) fn gives_a_copy(&self) -> bool {
        self.returns == Some(Schema::Resource)
    }

    pub(crate) fn reaches_outside(&self) -> bool {
        self.class.reaches_outside()
    }

    pub(crate) fn only_observes(&self) -> bool {
        self.class == OpClass::Observe
    }

    pub(crate) fn node(&self) -> &str {
        self.op.split_once('.').map_or(KERNEL, |(node, _)| node)
    }
}

#[derive(Clone, Debug)]
pub struct Phrases {
    entries: Vec<Entry>,
    specs: BTreeMap<String, OpSpec>,
    facts: BTreeMap<String, OpFacts>,
    places: BTreeMap<String, Listed>,
    modes: BTreeMap<String, String>,
    only_in_lines: BTreeSet<String>,
    parts: Parts,
    named: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KnownCommand {
    OnData,
    OnACopy,
    Free,
}

pub(crate) struct Operation<'p> {
    pub(crate) name: &'p str,
    pub(crate) facts: &'p OpFacts,
    pub(crate) mode: Option<&'p str>,
}

impl Operation<'_> {
    pub(crate) fn takes_a(&self, place: &str) -> bool {
        self.facts.destinations.iter().any(|name| name == place)
    }
}

fn of_the_kernel(op: &str, text: &str, parameter: &str) -> Entry {
    let parameters = json!({
        "properties": { parameter: { "type": "string" } },
        "required": [parameter],
    });
    Entry {
        op: op.to_owned(),
        phrase: Phrase::of_the_kernel(text, &parameters)
            .expect("the phrases of the kernel are valid"),
        class: OpClass::Change,
        destinations: Vec::new(),
        returns: None,
        copy: None,
    }
}

impl Phrases {
    pub fn builtin() -> Phrases {
        Phrases {
            entries: vec![
                of_the_kernel(SYS_TELL, "Tell the operator {text}", "text"),
                of_the_kernel(SYS_REQUEST_HUMAN, "Ask the operator {question}", "question"),
            ],
            specs: BTreeMap::new(),
            facts: BTreeMap::new(),
            places: BTreeMap::new(),
            modes: BTreeMap::new(),
            only_in_lines: BTreeSet::new(),
            parts: Parts::new(),
            named: BTreeSet::new(),
        }
    }

    pub fn new<'o>(ops: impl IntoIterator<Item = &'o OpSpec>) -> Result<Phrases, String> {
        let ops: Vec<&OpSpec> = ops.into_iter().collect();
        let mut phrases = Phrases::builtin();
        phrases.facts = ops.iter().map(|op| (op.name.clone(), op.facts())).collect();
        phrases.specs = ops
            .iter()
            .map(|op| (op.name.clone(), OpSpec::clone(op)))
            .collect();
        phrases.modes = ops
            .iter()
            .filter_map(|op| Some((op.name.clone(), op.mode.clone()?)))
            .collect();
        phrases.only_in_lines = ops
            .iter()
            .filter(|op| op.gives_a_copy() || op.copy_parameter().is_some())
            .map(|op| op.name.clone())
            .collect();
        for (op, phrase) in read_phrases(ops)? {
            phrases.entries.push(Entry {
                op: op.name.clone(),
                phrase,
                class: op.class,
                destinations: op.destinations.clone(),
                returns: op.returns.clone(),
                copy: op.copy_parameter().map(str::to_owned),
            });
        }
        Ok(phrases)
    }

    pub fn limited(mut self, ceiling: impl Fn(&str) -> Option<Confidentiality>) -> Phrases {
        for (op, facts) in &mut self.facts {
            facts.ceiling = ceiling(op).unwrap_or(facts.ceiling);
        }
        self
    }

    pub fn reaching(self, places: impl Fn(&str) -> Option<Listed>) -> Phrases {
        let ops = self.facts.keys();
        let places = ops
            .filter_map(|op| Some((op.clone(), places(op)?)))
            .collect();
        Phrases { places, ..self }
    }

    pub fn refuses(&self, written: &WrittenDestination) -> Option<String> {
        let WrittenDestination {
            op,
            parameter,
            address,
            ..
        } = written;
        let places = self.places(op, parameter)?;
        let refused = !goes_to(parameter, places, address);
        refused.then(|| not_admitted(node_of(op), op, parameter, address))
    }

    pub(crate) fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub(crate) fn places(&self, op: &str, hole: &str) -> Option<&[String]> {
        self.places.get(op)?.get(hole).map(Vec::as_slice)
    }

    pub fn with_parts(self, parts: Parts) -> Phrases {
        Phrases { parts, ..self }
    }

    pub fn with_nodes(self, names: impl IntoIterator<Item = String>) -> Phrases {
        Phrases {
            named: names.into_iter().collect(),
            ..self
        }
    }

    pub(crate) fn has_node(&self, name: &str) -> bool {
        self.named.contains(name) || self.nodes().contains(name)
    }

    pub(crate) fn of_node(&self, name: &str) -> Vec<&Entry> {
        let offered = |prefix: &str| -> Vec<&Entry> {
            let entries = self.entries.iter();
            entries.filter(|entry| entry.node() == prefix).collect()
        };
        let own = offered(name);
        if own.is_empty() && name == FILES_NODE {
            return offered(FILES_PREFIX);
        }
        own
    }

    pub(crate) fn part(&self, name: &str) -> Option<&str> {
        self.parts.get(name).map(String::as_str)
    }

    pub(crate) fn has_part(&self, name: &str) -> bool {
        self.part(name).is_some_and(is_part)
    }

    pub(crate) fn check_parts(&self, source: &str) -> Result<(), CompileError> {
        let neighbours = named_neighbours(source);
        let names = self.parts.keys();
        let (loose, others): (Vec<&String>, Vec<&String>) =
            names.partition(|name| neighbours.contains(*name));
        if loose.len().max(others.len()) > MOST_PARTS {
            let message = format!("a program has at most {MOST_PARTS} parts");
            return Err(CompileError::new(1, message));
        }
        for (name, text) in &self.parts {
            if !valid_part_name(name) {
                let message = format!("`{name}` is not the name of a part");
                return Err(CompileError::new(1, message));
            }
            check_length(text).map_err(|error| error.within(name))?;
        }
        Ok(())
    }

    pub(crate) fn spec(&self, op: &str) -> Option<&OpSpec> {
        self.specs.get(op)
    }

    pub fn facts(&self, op: &str) -> Option<OpFacts> {
        self.facts.get(op).cloned()
    }

    pub(crate) fn nodes(&self) -> BTreeSet<&str> {
        self.facts
            .keys()
            .filter_map(|op| op.split_once('.'))
            .map(|(node, _)| node)
            .filter(|node| ![COPY_NODE, RUN_NODE].contains(node))
            .collect()
    }

    pub(crate) fn operations(&self, node: &str) -> Vec<Operation<'_>> {
        self.facts
            .iter()
            .filter(|(op, _)| op.split_once('.').is_some_and(|(known, _)| known == node))
            .filter(|(op, _)| !self.only_in_lines.contains(*op))
            .map(|(name, facts)| Operation {
                name,
                facts,
                mode: self.modes.get(name).map(String::as_str),
            })
            .collect()
    }

    pub(crate) fn command(&self, name: &str) -> Option<KnownCommand> {
        let op = operation(name);
        self.facts.get(&op)?;
        Some(match self.modes.get(&op).map(String::as_str) {
            Some(RUN) if self.only_in_lines.contains(&op) => KnownCommand::OnACopy,
            Some(RUN) => KnownCommand::Free,
            _ => KnownCommand::OnData,
        })
    }

    pub(crate) fn starting(&self, line: &str) -> Vec<&Entry> {
        self.entries
            .iter()
            .filter(|entry| entry.phrase.starts(line))
            .collect()
    }

    pub(crate) fn of_verb(&self, verb: &str) -> Vec<&Entry> {
        self.entries
            .iter()
            .filter(|entry| entry.phrase.verb() == verb)
            .collect()
    }

    pub fn verbs(&self) -> BTreeMap<&str, Vec<&str>> {
        let mut verbs: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for entry in &self.entries {
            verbs
                .entry(entry.phrase.verb())
                .or_default()
                .push(&entry.op);
        }
        verbs
    }
}
