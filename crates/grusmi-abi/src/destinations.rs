use std::collections::BTreeMap;

use crate::device::{OpClass, OpSpec};
use crate::exe::{Capability, Executable, Piece, Scope, Step};
use crate::flows::OpFacts;
use crate::network::{HTTP_DRIVER, ListedHost, host_of};

pub type Listed = BTreeMap<String, Vec<String>>;

const URL: &str = "url";
pub const HOSTS: &str = "hosts";
pub(crate) const PLACES: [&str; 2] = ["path", URL];

const LONGEST_NAME: usize = 64;
const LONGEST_LABEL: usize = 63;
const LONGEST_DOMAIN: usize = 253;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrittenDestination {
    pub line: u32,
    pub op: String,
    pub parameter: String,
    pub address: String,
}

pub fn is_address(parameter: &str) -> bool {
    !PLACES.contains(&parameter)
}

pub fn reaches_a_host(destinations: &[String]) -> bool {
    destinations.iter().any(|name| name == URL)
}

pub fn addressee(destinations: &[String]) -> Option<&str> {
    match destinations {
        [only] if is_address(only) => Some(only),
        _ => None,
    }
}

pub fn listed(setting: &str) -> Vec<String> {
    setting
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_owned)
        .collect()
}

fn is_a_name(text: &str) -> bool {
    let is_allowed =
        |byte: u8| byte.is_ascii_alphanumeric() || b"!#$%&'*+/=?^_{|}~-".contains(&byte);
    text.len() <= LONGEST_NAME
        && text
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(is_allowed))
}

fn is_a_domain(text: &str) -> bool {
    let is_a_label = |label: &str| {
        (1..=LONGEST_LABEL).contains(&label.len())
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    };
    let last = text.rsplit_once('.').map(|(_, last)| last);
    text.len() <= LONGEST_DOMAIN
        && text.split('.').all(is_a_label)
        && last.is_some_and(|last| !last.bytes().all(|byte| byte.is_ascii_digit()))
}

pub fn email(text: &str) -> Option<String> {
    let (name, domain) = text.split_once('@')?;
    (is_a_name(name) && is_a_domain(domain))
        .then(|| format!("{name}@{}", domain.to_ascii_lowercase()))
}

pub fn canonical(address: &str) -> String {
    email(address).unwrap_or_else(|| address.to_owned())
}

pub fn admits(list: &[String], address: &str) -> bool {
    let address = canonical(address);
    list.iter().any(|known| canonical(known) == address)
}

pub fn setting_of(parameter: &str) -> &str {
    if parameter == URL { HOSTS } else { parameter }
}

pub fn not_admitted(node: &str, op: &str, parameter: &str, address: &str) -> String {
    format!(
        "the node `{node}` does not admit {address} for `{op}`: its operator can add it to the setting `{}`",
        setting_of(parameter)
    )
}

pub fn goes_to(parameter: &str, places: &[String], written: &str) -> bool {
    if parameter != URL {
        return admits(places, written);
    }
    host_of(written).is_none_or(|(host, port)| {
        let mut listed = places
            .iter()
            .filter_map(|place| ListedHost::parse(place).ok());
        listed.any(|listed| listed.admits(&host, port))
    })
}

pub fn listed_places(driver: &str, spec: &OpSpec, settings: &BTreeMap<String, String>) -> Listed {
    let limits = |name: &&String| is_address(name) || (*name == URL && driver == HTTP_DRIVER);
    let places_of = |name: &String| {
        let setting = settings
            .get(setting_of(name))
            .map(|setting| listed(setting));
        let sends = is_address(name) && spec.class == OpClass::Emit;
        let places = setting.or_else(|| sends.then(Vec::new))?;
        Some((name.clone(), places))
    };
    let destinations = spec.destinations.iter().filter(limits);
    destinations.filter_map(places_of).collect()
}

fn whole_text(pieces: &[Piece]) -> Option<&str> {
    match pieces {
        [Piece::Text(text)] => Some(text),
        _ => None,
    }
}

struct Finder<'f, F> {
    ops: &'f F,
    found: Vec<WrittenDestination>,
}

impl<F: Fn(&str) -> Option<OpFacts>> Finder<'_, F> {
    fn act(&mut self, line: u32, op: &str, arguments: &BTreeMap<String, Vec<Piece>>) {
        let Some(facts) = (self.ops)(op) else {
            return;
        };
        for (parameter, pieces) in arguments {
            let is_written = facts.destinations.contains(parameter) && is_address(parameter);
            if let Some(address) = whole_text(pieces).filter(|_| is_written) {
                self.found.push(WrittenDestination {
                    line,
                    op: op.to_owned(),
                    parameter: parameter.clone(),
                    address: canonical(address),
                });
            }
        }
    }

    fn delegate(&mut self, line: u32, can: &[Capability]) {
        for capability in can {
            let Some(Scope::Address(address)) = &capability.scope else {
                continue;
            };
            let facts = (self.ops)(&capability.op);
            let parameter = facts
                .as_ref()
                .and_then(|facts| addressee(&facts.destinations));
            self.found
                .extend(parameter.map(|parameter| WrittenDestination {
                    line,
                    op: capability.op.clone(),
                    parameter: parameter.to_owned(),
                    address: address.clone(),
                }));
        }
    }

    fn walk(&mut self, body: &[Step]) {
        for step in body {
            match step {
                Step::Act {
                    line,
                    op,
                    arguments,
                    ..
                } => self.act(*line, op, arguments),
                Step::Parallel { branches, .. } => self.walk(branches),
                Step::ForEach(repeated) => self.walk(&repeated.body),
                Step::If {
                    then, otherwise, ..
                } => {
                    self.walk(then);
                    self.walk(otherwise);
                }
                Step::Agent { line, can, .. } => self.delegate(*line, can),
                Step::Instruct { .. } | Step::Decide { .. } | Step::Return { .. } => {}
            }
        }
    }
}

pub fn written_destinations(
    executable: &Executable,
    ops: &impl Fn(&str) -> Option<OpFacts>,
) -> Vec<WrittenDestination> {
    let mut finder = Finder {
        ops,
        found: Vec::new(),
    };
    finder.walk(&executable.body);
    finder.found
}
