use std::fmt;
use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use crate::exe::Step;
use crate::{Quota, Schema, valid_variable};

pub const MAX_AT_ONCE: u32 = 16;
pub const MAX_ITEMS: usize = 1000;
pub const PART: &str = "part";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub number: u32,
    pub total: u32,
}

impl fmt::Display for Item {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "item {} of {}", self.number, self.total)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Over {
    Items(String),
    Parts(String),
}

impl Over {
    pub fn name(&self) -> &String {
        match self {
            Over::Items(name) | Over::Parts(name) => name,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Collect {
    pub var: String,
    pub into: String,
    pub schema: Schema,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Loop {
    pub line: u32,
    pub each: String,
    pub over: Over,
    pub schema: Schema,
    pub at_once: NonZeroU32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<Quota>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collect: Option<Collect>,
    pub body: Vec<Step>,
}

impl fmt::Display for Loop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.over {
            Over::Items(name) => write!(f, "For each {} in {{{name}}}", self.each),
            Over::Parts(name) => write!(f, "For each {} of {{{name}}}", self.each),
        }
    }
}

impl Loop {
    pub(crate) fn check(&self) -> Result<(), String> {
        let line = self.line;
        if self.at_once.get() > MAX_AT_ONCE {
            return Err(format!(
                "line {line}: a loop runs at most {MAX_AT_ONCE} items at once"
            ));
        }
        if !valid_variable(&self.each) {
            return Err(format!(
                "line {line}: invalid variable name: {:?}",
                self.each
            ));
        }
        match misplaced_in_a_loop(&self.body) {
            Some((line, word)) => Err(format!("line {line}: {word} cannot go inside a loop")),
            None => Ok(()),
        }
    }
}

pub fn misplaced_in_a_loop(body: &[Step]) -> Option<(u32, &'static str)> {
    body.iter().find_map(|step| match step {
        Step::Return { line, .. } => Some((*line, "Return")),
        Step::Parallel { line, .. } => Some((*line, "In parallel")),
        Step::ForEach(inner) => Some((inner.line, "another loop")),
        Step::If {
            then, otherwise, ..
        } => misplaced_in_a_loop(then).or_else(|| misplaced_in_a_loop(otherwise)),
        Step::Instruct { .. } | Step::Act { .. } | Step::Agent { .. } | Step::Decide { .. } => None,
    })
}

pub(crate) fn loops(body: &[Step]) -> Vec<&Loop> {
    body.iter()
        .flat_map(|step| match step {
            Step::ForEach(found) => vec![found],
            Step::If {
                then, otherwise, ..
            } => [loops(then), loops(otherwise)].concat(),
            _ => Vec::new(),
        })
        .collect()
}
