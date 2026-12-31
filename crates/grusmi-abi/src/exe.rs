use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::num::NonZeroU32;
use std::ops::Range;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::command::{Command, RUN_NODE, command_of};
use crate::destinations::canonical;
use crate::loops::{Loop, loops};
use crate::operations::Operation;
use crate::{
    Confidentiality, LineTable, PROGRAM_SYSCALLS, SYS_ACQUIRE, Schema, compare_numbers,
    has_syscall_prefix, is_syscall, join_with, normalize_word, valid_class_name, valid_variable,
};

pub const EXE_FORMAT: u32 = 12;

const FILE_ACTIONS: [&str; 5] = ["read", "write", "list", COPY, COMPARE];
const COPY: &str = "copy";
const COMPARE: &str = "compare";
const LIST_SUFFIX: &str = ".list";
pub const EMPTY_FOLDER: &str = "(no files/folders)";
const NETWORK_PREFIX: &str = "http";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", try_from = "UncheckedScope")]
pub enum Scope {
    Path(String),
    Host(String),
    Resource(String),
    Address(String),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum UncheckedScope {
    Path(String),
    Host(String),
    Resource(String),
    Address(String),
}

impl TryFrom<UncheckedScope> for Scope {
    type Error = String;

    fn try_from(scope: UncheckedScope) -> Result<Scope, String> {
        match scope {
            UncheckedScope::Path(path) => Scope::path(&path),
            UncheckedScope::Host(host) => Scope::host(&host),
            UncheckedScope::Resource(class) => Scope::resource(&class),
            UncheckedScope::Address(name) => Scope::address(&name),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Capability {
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<Scope>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Executable {
    pub format: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    pub can: Vec<Capability>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shares: Vec<Share>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub commands: BTreeMap<String, Command>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub operations: BTreeMap<String, Option<Operation>>,
    pub inputs: Vec<Input>,
    pub body: Vec<Step>,
    pub output: Schema,
    #[serde(default, skip_serializing_if = "LineTable::is_empty")]
    pub line_table: LineTable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Input {
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub public: bool,
    pub schema: Schema,
}

impl Input {
    pub fn level(&self) -> Confidentiality {
        if self.public {
            Confidentiality::Public
        } else {
            Confidentiality::Confidential
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Share {
    pub line: u32,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_node: Option<String>,
    pub destination: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_node: Option<String>,
}

impl fmt::Display for Share {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let node = |node: &Option<String>| {
            node.as_ref()
                .map(|node| format!(" in {node}"))
                .unwrap_or_default()
        };
        write!(
            f,
            "Share {}{} with {}{}",
            self.source,
            node(&self.source_node),
            self.destination,
            node(&self.destination_node)
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actions: Option<NonZeroU32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minutes: Option<NonZeroU32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<NonZeroU32>,
}

pub fn counted(count: impl Into<u64>, unit: &str) -> String {
    let count = count.into();
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural}")
}

impl Limits {
    pub fn stops(&self) -> bool {
        self.actions.is_some() || self.minutes.is_some()
    }
}

impl fmt::Display for Limits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let told: Vec<String> = [
            (self.actions, "action"),
            (self.minutes, "minute"),
            (self.messages, "message"),
        ]
        .into_iter()
        .filter_map(|(limit, unit)| Some(counted(limit?.get(), unit)))
        .collect();
        f.write_str(&join_with(&told, "and"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Step {
    Instruct {
        line: u32,
        text: String,
        schema: Schema,
        into: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        can: Vec<Capability>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reads: Vec<String>,
    },
    Act {
        line: u32,
        text: String,
        op: String,
        arguments: BTreeMap<String, Vec<Piece>>,
        can: Vec<Capability>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reads: Vec<String>,
        schema: Schema,
        into: Option<String>,
    },
    Agent {
        line: u32,
        objective: String,
        can: Vec<Capability>,
        limits: Limits,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reads: Vec<String>,
        schema: Schema,
        into: Option<String>,
    },
    Decide {
        line: u32,
        question: String,
        options: Vec<String>,
        into: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reads: Vec<String>,
    },
    If {
        line: u32,
        condition: Condition,
        then: Vec<Step>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        otherwise: Vec<Step>,
    },
    Parallel {
        line: u32,
        branches: Vec<Step>,
    },
    ForEach(Loop),
    Return {
        line: u32,
        value: Value,
    },
}

impl Step {
    pub fn line(&self) -> u32 {
        match self {
            Step::Instruct { line, .. }
            | Step::Act { line, .. }
            | Step::Agent { line, .. }
            | Step::Decide { line, .. }
            | Step::If { line, .. }
            | Step::Parallel { line, .. }
            | Step::Return { line, .. } => *line,
            Step::ForEach(repeated) => repeated.line,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Piece {
    Text(String),
    Var(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Value {
    Var(Reference),
    Text(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference {
    pub var: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Condition {
    pub of: Reference,
    pub test: Test,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Test {
    Word(String),
    Flag(bool),
    Equal(serde_json::Number),
    AtLeast(serde_json::Number),
}

impl Test {
    pub fn holds(&self, value: &serde_json::Value) -> bool {
        match (self, value) {
            (Test::Word(word), value) => {
                normalize_word(&Schema::render(value)) == normalize_word(word)
            }
            (Test::Flag(flag), serde_json::Value::Bool(value)) => value == flag,
            (Test::Equal(wanted), serde_json::Value::Number(value)) => {
                compare_numbers(value, wanted).is_eq()
            }
            (Test::AtLeast(bound), serde_json::Value::Number(value)) => {
                compare_numbers(value, bound).is_ge()
            }
            _ => false,
        }
    }
}

pub fn reference_spans(text: &str) -> Vec<(&str, Range<usize>)> {
    let mut spans = Vec::new();
    let mut at = 0;
    while let Some(open) = text[at..].find('{').map(|offset| at + offset) {
        let start = open + 1;
        let Some(close) = text[start..].find('}').map(|offset| start + offset) else {
            break;
        };
        let name = &text[start..close];
        if valid_variable(name) {
            spans.push((name, open..close + 1));
            at = close + 1;
        } else {
            at = start;
        }
    }
    spans
}

pub fn references(text: &str) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    for (name, _) in reference_spans(text) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

pub fn show_references(text: &str) -> String {
    show_references_as(text, |_| "variable")
}

pub fn show_references_as(text: &str, kind_of: impl Fn(&str) -> &'static str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut copied = 0;
    for (name, span) in reference_spans(text) {
        shown.push_str(&text[copied..span.start]);
        shown.push_str(&format!("({} {name})", kind_of(name)));
        copied = span.end;
    }
    shown.push_str(&text[copied..]);
    shown
}

pub(crate) fn valid_segment(segment: &str) -> bool {
    let mut chars = segment.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

pub fn valid_op(op: &str) -> bool {
    !has_syscall_prefix(op) && op.split('.').count() >= 2 && op.split('.').all(valid_segment)
}

pub fn valid_file_prefix(prefix: &str) -> bool {
    valid_segment(prefix) && !has_syscall_prefix(prefix) && prefix != NETWORK_PREFIX
}

pub fn is_file_op(op: &str) -> bool {
    file_action(op).is_some()
}

fn file_action(op: &str) -> Option<&str> {
    op.split_once('.')
        .filter(|(prefix, _)| valid_file_prefix(prefix) && *prefix != RUN_NODE)
        .map(|(_, action)| action)
        .filter(|action| FILE_ACTIONS.contains(action))
}

pub fn copies_a_folder(op: &str) -> bool {
    file_action(op) == Some(COPY)
}

pub fn compares_a_folder(op: &str) -> bool {
    file_action(op) == Some(COMPARE)
}

pub fn takes_a_folder(op: &str) -> bool {
    lists_a_folder(op) || copies_a_folder(op) || compares_a_folder(op)
}

pub fn lists_a_folder(op: &str) -> bool {
    op.ends_with(LIST_SUFFIX)
}

pub fn is_network_op(op: &str) -> bool {
    op.split_once('.')
        .is_some_and(|(prefix, _)| prefix == NETWORK_PREFIX)
}

fn parse_path(path: &str) -> Result<String, String> {
    let body = path.strip_suffix('/').unwrap_or(path);
    if path.contains(|c: char| c.is_whitespace() || c == ',') {
        return Err(format!(
            "scope path `{path}` cannot contain spaces or commas"
        ));
    }
    if path.starts_with('/') || body.is_empty() {
        return Err(format!(
            "scope path `{path}` must be relative to the root of the node"
        ));
    }
    if body
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(format!(
            "scope path `{path}` cannot have empty, `.` or `..` segments"
        ));
    }
    Ok(path.to_owned())
}

fn valid_label(label: &str) -> bool {
    !label.is_empty()
        && label
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !label.starts_with('-')
        && !label.ends_with('-')
}

fn parse_host(host: &str) -> Result<String, String> {
    let lowered = host.to_ascii_lowercase();
    if lowered.split('.').all(valid_label) {
        Ok(lowered)
    } else {
        Err(format!("scope host `{host}` is not a valid host name"))
    }
}

impl Scope {
    pub fn covers(&self, target: &[&str], folder: bool) -> bool {
        let Scope::Path(path) = self else {
            return false;
        };
        let segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        if !target.starts_with(&segments) {
            return false;
        }
        match (path.ends_with('/'), target.len() == segments.len()) {
            (true, false) => true,
            (true, true) => folder,
            (false, exact) => exact,
        }
    }

    pub fn path(path: &str) -> Result<Scope, String> {
        parse_path(path).map(Scope::Path)
    }

    pub fn host(host: &str) -> Result<Scope, String> {
        parse_host(host).map(Scope::Host)
    }

    pub fn resource(class: &str) -> Result<Scope, String> {
        if valid_class_name(class) {
            Ok(Scope::Resource(class.to_owned()))
        } else {
            Err(format!(
                "lock class `{class}` must use letters, digits, `_`, `-` or `.`"
            ))
        }
    }

    pub fn address(name: &str) -> Result<Scope, String> {
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Err(format!("`{name}` is not one word"));
        }
        Ok(Scope::Address(canonical(name)))
    }

    fn on(op: &str, name: &str) -> Result<Scope, String> {
        if op == SYS_ACQUIRE {
            Scope::resource(name)
        } else if is_network_op(op) {
            Scope::host(name)
        } else {
            Err(format!(
                "`on` only applies to network operations and sys_acquire, not `{op}`"
            ))
        }
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Scope::Path(path) => write!(f, "in {path}"),
            Scope::Host(name) | Scope::Resource(name) => write!(f, "on {name}"),
            Scope::Address(name) => write!(f, "to {name}"),
        }
    }
}

impl FromStr for Scope {
    type Err = String;

    fn from_str(text: &str) -> Result<Scope, String> {
        match text.split_once(' ') {
            Some(("in", path)) => Scope::path(path),
            Some(("on", host)) => Scope::host(host),
            Some(("to", name)) => Scope::address(name),
            _ => Err(format!("invalid scope: {text:?}")),
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.scope {
            Some(scope) => write!(f, "{} {scope}", self.op),
            None => f.write_str(&self.op),
        }
    }
}

impl FromStr for Capability {
    type Err = String;

    fn from_str(text: &str) -> Result<Capability, String> {
        let words: Vec<&str> = text.split_whitespace().collect();
        let (op, written) = match words.as_slice() {
            [op] => (*op, None),
            [op, kind @ ("in" | "on" | "to"), name] => (*op, Some((*kind, *name))),
            _ => {
                return Err(format!(
                    "invalid capability: {text:?}; write <op>, <op> in <path>, <op> on <host>, <op> to <address> or sys_acquire on <class>"
                ));
            }
        };
        if has_syscall_prefix(op) && !PROGRAM_SYSCALLS.contains(&op) {
            return Err(format!("`{op}` is not a call a program can declare"));
        }
        if !is_syscall(op) && !valid_op(op) {
            return Err(format!("invalid capability: {op:?}"));
        }
        let scope = match written {
            None => None,
            Some(("on", name)) => Some(Scope::on(op, name)?),
            Some(("to", _)) if is_syscall(op) => {
                return Err(format!(
                    "`to` only applies to the operations of a node, not `{op}`"
                ));
            }
            Some(("to", name)) => Some(Scope::address(name)?),
            Some(_) if !is_file_op(op) && command_of(op).is_none() => {
                return Err(format!("`in` only applies to file operations, not `{op}`"));
            }
            Some((_, path)) => Some(Scope::path(path)?),
        };
        Ok(Capability {
            op: op.to_owned(),
            scope,
        })
    }
}

impl Capability {
    pub fn covers(&self, other: &Capability) -> bool {
        if self.op != other.op {
            return false;
        }
        match (&self.scope, &other.scope) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(outer @ Scope::Path(_)), Some(Scope::Path(inner))) => {
                let folder = inner.ends_with('/');
                let target: Vec<&str> = inner.split('/').filter(|part| !part.is_empty()).collect();
                let outer_folder = matches!(outer, Scope::Path(path) if path.ends_with('/'));
                (outer_folder || !folder) && outer.covers(&target, folder)
            }
            (Some(outer), Some(inner)) => outer == inner,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permission {
    pub can: String,
    pub lines: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repeats: Vec<u32>,
}

fn lines_using(body: &[Step], wanted: &Capability, lines: &mut BTreeSet<u32>) {
    for step in body {
        match step {
            Step::Instruct { line, can, .. }
            | Step::Act { line, can, .. }
            | Step::Agent { line, can, .. } => {
                if can.contains(wanted) {
                    lines.insert(*line);
                }
            }
            Step::If {
                then, otherwise, ..
            } => {
                lines_using(then, wanted, lines);
                lines_using(otherwise, wanted, lines);
            }
            Step::Parallel { branches, .. } => lines_using(branches, wanted, lines),
            Step::ForEach(repeated) => lines_using(&repeated.body, wanted, lines),
            Step::Decide { .. } | Step::Return { .. } => {}
        }
    }
}

fn grant_steps(body: &mut [Step], tools: &[Capability]) {
    for step in body {
        match step {
            Step::Instruct { can, .. } => *can = tools.to_vec(),
            Step::If {
                then, otherwise, ..
            } => {
                grant_steps(then, tools);
                grant_steps(otherwise, tools);
            }
            Step::Parallel { branches, .. } => grant_steps(branches, tools),
            Step::ForEach(repeated) => grant_steps(&mut repeated.body, tools),
            Step::Act { .. } | Step::Agent { .. } | Step::Decide { .. } | Step::Return { .. } => {}
        }
    }
}

fn check_agent(can: &[Capability], limits: &Limits) -> Result<(), String> {
    if can.is_empty() {
        return Err("an agent needs at least one resource".to_owned());
    }
    if let Some(call) = can.iter().find(|held| is_syscall(&held.op)) {
        return Err(format!("an agent cannot use `{call}`"));
    }
    if !limits.stops() {
        return Err("an agent needs a limit of actions or time".to_owned());
    }
    Ok(())
}

fn check_steps(body: &[Step], program: &[Capability]) -> Result<(), String> {
    for step in body {
        match step {
            Step::Instruct { line, can, .. }
            | Step::Act { line, can, .. }
            | Step::Agent { line, can, .. } => {
                let exceeding = can
                    .iter()
                    .find(|wanted| !program.iter().any(|held| held.covers(wanted)));
                if let Some(extra) = exceeding {
                    return Err(format!(
                        "line {line}: `{extra}` is not covered by the program"
                    ));
                }
                if let Step::Agent { limits, .. } = step {
                    check_agent(can, limits).map_err(|reason| format!("line {line}: {reason}"))?;
                }
            }
            Step::If {
                then, otherwise, ..
            } => {
                check_steps(then, program)?;
                check_steps(otherwise, program)?;
            }
            Step::Parallel { branches, .. } => check_steps(branches, program)?,
            Step::ForEach(repeated) => {
                repeated.check()?;
                check_steps(&repeated.body, program)?;
            }
            Step::Decide { .. } | Step::Return { .. } => {}
        }
    }
    Ok(())
}

impl Input {
    fn place(&self) -> String {
        format!("input `{}`", self.name)
    }

    fn read(&self, text: &str) -> Result<serde_json::Value, String> {
        self.schema.read_as(&self.place(), text)
    }

    fn check(&self, json: &str) -> Result<serde_json::Value, String> {
        self.schema.check_json(&self.place(), json)
    }
}

impl Executable {
    pub fn from_json(text: &str) -> Result<Executable, String> {
        let value: serde_json::Value =
            serde_json::from_str(text).map_err(|error| error.to_string())?;
        let format = value.get("format").and_then(serde_json::Value::as_u64);
        if format != Some(u64::from(EXE_FORMAT)) {
            let name = value
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("?");
            let format = format.map_or_else(|| "unknown".to_owned(), |format| format.to_string());
            return Err(format!(
                "program {name} was compiled with format {format}; reinstall it"
            ));
        }
        let executable: Executable =
            serde_json::from_value(value).map_err(|error| error.to_string())?;
        executable.check()?;
        Ok(executable)
    }

    pub fn with_tools(mut self, mut can: Vec<Capability>) -> Executable {
        can.sort();
        can.dedup();
        grant_steps(&mut self.body, &can);
        self.can.extend(can);
        self.can.sort();
        self.can.dedup();
        self
    }

    pub fn check(&self) -> Result<(), String> {
        check_steps(&self.body, &self.can)
    }

    pub fn read_arguments(
        &self,
        given: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, serde_json::Value>, String> {
        self.arguments(given, Input::read)
    }

    pub fn check_arguments(
        &self,
        given: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, serde_json::Value>, String> {
        self.arguments(given, Input::check)
    }

    fn arguments(
        &self,
        given: &BTreeMap<String, String>,
        read: impl Fn(&Input, &str) -> Result<serde_json::Value, String>,
    ) -> Result<BTreeMap<String, serde_json::Value>, String> {
        let mut arguments = BTreeMap::new();
        for input in &self.inputs {
            let value = given
                .get(&input.name)
                .ok_or_else(|| format!("missing input `{}`", input.name))?;
            arguments.insert(input.name.clone(), read(input, value)?);
        }
        match given.keys().find(|name| !arguments.contains_key(*name)) {
            Some(name) => Err(format!("unknown input `{name}`")),
            None => Ok(arguments),
        }
    }

    pub fn can_text(&self) -> Vec<String> {
        self.can.iter().map(ToString::to_string).collect()
    }

    pub fn permissions(&self) -> Vec<Permission> {
        let repeated = loops(&self.body);
        self.can
            .iter()
            .map(|capability| {
                let mut lines = BTreeSet::new();
                lines_using(&self.body, capability, &mut lines);
                let mut repeats = BTreeSet::new();
                for repeated in &repeated {
                    lines_using(&repeated.body, capability, &mut repeats);
                }
                Permission {
                    can: capability.to_string(),
                    lines: lines.into_iter().collect(),
                    repeats: repeats.into_iter().collect(),
                }
            })
            .collect()
    }

    pub fn digest(&self) -> String {
        let bytes = serde_json::to_vec(self).expect("an executable always serializes");
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}
