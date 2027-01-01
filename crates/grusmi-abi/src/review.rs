use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::num::{NonZeroU32, NonZeroU64};

use serde::de::Error;
use serde::{Deserialize, Deserializer, Serialize};

use crate::command::{Command, command_of, operation};
use crate::destinations::is_address;
use crate::device::{OpClass, OpSpec};
use crate::exe::{Capability, Executable, Limits, Piece, Scope, Share, Step, counted};
use crate::flows::{Flow, OpFacts, Sink, Source, flows, node_of, sinks_of, written};
use crate::gained::{Deed, Fact, Grant, Leaving, Origin, Origins, Shared, Working};
use crate::needs::permissions_of;
use crate::places::Places;
use crate::quota::at_most;
use crate::unvisited::Unvisited;
use crate::wording::{Foreign, Reworded, Written, by_others, instructions, rewritten};
use crate::{NodeIdentity, is_syscall, join_with};

const ANYWHERE: &str = "any destination";
const KERNEL: &str = "kernel";
const UNKNOWN: &str = "unknown";
const OBSERVE: &str = "observe";
const PATH: &str = "path";
const ANY_VALUE: &str = "{...}";
const REPEATS: &str = "repeats for each item: ";
const AFTER_THE_CLASSES: usize = OpClass::Commit as usize + 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Action {
    pub class: Option<OpClass>,
    pub can: String,
    pub destinations: Vec<String>,
    pub lines: Vec<u32>,
}

impl Action {
    pub fn op(&self) -> &str {
        self.can.split(' ').next().unwrap_or_default()
    }

    pub fn class_label(&self) -> &'static str {
        let unclassified = if is_syscall(self.op()) {
            KERNEL
        } else {
            UNKNOWN
        };
        self.class.map_or(unclassified, OpClass::label)
    }

    pub fn deed(&self) -> String {
        if self.destinations.is_empty() {
            return self.can.clone();
        }
        format!("{} to {}", self.can, self.destinations.join(", "))
    }

    pub fn label(&self) -> String {
        format!("{} {}", self.class_label(), self.deed())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataFlow {
    pub source: String,
    pub destination: String,
    pub confidential: bool,
    pub untrusted: bool,
    pub shares: Vec<String>,
    pub lines: Vec<u32>,
}

impl DataFlow {
    pub fn level_label(&self) -> &'static str {
        if self.confidential {
            "CONFIDENTIAL"
        } else {
            "public"
        }
    }

    pub fn told(&self) -> String {
        let untrusted = if self.untrusted { ", untrusted" } else { "" };
        format!("{} to {}{untrusted}", self.source, self.destination)
    }

    pub fn route(&self) -> String {
        let route = self.told();
        if self.shares.is_empty() {
            return route;
        }
        format!("{route} ({})", self.shares.join(", "))
    }

    pub fn label(&self) -> String {
        format!("{} {}", self.level_label(), self.route())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resource {
    pub place: String,
    pub modes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub destinations: Vec<String>,
}

impl Resource {
    pub fn label(&self) -> String {
        if self.modes.is_empty() {
            return self.place.clone();
        }
        let modes = format!("{} to {}", self.place, join_with(&self.modes, "and"));
        if self.destinations.is_empty() {
            return modes;
        }
        format!("{modes} to {}", join_with(&self.destinations, "and"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTerms {
    pub resources: Vec<Resource>,
    pub limits: Limits,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sends_to: Vec<String>,
}

impl AgentTerms {
    pub fn label(&self) -> String {
        let resources: Vec<String> = self.resources.iter().map(Resource::label).collect();
        format!(
            "agent using {}, up to {}",
            resources.join(", "),
            self.limits
        )
    }

    fn messages(&self) -> Option<String> {
        let messages = counted(self.limits.messages?.get(), "message");
        let places = join_with(&self.sends_to, "and");
        Some(format!("up to {messages} to {places}"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelStep {
    pub line: u32,
    pub tools: Vec<String>,
    pub can_send: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentTerms>,
}

impl ModelStep {
    fn acts(&self) -> bool {
        self.agent.is_some() || !self.tools.is_empty()
    }

    pub fn work(&self) -> String {
        match &self.agent {
            Some(terms) => terms.label(),
            None if self.tools.is_empty() => "only thinks".to_owned(),
            None => format!("uses {}", self.tools.join(", ")),
        }
    }

    pub fn messages(&self) -> Option<String> {
        self.agent.as_ref().and_then(AgentTerms::messages)
    }

    pub fn label(&self) -> String {
        let work = self.work();
        if !self.can_send {
            return work;
        }
        match (&self.agent, self.messages()) {
            (None, _) => format!("{work} and can send data out"),
            (Some(_), None) => format!("{work}, and can send data out"),
            (Some(_), Some(messages)) => format!("{work}, and can send data out: {messages}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandTerms {
    pub op: String,
    pub terms: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub free: bool,
}

impl CommandTerms {
    pub fn label(&self) -> String {
        format!("{} as {}", self.op, self.terms)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyTerms {
    pub name: String,
    pub folder: String,
    pub node: String,
    pub lines: Vec<u32>,
}

pub(crate) fn origin_of(folder: &str, node: &str) -> String {
    format!("from {folder} of {node}")
}

impl CopyTerms {
    pub fn origin(&self) -> String {
        origin_of(&self.folder, &self.node)
    }
}

impl fmt::Display for CopyTerms {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} {}", self.name, self.origin())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Through {
    pub node: String,
    pub identity: NodeIdentity,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sends: bool,
}

impl Through {
    pub fn is_an_account(&self) -> bool {
        let NodeIdentity {
            settings, secrets, ..
        } = &self.identity;
        self.sends && !(settings.is_empty() && secrets.is_empty())
    }

    pub fn label(&self) -> String {
        format!("{} ({})", self.node, self.identity)
    }
}

fn nodes_behind(executable: &Executable) -> Vec<Through> {
    let mut nodes: BTreeMap<&str, Through> = BTreeMap::new();
    for (op, approved) in &executable.operations {
        let Some(approved) = approved else {
            continue;
        };
        let Some(identity) = &approved.node else {
            continue;
        };
        let name = node_of(op);
        let known = nodes.entry(name).or_insert_with(|| Through {
            node: name.to_owned(),
            identity: identity.clone(),
            sends: false,
        });
        known.sends |= approved.exports || approved.class.reaches_outside();
    }
    nodes.into_values().collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub public_inputs: Vec<String>,
    pub actions: Vec<Action>,
    pub flows: Vec<DataFlow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unused_shares: Vec<String>,
    pub models: Vec<ModelStep>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<Through>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copies: Vec<CopyTerms>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<CommandTerms>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repeats: Vec<Repeated>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sending: Vec<Sending>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub totals: Vec<Total>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text: Vec<Written>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_others: Vec<Foreign>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "places_by_line"
    )]
    pub places: BTreeMap<u32, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unvisited: Vec<Unvisited>,
}

fn places_by_line<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<u32, String>, D::Error> {
    BTreeMap::<String, String>::deserialize(deserializer)?
        .into_iter()
        .map(|(line, place)| Ok((line.parse().map_err(D::Error::custom)?, place)))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Total {
    pub to: String,
    pub most: NonZeroU64,
}

impl Total {
    pub fn label(&self) -> String {
        format!("{} to {}", at_most(self.most.get()), self.to)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sending {
    pub line: u32,
    pub to: Vec<String>,
    pub most: NonZeroU32,
}

impl Sending {
    pub fn label(&self) -> String {
        format!(
            "sends to {}, {}",
            join_with(&self.to, "and"),
            at_most(self.most.get())
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repeated {
    pub line: u32,
    pub what: String,
}

impl Review {
    pub fn label(&self, line: u32) -> String {
        let place = self.places.get(&line);
        place.cloned().unwrap_or_else(|| format!("line {line}"))
    }

    pub fn untrusted_destinations(&self) -> Vec<&str> {
        let places: BTreeSet<&str> = self
            .flows
            .iter()
            .filter(|flow| flow.untrusted)
            .map(|flow| flow.destination.as_str())
            .collect();
        places.into_iter().collect()
    }

    pub fn confidential_destinations(&self) -> Vec<&str> {
        let places: BTreeSet<&str> = self
            .flows
            .iter()
            .filter(|flow| flow.confidential)
            .map(|flow| flow.destination.as_str())
            .collect();
        places.into_iter().collect()
    }

    pub fn warnings(&self) -> Vec<String> {
        let places = self.untrusted_destinations();
        places
            .iter()
            .map(|place| format!("what goes to {place} is mixed with untrusted text"))
            .collect()
    }

    pub fn box_warnings(&self) -> Vec<String> {
        self.commands
            .iter()
            .filter(|command| command.free)
            .map(|command| {
                format!(
                    "an agent writes everything that {} runs, and it changes the copy",
                    command.op
                )
            })
            .collect()
    }

    pub fn repeated(&self, lines: &[u32]) -> Vec<u32> {
        let repeats = |line: &u32| self.repeats.iter().any(|known| known.line == *line);
        lines.iter().copied().filter(repeats).collect()
    }

    pub fn unoffered(&self) -> Vec<&str> {
        let ops: BTreeSet<&str> = self
            .actions
            .iter()
            .filter(|action| action.class.is_none())
            .map(Action::op)
            .filter(|op| !is_syscall(op))
            .collect();
        ops.into_iter().collect()
    }

    fn repeated_deeds(&self) -> Vec<String> {
        let repeats = self.repeats.iter();
        repeats.map(|repeated| repeated.what.clone()).collect()
    }

    fn is_told_next_to(&self, through: &Through, other: &Review) -> bool {
        let mut others = other.nodes.iter();
        through.is_an_account()
            || others.any(|known| known.node == through.node && known.identity != through.identity)
    }

    fn statements(&self, other: &Review) -> Vec<String> {
        let reads = self
            .public_inputs
            .iter()
            .map(|input| format!("reads: the input {input}, which is public"));
        let does = self
            .actions
            .iter()
            .map(|action| format!("does: {}", action.label()));
        let through = self
            .nodes
            .iter()
            .filter(|through| self.is_told_next_to(through, other))
            .map(|through| format!("through: {}", through.label()));
        let runs = self
            .commands
            .iter()
            .map(|command| format!("runs: {}", command.label()));
        let copies = self.copies.iter().map(|copy| format!("copies: {copy}"));
        let boxes = self.box_warnings().into_iter();
        let boxes = boxes.map(|warning| format!("runs: {warning}"));
        let leaves = self
            .flows
            .iter()
            .map(|flow| format!("leaves: {}", flow.label()));
        let unused = self
            .unused_shares
            .iter()
            .map(|share| format!("leaves: {share}, which nothing uses"));
        let warnings = self
            .warnings()
            .into_iter()
            .map(|warning| format!("leaves: {warning}"));
        let (acting, thinking): (Vec<&ModelStep>, Vec<&ModelStep>) =
            self.models.iter().partition(|model| model.acts());
        let models = acting
            .into_iter()
            .chain(thinking.into_iter().take(1))
            .map(|model| format!("models: {}", model.label()));
        let loops = self
            .sending
            .iter()
            .map(|sending| format!("a loop: {}", sending.label()));
        let totals = self
            .totals
            .iter()
            .map(|total| format!("in one run: {}", total.label()));
        reads
            .chain(does)
            .chain(through)
            .chain(copies)
            .chain(runs)
            .chain(boxes)
            .chain(leaves)
            .chain(unused)
            .chain(warnings)
            .chain(models)
            .chain(loops)
            .chain(totals)
            .collect()
    }

    pub fn rewording_since(&self, before: &Review) -> Vec<Reworded> {
        rewritten(&before.text, &self.text)
    }

    pub fn reworded_since(&self, before: &Review) -> Vec<String> {
        let reworded = self.rewording_since(before);
        reworded.iter().map(Reworded::told).collect()
    }

    pub fn changes_since(&self, before: &Review) -> Vec<String> {
        let (now, old) = (self.statements(before), before.statements(self));
        let (repeats, repeated) = (self.repeated_deeds(), before.repeated_deeds());
        let told = |sign: &'static str, what: &'static str, missing: Vec<String>| {
            let missing = missing.into_iter();
            missing.map(move |text| format!("{sign} {what}{text}"))
        };
        told("+", "", missing_in(&old, &now))
            .chain(told("+", REPEATS, missing_in(&repeated, &repeats)))
            .chain(told("-", "", missing_in(&now, &old)))
            .chain(told("-", REPEATS, missing_in(&repeats, &repeated)))
            .collect()
    }
}

fn missing_in(known: &[String], told: &[String]) -> Vec<String> {
    let mut unmatched: Vec<&String> = known.iter().collect();
    let mut missing = Vec::new();
    for text in told {
        match unmatched.iter().position(|known| *known == text) {
            Some(found) => {
                unmatched.swap_remove(found);
            }
            None => missing.push(text.clone()),
        }
    }
    missing
}

type Totals = BTreeMap<String, u64>;

type Deeds = BTreeMap<(usize, String, Vec<String>), (Option<OpClass>, BTreeSet<u32>)>;

fn place_of(capability: &Capability) -> String {
    if let Some(copy) = capability.copy() {
        return command_of(&capability.op).unwrap_or(copy).to_owned();
    }
    match &capability.scope {
        Some(Scope::Host(host)) => format!("https://{host}"),
        Some(Scope::Path(place) | Scope::Resource(place)) => place.clone(),
        Some(Scope::Address(_)) | None => node_of(&capability.op).to_owned(),
    }
}

struct Reviewer<'r, F> {
    ops: &'r F,
    deeds: Deeds,
    models: Vec<ModelStep>,
    copies: Vec<CopyTerms>,
    repeats: Vec<Repeated>,
    sending: Vec<Sending>,
    in_loop: bool,
    origins: Origins,
    done: Vec<(Capability, Vec<Sink>, bool)>,
    receiving: Vec<BTreeSet<Sink>>,
    tools: Vec<Vec<Capability>>,
}

#[derive(Clone, PartialEq, Eq)]
struct Receiver {
    sink: Sink,
    told: String,
}

fn told(receivers: &[Receiver]) -> Vec<String> {
    let mut places: Vec<String> = Vec::new();
    for receiver in receivers {
        if !places.contains(&receiver.told) {
            places.push(receiver.told.clone());
        }
    }
    places
}

fn as_written(pieces: &[Piece]) -> String {
    pieces
        .iter()
        .map(|piece| match piece {
            Piece::Text(text) => text.clone(),
            Piece::Var(name) => format!("{{{name}}}"),
        })
        .collect()
}

pub(crate) fn copied_from(
    op: &str,
    arguments: &BTreeMap<String, Vec<Piece>>,
    facts: Option<&OpFacts>,
) -> Vec<Piece> {
    if let Some(folder) = arguments.get(PATH) {
        return folder.clone();
    }
    let mut from = vec![Piece::Text(op.to_owned())];
    let destinations = facts.map(|facts| facts.destinations.as_slice());
    for (name, pieces) in arguments {
        if destinations.is_some_and(|names| names.contains(name)) {
            from.push(Piece::Text(" ".to_owned()));
            from.extend(pieces.iter().cloned());
        }
    }
    from
}

fn place_among(capability: &Capability, can: &[Capability]) -> String {
    let place = place_of(capability);
    let node = node_of(&capability.op);
    let is_in_another = |other: &Capability| {
        other.copy().is_none() && node_of(&other.op) != node && place_of(other) == place
    };
    if capability.copy().is_none() && can.iter().any(is_in_another) {
        return format!("{place} in {node}");
    }
    place
}

fn resources(can: &[Capability], mode_of: &impl Fn(&str) -> Option<String>) -> Vec<Resource> {
    let mut resources: Vec<Resource> = Vec::new();
    for capability in can {
        let place = place_among(capability, can);
        let mode = mode_of(&capability.op);
        let is_to_someone = matches!(capability.scope, Some(Scope::Address(_)));
        let index = resources
            .iter()
            .position(|known| {
                known.place == place && known.destinations.is_empty() != is_to_someone
            })
            .unwrap_or_else(|| {
                resources.push(Resource {
                    place,
                    modes: Vec::new(),
                    destinations: Vec::new(),
                });
                resources.len() - 1
            });
        let Resource {
            modes,
            destinations,
            ..
        } = &mut resources[index];
        if let Some(Scope::Address(address)) = &capability.scope
            && !destinations.contains(address)
        {
            destinations.push(address.clone());
        }
        match mode {
            Some(mode) if mode == OBSERVE && !modes.contains(&mode) => modes.insert(0, mode),
            Some(mode) if !modes.contains(&mode) => modes.push(mode),
            _ => {}
        }
    }
    resources
}

fn receivers(can: &[Capability], class_of: &impl Fn(&str) -> Option<OpClass>) -> Vec<Receiver> {
    let emitting = can
        .iter()
        .filter(|capability| class_of(&capability.op) == Some(OpClass::Emit));
    emitting
        .map(|capability| Receiver {
            sink: Sink::at(&capability.op, capability.scope.as_ref()),
            told: match &capability.scope {
                Some(Scope::Address(address)) => address.clone(),
                _ => place_of(capability),
            },
        })
        .collect()
}

pub(crate) fn pattern(pieces: &[Piece]) -> String {
    pieces
        .iter()
        .map(|piece| match piece {
            Piece::Text(text) => text.as_str(),
            Piece::Var(_) => ANY_VALUE,
        })
        .collect()
}

fn named_places(op: &str, arguments: &BTreeMap<String, Vec<Piece>>, facts: &OpFacts) -> Vec<Sink> {
    let named = arguments
        .iter()
        .filter(|(name, _)| is_address(name) && facts.destinations.contains(name))
        .map(|(_, pieces)| pieces.as_slice());
    let mut places = Vec::new();
    for pieces in named {
        let is_whole = pieces.iter().all(|piece| matches!(piece, Piece::Text(_)));
        places.push(if is_whole || !facts.leaves() {
            Sink::address(op, &pattern(pieces))
        } else {
            Sink::Anywhere(op.to_owned())
        });
    }
    places
}

pub(crate) fn reached_by_an_action(
    op: &str,
    arguments: &BTreeMap<String, Vec<Piece>>,
    capability: &Capability,
    facts: Option<&OpFacts>,
) -> Vec<Sink> {
    let Some(facts) = facts.filter(|_| capability.op == op) else {
        return Vec::new();
    };
    let named = named_places(op, arguments, facts);
    if named.is_empty() && capability.scope.is_none() && facts.leaves() {
        return sinks_of(op, &facts.destinations, &written(arguments), &[None]);
    }
    named
}

pub(crate) fn reached_by_a_model(capability: &Capability, facts: Option<&OpFacts>) -> Vec<Sink> {
    let is_free = |facts: &&OpFacts| match &capability.scope {
        None => facts.leaves() || facts.destinations.iter().any(|name| is_address(name)),
        Some(Scope::Address(_)) => false,
        Some(_) => facts.destinations.iter().any(|name| is_address(name)),
    };
    match facts.filter(is_free) {
        Some(_) => vec![Sink::Anywhere(capability.op.clone())],
        None => Vec::new(),
    }
}

fn mode_of(op: &OpSpec) -> Option<String> {
    match op.class {
        OpClass::Observe => Some(OBSERVE.to_owned()),
        _ => op.mode.clone(),
    }
}

impl<'o, F: Fn(&str) -> Option<&'o OpSpec>> Reviewer<'_, F> {
    fn facts(&self, op: &str) -> Option<OpFacts> {
        let known = || (self.ops)(op).map_or_else(OpFacts::unknown, OpSpec::facts);
        (!is_syscall(op)).then(known)
    }

    fn receivers(&self, can: &[Capability]) -> Vec<Receiver> {
        receivers(can, &|op| (self.ops)(op).map(|op| op.class))
    }

    fn add_receivers(&self, body: &[Step], known: &mut Vec<Receiver>) {
        for step in body {
            let found = match step {
                Step::Act {
                    op, arguments, can, ..
                } => self.addressees(op, arguments, can),
                Step::Agent { can, .. } => self.receivers(can),
                Step::If {
                    then, otherwise, ..
                } => {
                    self.add_receivers(then, known);
                    self.add_receivers(otherwise, known);
                    continue;
                }
                _ => continue,
            };
            for place in found {
                if !known.contains(&place) {
                    known.push(place);
                }
            }
        }
    }

    fn addressees(
        &self,
        op: &str,
        arguments: &BTreeMap<String, Vec<Piece>>,
        can: &[Capability],
    ) -> Vec<Receiver> {
        let Some(facts) = self.facts(op).filter(|facts| facts.class == OpClass::Emit) else {
            return Vec::new();
        };
        if can.iter().any(|held| held.scope.is_some()) {
            return self.receivers(can);
        }
        let sinks = sinks_of(op, &facts.destinations, &written(arguments), &[None]);
        let receivers = sinks.into_iter().map(|sink| Receiver {
            told: place(&sink),
            sink,
        });
        receivers.collect()
    }

    fn totals(&self, body: &[Step]) -> Totals {
        let mut totals = Totals::new();
        for step in body {
            for (place, most) in self.totals_of(step) {
                let known = totals.entry(place).or_default();
                *known = known.saturating_add(most);
            }
        }
        totals
    }

    fn totals_of(&self, step: &Step) -> Totals {
        let each = |places: Vec<Receiver>, most: Option<NonZeroU32>| -> Totals {
            let most = most.map_or(0, |most| u64::from(most.get()));
            let places = places.into_iter();
            places.map(|place| (place.told, most)).collect()
        };
        match step {
            Step::Act {
                op, arguments, can, ..
            } => each(self.addressees(op, arguments, can), Some(NonZeroU32::MIN)),
            Step::Agent { can, limits, .. } => each(self.receivers(can), limits.messages),
            Step::Parallel { branches, .. } => self.totals(branches),
            Step::ForEach(repeated) => {
                let mut places = Vec::new();
                self.add_receivers(&repeated.body, &mut places);
                each(places, repeated.messages.map(|quota| quota.most))
            }
            Step::If {
                then, otherwise, ..
            } => {
                let mut totals = self.totals(then);
                for (place, most) in self.totals(otherwise) {
                    let known = totals.entry(place).or_default();
                    *known = most.max(*known);
                }
                totals
            }
            Step::Instruct { .. } | Step::Decide { .. } | Step::Return { .. } => Totals::new(),
        }
    }

    fn class_of(&self, capability: &Capability) -> Option<OpClass> {
        (self.ops)(&capability.op).map(|op| op.class)
    }

    fn note(&mut self, capability: &Capability, sinks: Vec<Sink>, line: Option<u32>) {
        let destinations = sinks.iter().map(place).collect();
        let done = (capability.clone(), sinks, self.in_loop);
        if !self.done.contains(&done) {
            self.done.push(done);
        }
        let class = self.class_of(capability);
        let rank = rank(class, capability);
        let key = (rank, capability.to_string(), destinations);
        let (_, lines) = self
            .deeds
            .entry(key)
            .or_insert_with(|| (class, BTreeSet::new()));
        lines.extend(line);
    }

    fn repeat(&mut self, line: u32, what: String) {
        if self.in_loop {
            self.repeats.push(Repeated { line, what });
        }
    }

    fn act(
        &mut self,
        line: u32,
        op: &str,
        arguments: &BTreeMap<String, Vec<Piece>>,
        can: &[Capability],
    ) {
        for capability in can {
            let facts = self.facts(&capability.op);
            let places = reached_by_an_action(op, arguments, capability, facts.as_ref());
            self.note(capability, places, Some(line));
        }
    }

    fn copy(
        &mut self,
        line: u32,
        op: &str,
        arguments: &BTreeMap<String, Vec<Piece>>,
        into: Option<&String>,
    ) {
        let gives_a_copy = (self.ops)(op).is_some_and(OpSpec::gives_a_copy);
        let Some(name) = into.filter(|_| gives_a_copy) else {
            return;
        };
        let folder = copied_from(op, arguments, self.facts(op).as_ref());
        let copy = CopyTerms {
            name: name.clone(),
            folder: as_written(&folder),
            node: node_of(op).to_owned(),
            lines: vec![line],
        };
        let is_known = |known: &&mut CopyTerms| {
            (&known.name, &known.folder, &known.node) == (&copy.name, &copy.folder, &copy.node)
        };
        match self.copies.iter_mut().find(is_known) {
            Some(known) => known.lines.push(line),
            None => self.copies.push(copy),
        }
        self.origins.add(
            name,
            Origin {
                node: node_of(op).to_owned(),
                folder,
            },
        );
    }

    fn origins_of(&self, name: &str) -> Option<String> {
        let copies = self.copies.iter().filter(|copy| copy.name == name);
        let origins: Vec<String> = copies.map(CopyTerms::origin).collect();
        (!origins.is_empty()).then(|| join_with(&origins, "or"))
    }

    fn think(&mut self, line: u32, can: &[Capability], agent: Option<AgentTerms>) {
        let mut can_send = false;
        for capability in can {
            let facts = self.facts(&capability.op);
            let places = reached_by_a_model(capability, facts.as_ref());
            can_send |= facts.is_some_and(|facts| facts.leaves());
            self.note(capability, places, Some(line));
        }
        let model = ModelStep {
            line,
            tools: names(can),
            can_send,
            agent,
        };
        let what = match &model.agent {
            Some(_) => format!("an {}", model.label()),
            None => format!("a model that {}", model.label()),
        };
        self.repeat(line, what);
        self.models.push(model);
        self.tools.push(can.to_vec());
    }

    fn walk(&mut self, body: &[Step]) {
        for step in body {
            match step {
                Step::Instruct { line, can, .. } => self.think(*line, can, None),
                Step::Decide { line, .. } => self.think(*line, &[], None),
                Step::Agent {
                    line, can, limits, ..
                } => {
                    let terms = AgentTerms {
                        resources: resources(can, &|op| (self.ops)(op).and_then(mode_of)),
                        limits: *limits,
                        sends_to: told(&self.receivers(can)),
                    };
                    self.think(*line, can, Some(terms));
                }
                Step::Act {
                    line,
                    text,
                    op,
                    arguments,
                    can,
                    into,
                    ..
                } => {
                    self.act(*line, op, arguments, can);
                    self.copy(*line, op, arguments, into.as_ref());
                    self.repeat(*line, format!("{text} ({})", names(can).join(", ")));
                }
                Step::Parallel { branches, .. } => self.walk(branches),
                Step::ForEach(repeated) => {
                    let outside = std::mem::replace(&mut self.in_loop, true);
                    self.walk(&repeated.body);
                    self.in_loop = outside;
                    if let Some(quota) = repeated.messages {
                        let mut to = Vec::new();
                        self.add_receivers(&repeated.body, &mut to);
                        self.sending.push(Sending {
                            line: repeated.line,
                            to: told(&to),
                            most: quota.most,
                        });
                        self.receiving
                            .push(to.into_iter().map(|place| place.sink).collect());
                    }
                }
                Step::If {
                    then, otherwise, ..
                } => {
                    self.walk(then);
                    self.walk(otherwise);
                }
                Step::Return { .. } => {}
            }
        }
    }
}

fn rank(class: Option<OpClass>, capability: &Capability) -> usize {
    let after = AFTER_THE_CLASSES + usize::from(is_syscall(&capability.op));
    class.map_or(after, |class| class as usize)
}

fn totals(most: Totals) -> Vec<Total> {
    most.into_iter()
        .filter_map(|(to, most)| {
            let most = NonZeroU64::new(most)?;
            Some(Total { to, most })
        })
        .collect()
}

fn names(can: &[Capability]) -> Vec<String> {
    can.iter().map(ToString::to_string).collect()
}

pub(crate) fn place(sink: &Sink) -> String {
    match sink {
        Sink::Host(place) | Sink::Address { address: place, .. } => place.clone(),
        Sink::Anywhere(_) => ANYWHERE.to_owned(),
    }
}

fn grouped(found: &[Flow], shares: &[Share], places: &Places) -> Vec<(Leaving, DataFlow)> {
    let mut groups: BTreeMap<(bool, &Sink, &Source, bool), BTreeSet<u32>> = BTreeMap::new();
    for flow in found {
        groups
            .entry((!flow.confidential, &flow.sink, &flow.source, flow.untrusted))
            .or_default()
            .insert(flow.line);
    }
    let told = |((is_public, sink, source, untrusted), lines): (
        (bool, &Sink, &Source, bool),
        BTreeSet<u32>,
    )| {
        let leaving = Leaving {
            source: Source::clone(source),
            sink: Sink::clone(sink),
            confidential: !is_public,
            untrusted,
        };
        let flow = DataFlow {
            source: places.source(source),
            destination: places.sink(sink),
            confidential: !is_public,
            untrusted,
            shares: shares
                .iter()
                .filter(|share| share.covers(source, sink))
                .map(|share| places.share(share))
                .collect(),
            lines: lines.into_iter().collect(),
        };
        (leaving, flow)
    };
    groups.into_iter().map(told).collect()
}

#[derive(Default)]
struct Grants(Vec<Grant>);

impl Grants {
    fn add(&mut self, fact: Fact, told: String) {
        self.0.push(Grant { fact, told });
    }

    fn add_once(&mut self, fact: Fact, told: String) {
        if !self.0.iter().any(|known| known.fact == fact) {
            self.add(fact, told);
        }
    }
}

impl<'o, F: Fn(&str) -> Option<&'o OpSpec>> Reviewer<'_, F> {
    fn deed(&self, capability: &Capability, sinks: &[Sink]) -> (Fact, String) {
        let class = self.class_of(capability);
        let action = Action {
            class,
            can: capability.to_string(),
            destinations: sinks.iter().map(place).collect(),
            lines: Vec::new(),
        };
        let origin = capability.copy().and_then(|name| self.origins_of(name));
        let origin = origin.map_or_else(String::new, |origin| format!(", a copy {origin}"));
        let deed = Deed {
            power: self.origins.power(capability),
            class,
            to: sinks.to_vec(),
        };
        (
            Fact::Does(deed),
            format!("does: {}{origin}", action.label()),
        )
    }

    fn work(&self, model: &ModelStep, tools: &[Capability]) -> (Fact, String) {
        let used: BTreeSet<&str> = tools.iter().filter_map(Capability::copy).collect();
        let copies = used.into_iter();
        let copies: Vec<String> = copies
            .filter_map(|name| Some(format!("{name} {}", self.origins_of(name)?)))
            .collect();
        let copies = match copies.as_slice() {
            [] => String::new(),
            copies => format!(", with {}", join_with(copies, "and")),
        };
        let working = Working {
            tools: tools.iter().map(|can| self.origins.power(can)).collect(),
            can_send: model.can_send,
            agent: model.agent.as_ref().map(|agent| agent.limits),
        };
        (
            Fact::Works(working),
            format!("models: {}{copies}", model.label()),
        )
    }

    fn grants(
        &self,
        executable: &Executable,
        leaving: &[(Leaving, DataFlow)],
        places: &Places,
    ) -> Vec<Grant> {
        let mut grants = Grants::default();
        let mut done: Vec<_> = self.done.iter().collect();
        done.sort_by_key(|(can, sinks, _)| {
            let places: Vec<String> = sinks.iter().map(place).collect();
            (rank(self.class_of(can), can), can.to_string(), places)
        });
        for (can, sinks, _) in &done {
            let (fact, told) = self.deed(can, sinks);
            grants.add_once(fact, told);
        }
        for (name, origin) in self.origins.named() {
            let copy = CopyTerms {
                name: name.to_owned(),
                folder: as_written(&origin.folder),
                node: origin.node.clone(),
                lines: Vec::new(),
            };
            grants.add_once(Fact::Copies(origin.clone()), format!("copies: {copy}"));
        }
        for through in nodes_behind(executable) {
            let told = format!("through: {}", through.label());
            let Through { node, identity, .. } = through;
            grants.add_once(Fact::Goes { node, identity }, told);
        }
        for (name, command) in &executable.commands {
            let fact = Fact::Runs {
                op: operation(name),
                command: command.clone(),
            };
            grants.add_once(fact, format!("runs: {}", terms_of(name, command).label()));
        }
        for (leaving, flow) in leaving {
            grants.add_once(
                Fact::Leaves(leaving.clone()),
                format!("leaves: {}", flow.label()),
            );
        }
        for share in &executable.shares {
            let told = format!("leaves: {}", places.share(share));
            grants.add_once(Fact::Shares(Shared::from(share)), told);
        }
        let models = self.models.iter().zip(&self.tools);
        for (model, tools) in models.filter(|(model, _)| model.acts()) {
            let (fact, told) = self.work(model, tools);
            grants.add(fact, told);
        }
        for (can, ..) in done.iter().filter(|(_, _, is_repeated)| *is_repeated) {
            let fact = Fact::Repeats(self.origins.power(can));
            grants.add_once(fact, format!("repeats for each item: {can}"));
        }
        for (sending, to) in self.sending.iter().zip(&self.receiving) {
            let fact = Fact::Sends {
                to: to.clone(),
                most: sending.most,
            };
            grants.add_once(fact, format!("a loop: {}", sending.label()));
        }
        grants.0
    }
}

fn terms_of(name: &str, command: &Command) -> CommandTerms {
    CommandTerms {
        op: operation(name),
        terms: command.terms(),
        free: command.free,
    }
}

pub fn review<'o>(executable: &Executable, ops: &impl Fn(&str) -> Option<&'o OpSpec>) -> Review {
    inspect(executable, ops).0
}

pub(crate) fn inspect<'o>(
    executable: &Executable,
    ops: &impl Fn(&str) -> Option<&'o OpSpec>,
) -> (Review, Vec<Grant>) {
    let mut reviewer = Reviewer {
        ops,
        deeds: BTreeMap::new(),
        models: Vec::new(),
        copies: Vec::new(),
        repeats: Vec::new(),
        sending: Vec::new(),
        in_loop: false,
        origins: Origins::default(),
        done: Vec::new(),
        receiving: Vec::new(),
        tools: Vec::new(),
    };
    reviewer.walk(&executable.body);
    for capability in &executable.can {
        let name = capability.to_string();
        if !reviewer.deeds.keys().any(|(_, can, _)| *can == name) {
            reviewer.note(capability, Vec::new(), None);
        }
    }
    let offered = |op: &str| Some(ops(op).map_or_else(OpFacts::unknown, OpSpec::facts));
    let found = flows(executable, &offered);
    let places = Places::of(executable, &found, &offered);
    let is_used = |share: &&Share| {
        found
            .iter()
            .any(|flow| share.covers(&flow.source, &flow.sink))
    };
    let public = executable.inputs.iter().filter(|input| input.public);
    let totals = totals(reviewer.totals(&executable.body));
    let leaving = grouped(&found, &executable.shares, &places);
    let grants = reviewer.grants(executable, &leaving, &places);
    let text = instructions(executable);
    let mut copies = reviewer.copies;
    copies.sort_by(|one, other| one.name.cmp(&other.name));
    let line_places = text
        .iter()
        .filter(|written| written.line > 0)
        .filter_map(|written| Some((written.line, written.place.clone()?)));
    let review = Review {
        places: line_places.collect(),
        by_others: by_others(executable, |file, steps| permissions_of(file, steps, ops)),
        public_inputs: public.map(|input| input.name.clone()).collect(),
        flows: leaving.into_iter().map(|(_, flow)| flow).collect(),
        unused_shares: executable
            .shares
            .iter()
            .filter(|share| !is_used(share))
            .map(|share| places.share(share))
            .collect(),
        actions: reviewer
            .deeds
            .into_iter()
            .map(|((_, can, destinations), (class, lines))| Action {
                class,
                can,
                destinations,
                lines: lines.into_iter().collect(),
            })
            .collect(),
        models: reviewer.models,
        nodes: nodes_behind(executable),
        copies,
        repeats: reviewer.repeats,
        totals,
        sending: reviewer.sending,
        commands: executable
            .commands
            .iter()
            .map(|(name, command)| terms_of(name, command))
            .collect(),
        text,
        unvisited: Vec::new(),
    };
    (review, grants)
}
