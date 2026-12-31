use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::command::RUN_NODE;
use crate::destinations::PLACES;
use crate::exe::valid_segment;
use crate::flows::OpFacts;
pub use crate::phrase::{Phrase, PhrasePart};
use crate::{Confidentiality, Schema, join_with};

pub const PROGRAM_NAME: &str = "{program}";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DriverClass {
    Core,
    Accelerator,
    Device,
}

impl DriverClass {
    pub fn label(self) -> &'static str {
        match self {
            DriverClass::Core => "core",
            DriverClass::Accelerator => "accelerator",
            DriverClass::Device => "device",
        }
    }
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum OpClass {
    Observe,
    Change,
    Execute,
    Emit,
    #[default]
    Commit,
}

impl OpClass {
    pub fn label(self) -> &'static str {
        match self {
            OpClass::Observe => "observe",
            OpClass::Change => "change",
            OpClass::Execute => "execute",
            OpClass::Emit => "emit",
            OpClass::Commit => "commit",
        }
    }

    pub fn reaches_outside(self) -> bool {
        matches!(self, OpClass::Emit | OpClass::Commit)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub confidentiality: Confidentiality,
    pub exports: bool,
    #[serde(default = "effectful")]
    pub effects: bool,
    #[serde(default)]
    pub class: OpClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub destinations: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phrases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returns: Option<Schema>,
}

fn effectful() -> bool {
    true
}

impl OpSpec {
    pub fn node(&self) -> &str {
        self.name
            .split_once('.')
            .map_or(self.name.as_str(), |(node, _)| node)
    }

    fn check(&self, runs_in_a_box: bool) -> Result<(), String> {
        let (name, class) = (&self.name, self.class.label());
        if self.class == OpClass::Observe && self.effects {
            return Err(format!(
                "`{name}` is of class {class} and cannot have effects"
            ));
        }
        if self.exports && !matches!(self.class, OpClass::Observe | OpClass::Emit) {
            return Err(format!(
                "`{name}` exports and is of class {class}: only observe and emit can export"
            ));
        }
        if let Some(mode) = self.mode.as_ref().filter(|mode| !valid_segment(mode)) {
            return Err(format!(
                "`{name}` declares the mode `{mode}`, which must be one lowercase word"
            ));
        }
        if let Some(unknown) = self.destinations.iter().find(|name| !self.takes(name)) {
            return Err(format!(
                "`{name}` declares the destination `{unknown}`, which is not a parameter"
            ));
        }
        self.check_places()?;
        if self.exports && self.class == OpClass::Observe && self.destinations.is_empty() {
            return Err(format!(
                "`{name}` exports and must declare its destinations"
            ));
        }
        if self.class.reaches_outside() && self.destinations.is_empty() {
            let origin = if self.class == OpClass::Commit {
                ", like any operation that declares no class,"
            } else {
                ""
            };
            return Err(format!(
                "`{name}` is of class {class}{origin} and must declare its destinations"
            ));
        }
        let can_be_pure =
            self.class == OpClass::Observe || (runs_in_a_box && self.class == OpClass::Execute);
        if !self.effects && !can_be_pure {
            return Err(format!(
                "`{name}` is of class {class} and must have effects"
            ));
        }
        Ok(())
    }

    fn check_places(&self) -> Result<(), String> {
        let Some(place) = PLACES.into_iter().find(|place| self.takes(place)) else {
            return Ok(());
        };
        let destinations = self.destinations.iter().map(String::as_str);
        let places = PLACES.into_iter().filter(|name| self.takes(name));
        match destinations.chain(places).find(|name| *name != place) {
            Some(other) => Err(format!(
                "`{}` takes `{place}` and also the destination `{other}`: a path or a url must be the only one",
                self.name
            )),
            None => Ok(()),
        }
    }

    pub fn facts(&self) -> OpFacts {
        OpFacts {
            ceiling: Confidentiality::Confidential,
            class: self.class,
            exports: self.exports,
            confidentiality: self.confidentiality,
            destinations: self.destinations.clone(),
        }
    }

    fn takes(&self, parameter: &str) -> bool {
        self.parameters
            .get("properties")
            .is_some_and(|properties| properties.get(parameter).is_some())
    }

    fn unnamed_destination(&self, phrase: &Phrase) -> Option<&String> {
        self.destinations
            .iter()
            .find(|name| !phrase.holes().any(|hole| hole == *name))
    }

    pub fn read_phrases(&self) -> Result<Vec<Phrase>, String> {
        self.phrases
            .iter()
            .map(|text| {
                Phrase::read(text, &self.parameters)
                    .and_then(|phrase| match self.unnamed_destination(&phrase) {
                        Some(name) => Err(format!("does not name the destination `{name}`")),
                        None => Ok(phrase),
                    })
                    .map_err(|problem| format!("the phrase `{text}` of `{}` {problem}", self.name))
            })
            .collect()
    }
}

pub fn read_phrases<'o>(
    ops: impl IntoIterator<Item = &'o OpSpec>,
) -> Result<Vec<(&'o OpSpec, Phrase)>, String> {
    let mut read: Vec<(&OpSpec, &str, Phrase)> = Vec::new();
    for op in ops {
        for (phrase, text) in op.read_phrases()?.into_iter().zip(&op.phrases) {
            let of_the_node = || read.iter().filter(|(other, ..)| other.node() == op.node());
            if let Some((other, ..)) = of_the_node().find(|(.., known)| *known == phrase) {
                return Err(format!(
                    "`{}` and `{}` have the same phrase `{text}`",
                    other.name, op.name
                ));
            }
            let confused = of_the_node()
                .find(|(other, _, known)| other.name != op.name && known.is_confused_with(&phrase));
            if let Some((other, known, _)) = confused {
                return Err(format!(
                    "`{}` and `{}` cannot be told apart: a line that starts like `{known}` can also start like `{text}`",
                    other.name, op.name
                ));
            }
            read.push((op, text, phrase));
        }
    }
    Ok(read
        .into_iter()
        .map(|(op, _, phrase)| (op, phrase))
        .collect())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub driver: String,
    pub version: u32,
    pub class: DriverClass,
    pub abi: Vec<u32>,
    pub flags: Vec<String>,
    pub ops: Vec<OpSpec>,
}

pub fn name_in(prefix: &str, op: &str) -> String {
    let action = op.split_once('.').map_or(op, |(_, action)| action);
    format!("{prefix}.{action}")
}

impl Manifest {
    pub fn in_node(&self, prefix: &str) -> Result<Manifest, String> {
        let mut named = self.clone();
        let mut taken: BTreeMap<String, &str> = BTreeMap::new();
        for (spec, own) in named.ops.iter_mut().zip(&self.ops) {
            spec.name = name_in(prefix, &own.name);
            let other = taken.insert(spec.name.clone(), &own.name);
            if let Some(other) = other.filter(|other| *other != own.name) {
                return Err(format!(
                    "driver \"{}\" names {} and both would be `{}` in its node",
                    self.driver,
                    join_with(&[format!("`{other}`"), format!("`{}`", own.name)], "and"),
                    spec.name
                ));
            }
        }
        Ok(named)
    }

    pub fn check(&self) -> Result<(), String> {
        let runs_in_a_box = self.driver == RUN_NODE;
        self.ops.iter().try_for_each(|op| op.check(runs_in_a_box))?;
        read_phrases(&self.ops).map(|_| ())
    }

    pub fn digest(&self) -> String {
        let bytes = serde_json::to_vec(self).expect("a manifest always serializes");
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}
