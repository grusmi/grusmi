use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::command::{CommandOn, CommandResult};
use grusmi_abi::destinations::{HOSTS, Listed, is_address, listed, listed_places, setting_of};
use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::network::{HTTP_DRIVER, ListedHost};
use grusmi_abi::{Confidentiality, Schema, join_with};
use serde::de::Error;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Number, Value};

use crate::commands::resolved;

pub(crate) const DRIVER: &str = "case";
const OK: u16 = 200;

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseFile {
    #[serde(default)]
    pub nodes: BTreeMap<String, NodeSection>,
    #[serde(default)]
    pub commands: BTreeMap<String, CommandSection>,
    #[serde(default, rename = "case")]
    pub cases: Vec<Case>,
}

impl CaseFile {
    pub fn parse(text: &str) -> Result<CaseFile, String> {
        let file: CaseFile = toml::from_str(text).map_err(|error| located(text, &error))?;
        if file.cases.is_empty() {
            return Err("the file has no cases; write at least one [[case]]".to_owned());
        }
        resolved(&file.commands)?;
        Ok(file)
    }
}

fn located(text: &str, error: &toml::de::Error) -> String {
    let message = error.message().replace('\n', ", ");
    let before = error.span().and_then(|span| text.get(..span.start));
    match before {
        Some(before) => {
            let line = before.matches('\n').count() + 1;
            format!("line {line} of the case file: {message}")
        }
        None => message,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseDriver {
    Http,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, expecting = "a [nodes.<prefix>] section")]
pub struct NodeSection {
    #[serde(default)]
    pub driver: Option<CaseDriver>,
    #[serde(default = "confidential")]
    pub confidential: bool,
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    #[serde(default)]
    pub ops: Vec<NodeOp>,
}

impl NodeSection {
    pub(crate) fn is_simulated(&self) -> bool {
        !self.ops.is_empty()
    }

    pub(crate) fn reaches_sites(&self) -> bool {
        self.driver == Some(CaseDriver::Http)
    }

    fn driver_name(&self) -> &'static str {
        if self.reaches_sites() {
            HTTP_DRIVER
        } else {
            DRIVER
        }
    }

    pub(crate) fn places(&self, spec: &OpSpec) -> Listed {
        let mut places = listed_places(self.driver_name(), spec, &self.settings);
        places.retain(|name, _| self.settings.contains_key(setting_of(name)));
        places
    }

    pub(crate) fn check_settings(&self, node: &str, ops: &[OpSpec]) -> Result<(), String> {
        let destinations = ops.iter().flat_map(|op| &op.destinations);
        let known: BTreeSet<&str> = destinations
            .filter(|name| is_address(name) || self.reaches_sites())
            .map(|name| setting_of(name))
            .collect();
        let mut names = self.settings.keys();
        let Some(unknown) = names.find(|name| !known.contains(name.as_str())) else {
            return self.check_hosts();
        };
        let known: Vec<String> = known.iter().map(|name| format!("`{name}`")).collect();
        let reason = if known.is_empty() {
            "this node goes nowhere that a setting can say".to_owned()
        } else {
            format!("only {} says where it goes", join_with(&known, "or"))
        };
        Err(format!(
            "the node `{node}` of a case has the setting `{unknown}`, and {reason}"
        ))
    }

    fn check_hosts(&self) -> Result<(), String> {
        let hosts = self.settings.get(HOSTS).filter(|_| self.reaches_sites());
        let hosts = hosts.map(|hosts| listed(hosts)).unwrap_or_default();
        let mut parsed = hosts.iter().map(|host| ListedHost::parse(host));
        parsed.try_for_each(|host| host.map(|_| ()))
    }

    pub(crate) fn confidentiality(&self) -> Confidentiality {
        if self.confidential {
            Confidentiality::Confidential
        } else {
            Confidentiality::Public
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(
    deny_unknown_fields,
    expecting = "an operation written as [[nodes.<name>.ops]]"
)]
pub struct NodeOp {
    pub name: String,
    pub class: OpClass,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub phrases: Vec<String>,
    #[serde(default)]
    pub destinations: Vec<String>,
    #[serde(default, deserialize_with = "optional_value")]
    pub parameters: Option<Value>,
    #[serde(default)]
    pub effects: Option<bool>,
    #[serde(default)]
    pub exports: bool,
}

fn confidential() -> bool {
    true
}

impl Default for NodeSection {
    fn default() -> NodeSection {
        NodeSection {
            driver: None,
            confidential: confidential(),
            settings: BTreeMap::new(),
            ops: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, expecting = "a [commands.<name>] section")]
pub struct CommandSection {
    pub phrase: Option<String>,
    pub result: Option<CommandResult>,
    #[serde(default = "confidential")]
    pub confidential: bool,
    #[serde(default)]
    pub on: CommandOn,
    #[serde(default)]
    pub protected: Vec<String>,
    #[serde(default)]
    pub free: bool,
}

pub type Files = BTreeMap<String, BTreeMap<String, String>>;

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, expecting = "a [[case]] section")]
pub struct Case {
    pub name: String,
    #[serde(default, deserialize_with = "inputs")]
    pub inputs: BTreeMap<String, String>,
    #[serde(default)]
    pub confidential: Vec<String>,
    #[serde(default)]
    pub files: Files,
    #[serde(default)]
    pub images: Files,
    #[serde(default)]
    pub http: Vec<HttpAnswer>,
    #[serde(default, rename = "answer")]
    pub answers: Vec<DriverAnswer>,
    #[serde(default)]
    pub operator: Vec<OperatorReply>,
    #[serde(default, rename = "command")]
    pub commands: Vec<CommandAnswer>,
    #[serde(default, rename = "reply")]
    pub replies: Vec<Reply>,
    #[serde(default)]
    pub expect: Expect,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, expecting = "an answer written as [[case.http]]")]
pub struct HttpAnswer {
    pub url: String,
    #[serde(default = "ok")]
    pub status: u16,
    #[serde(default)]
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(
    deny_unknown_fields,
    expecting = "an answer written as [[case.command]]"
)]
pub struct CommandAnswer {
    pub name: String,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub errors: String,
    #[serde(default)]
    pub code: i32,
}

fn ok() -> u16 {
    OK
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RawDriverAnswer")]
pub struct DriverAnswer {
    pub op: String,
    pub answer: Result<String, String>,
}

#[derive(Deserialize)]
#[serde(
    deny_unknown_fields,
    expecting = "an answer written as [[case.answer]]"
)]
struct RawDriverAnswer {
    op: String,
    text: Option<String>,
    error: Option<String>,
}

impl TryFrom<RawDriverAnswer> for DriverAnswer {
    type Error = String;

    fn try_from(raw: RawDriverAnswer) -> Result<DriverAnswer, String> {
        let answer = match (raw.text, raw.error) {
            (Some(text), None) => Ok(text),
            (None, Some(error)) => Err(error),
            _ => return Err("an answer has exactly one of `text` and `error`".to_owned()),
        };
        Ok(DriverAnswer { op: raw.op, answer })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(
    deny_unknown_fields,
    expecting = "an answer written as [[case.operator]]"
)]
pub struct OperatorReply {
    pub reply: String,
    #[serde(default)]
    pub public: bool,
}

impl OperatorReply {
    pub fn confidentiality(&self) -> Confidentiality {
        if self.public {
            Confidentiality::Public
        } else {
            Confidentiality::Confidential
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RawSelector")]
pub enum Selector {
    Text(String),
    Line(u32),
}

#[derive(Deserialize)]
#[serde(
    untagged,
    expecting = "`step` is the start of the text of a step, or its line number"
)]
enum RawSelector {
    Text(String),
    Line(u32),
}

impl TryFrom<RawSelector> for Selector {
    type Error = String;

    fn try_from(raw: RawSelector) -> Result<Selector, String> {
        match raw {
            RawSelector::Text(text) if text.trim().is_empty() => {
                Err("`step` cannot be empty".to_owned())
            }
            RawSelector::Text(text) => Ok(Selector::Text(text)),
            RawSelector::Line(line) => Ok(Selector::Line(line)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(try_from = "RawReply")]
pub struct Reply {
    pub step: Selector,
    pub turn: Turn,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Turn {
    Calls(Vec<Call>),
    Done { result: Value, despite: Vec<String> },
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(try_from = "RawCall")]
pub struct Call {
    pub op: String,
    pub arguments: Value,
}

#[derive(Deserialize)]
#[serde(expecting = "a call such as { op = \"fs.read\", path = \"a.txt\" }")]
struct RawCall {
    op: String,
    #[serde(flatten)]
    arguments: BTreeMap<String, toml::Value>,
}

impl TryFrom<RawCall> for Call {
    type Error = String;

    fn try_from(raw: RawCall) -> Result<Call, String> {
        let arguments: Map<String, Value> = raw
            .arguments
            .into_iter()
            .map(|(name, value)| Ok((name, to_json(value)?)))
            .collect::<Result<_, String>>()?;
        Ok(Call {
            op: raw.op,
            arguments: Value::Object(arguments),
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, expecting = "a reply written as [[case.reply]]")]
struct RawReply {
    step: Selector,
    calls: Option<Vec<Call>>,
    #[serde(default, deserialize_with = "optional_value")]
    result: Option<Value>,
    failed: Option<String>,
    despite: Option<Vec<String>>,
}

impl TryFrom<RawReply> for Reply {
    type Error = String;

    fn try_from(raw: RawReply) -> Result<Reply, String> {
        let turn = match (raw.calls, raw.result, raw.failed) {
            (Some(calls), None, None) if calls.is_empty() => {
                return Err("`calls` cannot be empty".to_owned());
            }
            (Some(calls), None, None) => Turn::Calls(calls),
            (None, Some(result), None) => {
                return Ok(Reply {
                    step: raw.step,
                    turn: Turn::Done {
                        result,
                        despite: raw.despite.unwrap_or_default(),
                    },
                });
            }
            (None, None, Some(reason)) => Turn::Failed(reason),
            _ => {
                return Err("a reply has exactly one of `calls`, `result` and `failed`".to_owned());
            }
        };
        if raw.despite.is_some() {
            return Err("`despite` goes with `result`".to_owned());
        }
        Ok(Reply {
            step: raw.step,
            turn,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpectedStatus {
    #[default]
    Done,
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default, expecting = "a [case.expect] section")]
pub struct Expect {
    pub status: ExpectedStatus,
    #[serde(deserialize_with = "optional_value")]
    pub output: Option<Value>,
    pub output_contains: Option<String>,
    pub failure_contains: Option<String>,
    pub calls: Option<Vec<String>>,
    pub told: Option<Vec<String>>,
    pub blocked: Vec<String>,
    pub ran: Vec<Selector>,
    pub skipped: Vec<Selector>,
    pub files: Files,
}

fn to_json(value: toml::Value) -> Result<Value, String> {
    Ok(match value {
        toml::Value::String(text) => Value::String(text),
        toml::Value::Integer(number) => Value::from(number),
        toml::Value::Float(number) => Number::from_f64(number)
            .map(Value::Number)
            .ok_or_else(|| format!("{number} is not a finite number"))?,
        toml::Value::Boolean(flag) => Value::Bool(flag),
        toml::Value::Datetime(date) => {
            return Err(format!("write a date between quotes: \"{date}\""));
        }
        toml::Value::Array(items) => {
            Value::Array(items.into_iter().map(to_json).collect::<Result<_, _>>()?)
        }
        toml::Value::Table(table) => Value::Object(
            table
                .into_iter()
                .map(|(name, value)| Ok((name, to_json(value)?)))
                .collect::<Result<_, String>>()?,
        ),
    })
}

fn optional_value<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    let value = toml::Value::deserialize(deserializer)?;
    to_json(value).map(Some).map_err(D::Error::custom)
}

fn inputs<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    BTreeMap::<String, toml::Value>::deserialize(deserializer)?
        .into_iter()
        .map(|(name, value)| Ok((name, Schema::render(&to_json(value)?))))
        .collect::<Result<_, String>>()
        .map_err(D::Error::custom)
}
