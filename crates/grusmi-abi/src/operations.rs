use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::command::{command_of, command_op};
use crate::device::{OpClass, OpSpec};
use crate::flows::OpFacts;
use crate::{Confidentiality, Executable, NodeIdentity, is_syscall};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    pub class: OpClass,
    pub exports: bool,
    pub confidentiality: Confidentiality,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub destinations: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeIdentity>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Offer<'o> {
    pub spec: &'o OpSpec,
    pub node: Option<&'o NodeIdentity>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worsening {
    pub told: String,
    pub values: Option<String>,
}

impl fmt::Display for Worsening {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.told)?;
        match &self.values {
            Some(values) => write!(formatter, ": {values}"),
            None => Ok(()),
        }
    }
}

impl From<Offer<'_>> for Operation {
    fn from(offer: Offer<'_>) -> Operation {
        let Offer { spec, node } = offer;
        Operation {
            class: spec.class,
            exports: spec.exports,
            confidentiality: spec.confidentiality,
            destinations: spec.destinations.clone(),
            mode: spec.mode.clone(),
            node: node.cloned(),
        }
    }
}

impl Operation {
    fn worse_as(&self, now: &Operation) -> Option<String> {
        if now.node != self.node {
            return Some("goes through a node that changed".to_owned());
        }
        if now.class > self.class {
            return Some(format!("is of class {}", now.class.label()));
        }
        if now.exports && !self.exports {
            return Some("sends data out".to_owned());
        }
        if now.confidentiality > self.confidentiality {
            return Some("gives confidential data".to_owned());
        }
        (now.destinations != self.destinations).then(|| "has other destinations".to_owned())
    }

    fn changes_of_the_node(&self, now: &Operation) -> Option<String> {
        let (before, now) = (self.node.as_ref()?, now.node.as_ref()?);
        let changes = now.changes_since(before);
        (!changes.is_empty()).then(|| changes.join(", "))
    }
}

impl Executable {
    fn known_operations<'o>(
        &self,
        known: &impl Fn(&str) -> Option<Offer<'o>>,
    ) -> BTreeMap<String, Option<Operation>> {
        self.can
            .iter()
            .map(|held| held.op.as_str())
            .filter(|op| !is_syscall(op) && command_of(op).is_none())
            .map(|op| (op.to_owned(), known(op).map(Operation::from)))
            .collect()
    }

    pub fn pin_operations<'o>(&mut self, known: &impl Fn(&str) -> Option<Offer<'o>>) {
        self.operations = self.known_operations(known);
    }

    pub fn has_the_operations<'o>(&self, known: &impl Fn(&str) -> Option<Offer<'o>>) -> bool {
        self.operations == self.known_operations(known)
    }

    pub fn approved_facts(&self, op: &str) -> Option<OpFacts> {
        if let Some(name) = command_of(op) {
            return Some(command_op(name, self.commands.get(name)?).facts());
        }
        let approved = self.operations.get(op)?.as_ref()?;
        Some(OpFacts {
            class: approved.class,
            exports: approved.exports,
            confidentiality: approved.confidentiality,
            destinations: approved.destinations.clone(),
            ..OpFacts::unknown()
        })
    }

    pub fn worse_operation<'o>(
        &self,
        known: &impl Fn(&str) -> Option<Offer<'o>>,
    ) -> Option<Worsening> {
        self.known_operations(known).iter().find_map(|(op, now)| {
            let now = now.as_ref()?;
            match self.operations.get(op).and_then(Option::as_ref) {
                Some(approved) => {
                    let change = approved.worse_as(now)?;
                    Some(Worsening {
                        told: format!("`{op}` {change} since the program was approved"),
                        values: approved.changes_of_the_node(now),
                    })
                }
                None => Some(Worsening {
                    told: format!("no node offered `{op}` when the program was approved"),
                    values: None,
                }),
            }
        })
    }
}
