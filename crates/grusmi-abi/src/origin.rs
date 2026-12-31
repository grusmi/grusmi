use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::command::command_of;
use crate::destinations::canonical;
use crate::exe::Scope;
use crate::{Confidentiality, Schema, Trust};

const URL: &str = "url";
const PATH: &str = "path";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Path { node: String, path: String },
    Host { node: String, host: String },
    Node(String),
    Input(String),
    Operator,
    Model,
    Unknown,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Source::Path { path: name, .. }
            | Source::Host { host: name, .. }
            | Source::Node(name)
            | Source::Input(name) => name,
            Source::Operator => "operator",
            Source::Model => "model",
            Source::Unknown => "an unknown source",
        })
    }
}

impl Source {
    pub fn at(op: &str, scope: Option<&Scope>) -> Source {
        let node = node_of(op).to_owned();
        match scope.filter(|_| command_of(op).is_none()) {
            Some(Scope::Path(path)) => Source::Path {
                node,
                path: path.clone(),
            },
            Some(Scope::Host(host)) => Source::Host {
                node,
                host: host.clone(),
            },
            Some(Scope::Resource(_) | Scope::Address(_)) | None => Source::Node(node),
        }
    }

    pub fn chosen_node(&self) -> Option<&str> {
        match self {
            Source::Path { node, .. } => Some(node),
            _ => None,
        }
    }

    pub fn is_named(&self, name: &str, node: Option<&str>) -> bool {
        node == self.chosen_node()
            && match self {
                Source::Path { path, .. } => {
                    path == name || (name.ends_with('/') && path.starts_with(name))
                }
                Source::Host { host, .. } => host.eq_ignore_ascii_case(name),
                Source::Unknown => false,
                other => other.to_string() == name,
            }
    }

    pub(crate) fn is_within(&self, other: &Source) -> bool {
        self.is_named(&other.to_string(), other.chosen_node())
    }

    fn in_node(self, name: String) -> Source {
        match self {
            Source::Path { path, .. } => Source::Path { node: name, path },
            Source::Host { host, .. } => Source::Host { node: name, host },
            Source::Node(_) => Source::Node(name),
            other => other,
        }
    }

    fn node(&self) -> Option<&str> {
        match self {
            Source::Path { node, .. } | Source::Host { node, .. } | Source::Node(node) => {
                Some(node)
            }
            Source::Input(_) | Source::Operator | Source::Model | Source::Unknown => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sink {
    Host(String),
    Address { node: String, address: String },
    Anywhere(String),
}

impl fmt::Display for Sink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Sink::Host(place) | Sink::Address { address: place, .. } => f.write_str(place),
            Sink::Anywhere(op) => write!(f, "any destination of {op}"),
        }
    }
}

impl Sink {
    pub fn at(op: &str, scope: Option<&Scope>) -> Sink {
        match scope {
            Some(Scope::Host(host)) => Sink::Host(host.clone()),
            Some(Scope::Path(name) | Scope::Address(name)) => Sink::address(op, name),
            Some(Scope::Resource(_)) | None => Sink::Anywhere(op.to_owned()),
        }
    }

    pub(crate) fn address(op: &str, address: &str) -> Sink {
        Sink::Address {
            node: node_of(op).to_owned(),
            address: canonical(address),
        }
    }

    pub fn chosen_node(&self) -> Option<&str> {
        match self {
            Sink::Address { node, .. } => Some(node),
            _ => None,
        }
    }

    pub fn is_named(&self, name: &str, node: Option<&str>) -> bool {
        node == self.chosen_node()
            && match self {
                Sink::Host(host) => host.eq_ignore_ascii_case(name),
                Sink::Address { address, .. } => address == name,
                Sink::Anywhere(_) => false,
            }
    }
}

pub type Written = BTreeMap<String, Option<String>>;

pub fn sinks_of(
    op: &str,
    destinations: &[String],
    written: &Written,
    scopes: &[Option<&Scope>],
) -> Vec<Sink> {
    let by_scope = || scopes.iter().map(|scope| Sink::at(op, *scope));
    let mut sinks: Vec<Sink> = Vec::new();
    for (name, literal) in written {
        if !destinations.contains(name) {
            continue;
        }
        match (name.as_str(), literal) {
            (URL | PATH, _) => sinks.extend(by_scope()),
            (_, Some(address)) => sinks.push(Sink::address(op, address)),
            (_, None) => sinks.push(Sink::Anywhere(op.to_owned())),
        }
    }
    if sinks.is_empty() {
        sinks.extend(by_scope());
    }
    sinks
}

pub fn node_of(op: &str) -> &str {
    op.split_once('.').map_or(op, |(node, _)| node)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    pub confidentiality: Confidentiality,
    pub trust: Trust,
    pub implied: bool,
}

impl Mark {
    pub fn new(confidentiality: Confidentiality, trust: Trust) -> Mark {
        Mark {
            confidentiality,
            trust,
            implied: false,
        }
    }

    pub(crate) fn join(self, other: Mark) -> Mark {
        Mark {
            confidentiality: self.confidentiality.join(other.confidentiality),
            trust: self.trust.join(other.trust),
            implied: self.implied && other.implied,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Origin {
    source: Source,
    #[serde(default)]
    confidentiality: Confidentiality,
    #[serde(default)]
    trust: Trust,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    implied: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Vec<Origin>", into = "Vec<Origin>")]
pub struct Taint(BTreeMap<Source, Mark>);

impl From<Vec<Origin>> for Taint {
    fn from(origins: Vec<Origin>) -> Taint {
        let mut taint = Taint::default();
        for origin in origins {
            let mark = Mark {
                confidentiality: origin.confidentiality,
                trust: origin.trust,
                implied: origin.implied,
            };
            taint.add(origin.source, mark);
        }
        taint
    }
}

impl From<Taint> for Vec<Origin> {
    fn from(taint: Taint) -> Vec<Origin> {
        taint
            .0
            .into_iter()
            .map(|(source, mark)| Origin {
                source,
                confidentiality: mark.confidentiality,
                trust: mark.trust,
                implied: mark.implied,
            })
            .collect()
    }
}

impl Taint {
    pub fn of(source: Source, mark: Mark) -> Taint {
        Taint(BTreeMap::from([(source, mark)]))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn add(&mut self, source: Source, mark: Mark) {
        self.0
            .entry(source)
            .and_modify(|known| *known = known.join(mark))
            .or_insert(mark);
    }

    pub fn absorb(&mut self, other: &Taint) {
        for (source, mark) in &other.0 {
            self.add(source.clone(), *mark);
        }
    }

    pub fn with(mut self, other: &Taint) -> Taint {
        self.absorb(other);
        self
    }

    pub fn marks(&self) -> impl Iterator<Item = (&Source, &Mark)> {
        self.0.iter()
    }

    fn level_where(&self, counts: impl Fn(&Mark) -> bool) -> Confidentiality {
        self.0
            .values()
            .filter(|mark| counts(mark))
            .fold(Confidentiality::Public, |level, mark| {
                level.join(mark.confidentiality)
            })
    }

    pub fn confidentiality(&self) -> Confidentiality {
        self.level_where(|_| true)
    }

    pub fn read_confidentiality(&self) -> Confidentiality {
        self.level_where(|mark| !mark.implied)
    }

    pub fn trust(&self) -> Trust {
        self.0
            .values()
            .fold(Trust::Trusted, |trust, mark| trust.join(mark.trust))
    }

    pub fn secrets(&self) -> impl Iterator<Item = &Source> {
        self.0
            .iter()
            .filter(|(_, mark)| mark.confidentiality == Confidentiality::Confidential)
            .map(|(source, _)| source)
    }

    pub fn implied(mut self) -> Taint {
        for mark in self.0.values_mut() {
            mark.implied = true;
        }
        self
    }

    pub fn out_of_the_branch(mut self, around: &Taint) -> Taint {
        for (source, mark) in &mut self.0 {
            mark.implied &= around.0.contains_key(source);
        }
        self
    }

    pub fn at_rest(self) -> Taint {
        self.out_of_the_branch(&Taint::default())
    }

    pub fn nodes(&self) -> BTreeSet<&str> {
        self.0.keys().filter_map(Source::node).collect()
    }

    pub fn renamed(self, name_now: impl Fn(&str) -> Option<String>) -> Taint {
        let mut renamed = Taint::default();
        for (source, mark) in self.0 {
            let now = source.node().map(&name_now);
            match now {
                None => renamed.add(source, mark),
                Some(Some(name)) => renamed.add(source.in_node(name), mark),
                Some(None) => renamed.add(
                    Source::Unknown,
                    Mark {
                        confidentiality: Confidentiality::Confidential,
                        trust: Trust::Untrusted,
                        ..mark
                    },
                ),
            }
        }
        renamed
    }

    pub fn seal(&mut self, node: &str) {
        for (source, mark) in &mut self.0 {
            if source.node() == Some(node) {
                mark.confidentiality = Confidentiality::Confidential;
            }
        }
    }

    pub fn trusting(mut self, trust: Trust) -> Taint {
        for mark in self.0.values_mut() {
            mark.trust = trust;
        }
        self
    }

    pub(crate) fn mixed(self) -> Taint {
        let trust = self.trust();
        self.trusting(trust)
    }

    pub fn through(self, schema: Option<&Schema>) -> Taint {
        if schema.is_some_and(is_closed) {
            self.trusting(Trust::Trusted)
        } else {
            self
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub taint: Taint,
    schema: Option<Schema>,
}

impl Held {
    pub fn new(taint: Taint, schema: &Schema) -> Held {
        Held {
            taint: taint.through(Some(schema)),
            schema: Some(schema.clone()),
        }
    }

    pub fn join(&mut self, other: &Held) {
        self.taint.absorb(&other.taint);
        if self.schema != other.schema {
            self.schema = None;
        }
    }

    pub(crate) fn may_be_a_copy(&self) -> bool {
        matches!(self.schema, None | Some(Schema::Resource))
    }

    pub fn tested(&self, field: Option<&str>) -> Taint {
        let schema = match (field, &self.schema) {
            (Some(field), Some(Schema::Record(record))) => record
                .fields
                .iter()
                .find(|known| known.name == field)
                .map(|known| &known.schema),
            (Some(_), _) => None,
            (None, schema) => schema.as_ref(),
        };
        self.taint.clone().through(schema)
    }

    pub fn out_of_the_branch(self, around: &Taint) -> Held {
        Held {
            taint: self.taint.out_of_the_branch(around),
            ..self
        }
    }
}

pub fn is_closed(schema: &Schema) -> bool {
    match schema {
        Schema::OneOf(_) | Schema::YesNo => true,
        Schema::Integer(range) | Schema::Number(range) => {
            range.minimum.is_some() && range.maximum.is_some()
        }
        Schema::Record(record) => record.fields.iter().all(|field| is_closed(&field.schema)),
        Schema::Text | Schema::FileName | Schema::Image | Schema::Resource | Schema::List(_) => {
            false
        }
    }
}
