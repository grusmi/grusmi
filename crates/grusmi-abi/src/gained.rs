use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use crate::NodeIdentity;
use crate::command::Command;
use crate::device::{OpClass, OpSpec};
use crate::exe::{Capability, Executable, Limits, Piece, Share};
use crate::flows::{Sink, Source, node_of};
use crate::review::inspect;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Origin {
    pub node: String,
    pub folder: Vec<Piece>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Power {
    pub can: Capability,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copies_of: Option<BTreeSet<Origin>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deed {
    pub power: Power,
    pub class: Option<OpClass>,
    pub to: Vec<Sink>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Leaving {
    pub source: Source,
    pub sink: Sink,
    pub confidential: bool,
    pub untrusted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shared {
    pub source: String,
    pub source_node: Option<String>,
    pub destination: String,
    pub destination_node: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Working {
    pub tools: Vec<Power>,
    pub can_send: bool,
    pub agent: Option<Limits>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fact {
    Does(Deed),
    Copies(Origin),
    Goes {
        node: String,
        identity: NodeIdentity,
    },
    Runs {
        op: String,
        command: Command,
    },
    Leaves(Leaving),
    Shares(Shared),
    Works(Working),
    Repeats(Power),
    Sends {
        to: BTreeSet<Sink>,
        most: NonZeroU32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub fact: Fact,
    pub told: String,
}

#[derive(Default)]
pub(crate) struct Origins(BTreeMap<String, BTreeSet<Origin>>);

impl Origins {
    pub(crate) fn add(&mut self, name: &str, origin: Origin) {
        self.0.entry(name.to_owned()).or_default().insert(origin);
    }

    pub(crate) fn named(&self) -> impl Iterator<Item = (&str, &Origin)> {
        let names = self.0.iter();
        names.flat_map(|(name, origins)| origins.iter().map(move |origin| (name.as_str(), origin)))
    }

    pub(crate) fn power(&self, can: &Capability) -> Power {
        let Some(name) = can.copy() else {
            return Power {
                can: can.clone(),
                copies_of: None,
            };
        };
        Power {
            can: Capability {
                op: can.op.clone(),
                scope: None,
            },
            copies_of: Some(self.0.get(name).cloned().unwrap_or_default()),
        }
    }
}

impl From<&Share> for Shared {
    fn from(share: &Share) -> Shared {
        Shared {
            source: share.source.clone(),
            source_node: share.source_node.clone(),
            destination: share.destination.clone(),
            destination_node: share.destination_node.clone(),
        }
    }
}

impl Power {
    fn covers(&self, now: &Power) -> bool {
        let are_as_many = match (&self.copies_of, &now.copies_of) {
            (Some(before), Some(now)) => now.is_subset(before),
            (before, now) => before.is_none() && now.is_none(),
        };
        are_as_many && self.can.covers(&now.can)
    }
}

fn sink_covers(before: &Sink, now: &Sink) -> bool {
    match (before, now) {
        (Sink::Anywhere(op), Sink::Address { node, .. }) => node_of(op) == node,
        (before, now) => before == now,
    }
}

fn reaches_all(before: &BTreeSet<Sink>, now: &BTreeSet<Sink>) -> bool {
    let is_known = |place: &Sink| before.iter().any(|known| sink_covers(known, place));
    now.iter().all(is_known)
}

fn reaches_the_same(before: &[Sink], now: &[Sink]) -> bool {
    before.len() == now.len()
        && before
            .iter()
            .zip(now)
            .all(|(before, now)| sink_covers(before, now))
}

impl Deed {
    fn covers(&self, now: &Deed) -> bool {
        let is_as_strong = match (self.class, now.class) {
            (Some(before), Some(now)) => now <= before,
            (before, now) => before == now,
        };
        let is_free = self.to.iter().any(|to| matches!(to, Sink::Anywhere(_)));
        let is_the_same_or_free = is_free || self.to.is_empty() || self.power == now.power;
        is_as_strong
            && is_the_same_or_free
            && self.power.covers(&now.power)
            && (is_free || reaches_the_same(&self.to, &now.to))
    }
}

impl Leaving {
    fn covers(&self, now: &Leaving) -> bool {
        (&self.source, &self.sink) == (&now.source, &now.sink)
            && self.confidential >= now.confidential
            && self.untrusted >= now.untrusted
    }
}

fn within(before: Option<NonZeroU32>, now: Option<NonZeroU32>) -> bool {
    match (before, now) {
        (None, _) => true,
        (Some(before), Some(now)) => now <= before,
        (Some(_), None) => false,
    }
}

fn limits_cover(before: &Limits, now: &Limits) -> bool {
    within(before.actions, now.actions)
        && within(before.minutes, now.minutes)
        && now.messages.map_or(0, u32::from) <= before.messages.map_or(0, u32::from)
}

impl Working {
    fn covers(&self, now: &Working) -> bool {
        let is_as_free = match (&self.agent, &now.agent) {
            (Some(before), Some(now)) => limits_cover(before, now),
            (before, now) => before.is_none() && now.is_none(),
        };
        let has = |tool: &Power| self.tools.iter().any(|known| known.covers(tool));
        is_as_free && self.can_send >= now.can_send && now.tools.iter().all(has)
    }
}

fn command_covers(before: &Command, now: &Command) -> bool {
    let same = Command {
        phrase: now.phrase.clone(),
        memory_mb: now.memory_mb,
        seconds: now.seconds,
        protected: now.protected.clone(),
        ..before.clone()
    };
    let protects = |path: &String| now.protected.contains(path);
    same == *now
        && now.memory_mb <= before.memory_mb
        && now.seconds <= before.seconds
        && before.protected.iter().all(protects)
}

impl Fact {
    fn covers(&self, now: &Fact) -> bool {
        match (self, now) {
            (Fact::Does(before), Fact::Does(now)) => before.covers(now),
            (Fact::Copies(before), Fact::Copies(now)) => before == now,
            (Fact::Goes { .. }, Fact::Goes { .. }) => self == now,
            (
                Fact::Runs {
                    op: before,
                    command: known,
                },
                Fact::Runs { op, command },
            ) => before == op && command_covers(known, command),
            (Fact::Leaves(before), Fact::Leaves(now)) => before.covers(now),
            (Fact::Shares(before), Fact::Shares(now)) => before == now,
            (Fact::Works(before), Fact::Works(now)) => before.covers(now),
            (Fact::Repeats(before), Fact::Repeats(now)) => before.covers(now),
            (
                Fact::Sends {
                    to: before,
                    most: known,
                },
                Fact::Sends { to, most },
            ) => most <= known && reaches_all(before, to),
            _ => false,
        }
    }

    fn is_counted(&self) -> bool {
        matches!(self, Fact::Works(_))
    }
}

struct Pairing<'f> {
    before: &'f [Fact],
    now: Vec<&'f Fact>,
    taken: Vec<Option<usize>>,
}

impl Pairing<'_> {
    fn places(&mut self, index: usize, tried: &mut BTreeSet<usize>) -> bool {
        for place in 0..self.before.len() {
            if !self.before[place].covers(self.now[index]) || !tried.insert(place) {
                continue;
            }
            let is_free = self.taken[place].is_none_or(|other| self.places(other, tried));
            if is_free {
                self.taken[place] = Some(index);
                return true;
            }
        }
        false
    }
}

pub fn granted<'o>(
    executable: &Executable,
    ops: &impl Fn(&str) -> Option<&'o OpSpec>,
) -> Vec<Grant> {
    inspect(executable, ops).1
}

pub fn gained(now: &[Grant], before: &[Fact]) -> Vec<String> {
    let mut pairing = Pairing {
        before,
        now: now.iter().map(|grant| &grant.fact).collect(),
        taken: vec![None; before.len()],
    };
    let mut gained = Vec::new();
    for (index, Grant { fact, told }) in now.iter().enumerate() {
        let is_known = if fact.is_counted() {
            pairing.places(index, &mut BTreeSet::new())
        } else {
            before.iter().any(|known| known.covers(fact))
        };
        if !is_known {
            gained.push(told.clone());
        }
    }
    gained
}
