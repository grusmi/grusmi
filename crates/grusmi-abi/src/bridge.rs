use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::destinations::{is_address, listed};
use crate::device::{Manifest, OpClass, OpSpec, Phrase};
use crate::exe::{Scope, reference_spans, valid_segment};
use crate::server_box::BOX_SETTING;
use crate::session::SESSION_SETTING;
use crate::{Confidentiality, NodeManifest, join_with, valid_variable};

pub const NODE_OPS_FLAG: &str = "node_ops";
pub const OPS_SETTING: &str = "ops";
pub const SURVEY_OP: &str = "survey";
pub const OPS_PREFIX: &str = "node";
pub const MOST_OPS: usize = 64;

const FINGERPRINT_PREFIX: &str = "sha256:";
const FINGERPRINT_DIGITS: usize = 64;
const TAG_BYTES: usize = 4;
const LONGEST_TOOL: usize = 128;
const PLACES: [&str; 2] = ["path", "url"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hint {
    ReadOnly,
    Additive,
    Destructive,
    Idempotent,
}

impl Hint {
    fn told(self) -> &'static str {
        match self {
            Hint::ReadOnly => "only reads",
            Hint::Additive => "only adds",
            Hint::Destructive => "can destroy",
            Hint::Idempotent => "changes nothing more when repeated",
        }
    }
}

pub fn hints_told(hints: &[Hint]) -> String {
    let told: Vec<String> = hints.iter().map(|hint| hint.told().to_owned()).collect();
    let says = (!told.is_empty()).then(|| format!("says it {}", join_with(&told, "and")));
    let silence =
        (!hints.contains(&Hint::ReadOnly)).then(|| "does not say it only reads".to_owned());
    let both: Vec<String> = silence.into_iter().chain(says).collect();
    join_with(&both, "and")
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeOp {
    pub name: String,
    pub tool: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggested: Vec<String>,
    #[serde(deserialize_with = "chosen_class")]
    pub class: OpClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    pub phrase: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub to: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<Hint>,
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub split: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub arguments: BTreeMap<String, String>,
}

fn chosen_class<'de, D: Deserializer<'de>>(deserializer: D) -> Result<OpClass, D::Error> {
    let written = String::deserialize(deserializer)?;
    OpClass::deserialize(de::value::StrDeserializer::<de::value::Error>::new(
        &written,
    ))
    .map_err(|_| {
        de::Error::custom(format!(
            "`{written}` is not a class: you decide it, and it is observe, change, execute, emit or commit"
        ))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Remote,
    Box,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Piece<'t> {
    Text(&'t str),
    Hole(&'t str),
}

fn pieces(template: &str) -> Vec<Piece<'_>> {
    let mut pieces = Vec::new();
    let mut at = 0;
    for (name, span) in reference_spans(template) {
        if span.start > at {
            pieces.push(Piece::Text(&template[at..span.start]));
        }
        pieces.push(Piece::Hole(name));
        at = span.end;
    }
    if at < template.len() {
        pieces.push(Piece::Text(&template[at..]));
    }
    pieces
}

pub fn holes_of(template: &str) -> Vec<&str> {
    let holes = pieces(template)
        .into_iter()
        .filter_map(|piece| match piece {
            Piece::Hole(name) => Some(name),
            Piece::Text(_) => None,
        });
    holes.collect()
}

pub fn filled(template: &str, values: &BTreeMap<String, String>) -> Option<String> {
    pieces(template)
        .into_iter()
        .map(|piece| match piece {
            Piece::Text(text) => Some(text),
            Piece::Hole(name) => values.get(name).map(String::as_str),
        })
        .collect()
}

pub fn split_by(pattern: &str, value: &str) -> Option<BTreeMap<String, String>> {
    let pieces = pieces(pattern);
    let separators: Vec<&str> = pieces
        .iter()
        .filter_map(|piece| match piece {
            Piece::Text(text) => Some(*text),
            Piece::Hole(_) => None,
        })
        .collect();
    let mut found = BTreeMap::new();
    let mut rest = value;
    for (index, piece) in pieces.iter().enumerate() {
        match piece {
            Piece::Text(text) => rest = rest.strip_prefix(text)?,
            Piece::Hole(name) => {
                let end = match pieces.get(index + 1) {
                    Some(Piece::Text(next)) => rest.find(next)?,
                    _ => rest.len(),
                };
                let (part, after) = rest.split_at(end);
                if part.is_empty() || separators.iter().any(|text| part.contains(text)) {
                    return None;
                }
                found.insert((*name).to_owned(), part.to_owned());
                rest = after;
            }
        }
    }
    rest.is_empty().then_some(found)
}

fn is_a_fingerprint(text: &str) -> bool {
    text.strip_prefix(FINGERPRINT_PREFIX).is_some_and(|digits| {
        digits.len() == FINGERPRINT_DIGITS
            && digits
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

pub fn is_a_tool_name(name: &str) -> bool {
    (1..=LONGEST_TOOL).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-./".contains(&byte))
}

fn has_adjacent_holes(pattern: &str) -> bool {
    pieces(pattern)
        .windows(2)
        .any(|pair| matches!(pair, [Piece::Hole(_), Piece::Hole(_)]))
}

impl NodeOp {
    fn parameters(&self) -> Value {
        let holes = holes_of(&self.phrase);
        let properties: Map<String, Value> = holes
            .iter()
            .map(|hole| ((*hole).to_owned(), json!({ "type": "string" })))
            .collect();
        json!({ "type": "object", "properties": properties, "required": holes })
    }

    fn spec(&self, confidentiality: Confidentiality, place: Place) -> OpSpec {
        let to = (!self.to.is_empty()).then(|| self.to.clone());
        OpSpec {
            name: format!("{OPS_PREFIX}.{}", self.name),
            description: self.phrase.clone(),
            parameters: self.parameters(),
            confidentiality,
            exports: place == Place::Remote && self.class != OpClass::Commit,
            effects: self.class != OpClass::Observe,
            class: self.class,
            mode: self.mode.clone(),
            destinations: to.into_iter().collect(),
            phrases: vec![self.phrase.clone()],
            returns: None,
        }
    }

    pub fn identified(&self) -> NodeOp {
        NodeOp {
            text_fingerprint: None,
            ..self.clone()
        }
    }

    pub fn tag(&self) -> String {
        let bytes = serde_json::to_vec(&self.identified()).expect("an operation always serializes");
        let digest = Sha256::digest(bytes);
        digest
            .iter()
            .take(TAG_BYTES)
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    pub fn warnings(&self) -> Vec<&'static str> {
        let mut warnings = Vec::new();
        if self.class == OpClass::Observe && !self.hints.contains(&Hint::ReadOnly) {
            warnings.push(
                "you say it only observes and the server does not say so: if it writes, a repeated call writes twice",
            );
        }
        if self.class != OpClass::Commit && self.hints.contains(&Hint::Destructive) {
            warnings.push("the server says it can destroy, and its class is not commit");
        }
        warnings
    }

    pub fn changes_since(&self, before: &NodeOp) -> Vec<&'static str> {
        let fields = [
            ("tool", self.tool != before.tool),
            ("class", self.class != before.class),
            ("mode", self.mode != before.mode),
            ("phrase", self.phrase != before.phrase),
            (
                "destination",
                self.to != before.to || self.split != before.split,
            ),
            ("arguments", self.arguments != before.arguments),
            (
                "fingerprint",
                self.fingerprint != before.fingerprint || self.hints != before.hints,
            ),
        ];
        let changed = fields.into_iter().filter(|(_, changed)| *changed);
        changed.map(|(name, _)| name).collect()
    }

    fn check_confirmed(&self) -> Result<(), String> {
        if self.suggested.is_empty() {
            return Ok(());
        }
        Err(format!(
            "its {} only a suggestion: check it, correct it and remove the line `suggested`",
            match self.suggested.as_slice() {
                [only] => format!("{only} is"),
                several => format!("{} are", join_with(several, "and")),
            }
        ))
    }

    fn check_names(&self) -> Result<(), String> {
        if !is_a_tool_name(&self.tool) {
            return Err(format!(
                "the tool {:?} cannot be named: it needs 1 to {LONGEST_TOOL} letters, digits, `_`, `-`, `.` or `/`",
                self.tool
            ));
        }
        let fingerprints = [Some(&self.fingerprint), self.text_fingerprint.as_ref()];
        match fingerprints
            .into_iter()
            .flatten()
            .find(|text| !is_a_fingerprint(text))
        {
            Some(wrong) => Err(format!(
                "{wrong:?} is not a fingerprint: grusmi node draft writes it"
            )),
            None => Ok(()),
        }
    }

    fn check_holes(&self) -> Result<(), String> {
        let holes = holes_of(&self.phrase);
        if let Some(place) = PLACES.into_iter().find(|place| holes.contains(place)) {
            return Err(format!(
                "its phrase has the hole {{{place}}}, which names a place of files and http: use another word"
            ));
        }
        Phrase::read(&self.phrase, &self.parameters())
            .map_err(|problem| format!("its phrase `{}` {problem}", self.phrase))?;
        let is_named = is_address(&self.to) && holes.contains(&self.to.as_str());
        if !self.to.is_empty() && !is_named {
            return Err(format!(
                "its phrase does not name {{{}}}, which `to` says receives the data",
                self.to
            ));
        }
        let parts: Vec<&str> = self
            .split
            .values()
            .flat_map(|text| holes_of(text))
            .collect();
        let used: BTreeSet<&str> = self
            .arguments
            .values()
            .flat_map(|text| holes_of(text))
            .collect();
        if let Some(unknown) = used
            .iter()
            .find(|name| !holes.contains(name) && !parts.contains(name))
        {
            return Err(format!(
                "its arguments use {{{unknown}}}, which is not in its phrase"
            ));
        }
        match holes
            .iter()
            .find(|name| **name != self.to && !used.contains(*name))
        {
            Some(idle) => Err(format!(
                "its phrase has {{{idle}}} and no argument sends it"
            )),
            None => Ok(()),
        }
    }

    fn check_split(&self) -> Result<(), String> {
        for (name, pattern) in &self.split {
            if *name != self.to {
                return Err(format!(
                    "split can only divide the destination {{{}}}, not {{{name}}}",
                    self.to
                ));
            }
            let parts = holes_of(pattern);
            let distinct: BTreeSet<&&str> = parts.iter().collect();
            let holes = holes_of(&self.phrase);
            let is_clear = !parts.is_empty()
                && distinct.len() == parts.len()
                && !has_adjacent_holes(pattern)
                && !parts.iter().any(|part| holes.contains(part));
            if !is_clear {
                return Err(format!(
                    "split cannot divide {{{name}}} by `{pattern}`: write distinct names with text between them, as in {{owner}}/{{name}}"
                ));
            }
        }
        Ok(())
    }

    fn check_destinations(&self, settings: &BTreeMap<String, String>) -> Result<(), String> {
        let admitted = settings.get(&self.to).map(|setting| listed(setting));
        let admitted = admitted.filter(|list| !list.is_empty()).ok_or_else(|| {
            format!(
                "it needs the setting `{}`: who may receive its data, with commas between them",
                self.to
            )
        })?;
        for entry in admitted {
            Scope::address(&entry).map_err(|_| {
                format!(
                    "the setting `{}` has {entry:?}, which is not one word",
                    self.to
                )
            })?;
            let pattern = self.split.get(&self.to);
            if let Some(pattern) = pattern.filter(|pattern| split_by(pattern, &entry).is_none()) {
                return Err(format!(
                    "the setting `{}` has {entry:?}, which does not read as `{pattern}`",
                    self.to
                ));
            }
        }
        Ok(())
    }

    fn check_place(&self, place: Place) -> Result<(), String> {
        let class = self.class.label();
        let is_possible = match place {
            Place::Remote => !matches!(self.class, OpClass::Change | OpClass::Execute),
            Place::Box => self.class != OpClass::Emit,
        };
        match place {
            Place::Remote if !is_possible => Err(format!(
                "it is of class {class}, and what a remote server changes is outside this machine: its class is observe, emit or commit"
            )),
            Place::Box if !is_possible => Err(format!(
                "it is of class {class}, and a server in a box has no way to send anything out: its class is observe, change, execute or commit"
            )),
            Place::Box if self.class != OpClass::Commit && !self.to.is_empty() => Err(
                "it has `to`, and a server in a box sends nothing out: remove that line".to_owned(),
            ),
            _ if self.to.is_empty()
                && (place == Place::Remote || self.class == OpClass::Commit) =>
            {
                Err(format!(
                    "it is of class {class} and needs `to`: the word of its phrase that names {}",
                    if place == Place::Remote {
                        "who receives its data"
                    } else {
                        "what it changes for good"
                    }
                ))
            }
            _ => Ok(()),
        }
    }

    fn check(&self, settings: &BTreeMap<String, String>, place: Place) -> Result<(), String> {
        self.check_confirmed()?;
        self.check_place(place)?;
        self.check_names()?;
        if let Some(mode) = self.mode.as_ref().filter(|mode| !valid_segment(mode)) {
            return Err(format!("its mode `{mode}` must be one lowercase word"));
        }
        self.check_split()?;
        self.check_holes()?;
        if self.to.is_empty() {
            return Ok(());
        }
        self.check_destinations(settings)
    }
}

impl NodeManifest {
    fn place_of_ops(&self) -> Place {
        if self.server_box.is_some() {
            Place::Box
        } else {
            Place::Remote
        }
    }

    pub fn check_ops(&self) -> Result<(), String> {
        let refused = |reason: String| format!("node `{}`: {reason}", self.name);
        if self.ops.len() > MOST_OPS {
            return Err(refused(format!("it has more than {MOST_OPS} operations")));
        }
        let is_bridged =
            !self.ops.is_empty() || self.server_box.is_some() || self.session.is_some();
        let mut reserved = [OPS_SETTING, BOX_SETTING, SESSION_SETTING].into_iter();
        if let Some(name) = reserved.find(|name| self.settings.contains_key(*name))
            && is_bridged
        {
            return Err(refused(format!(
                "the setting `{name}` belongs to the kernel"
            )));
        }
        let mut seen = BTreeSet::new();
        for op in &self.ops {
            if !valid_segment(&op.name) {
                return Err(refused(format!(
                    "the operation `{}` must be one lowercase word",
                    op.name
                )));
            }
            if !seen.insert(&op.name) {
                return Err(refused(format!("two operations are named `{}`", op.name)));
            }
            op.check(&self.settings, self.place_of_ops())
                .map_err(|problem| refused(format!("operation `{}`: {problem}", op.name)))?;
        }
        Ok(())
    }

    pub fn specs_of_ops(&self) -> Vec<OpSpec> {
        let is_public = self
            .settings
            .get("confidential")
            .is_some_and(|value| value == "false");
        let confidentiality = if is_public {
            Confidentiality::Public
        } else {
            Confidentiality::Confidential
        };
        let ops = self.ops.iter();
        ops.map(|op| op.spec(confidentiality, self.place_of_ops()))
            .collect()
    }

    pub fn settings_with_ops(&self) -> BTreeMap<String, String> {
        let mut settings = self.settings.clone();
        if !self.ops.is_empty() {
            let ops = serde_json::to_string(&self.ops).expect("operations always serialize");
            settings.insert(OPS_SETTING.to_owned(), ops);
        }
        if self.server_box.is_some() {
            settings.insert(BOX_SETTING.to_owned(), true.to_string());
        }
        if let Some(session) = &self.session {
            settings.insert(SESSION_SETTING.to_owned(), session.clone());
        }
        settings
    }
}

impl Manifest {
    pub fn takes_node_ops(&self) -> bool {
        self.flags.iter().any(|flag| flag == NODE_OPS_FLAG)
    }

    pub fn serving(&self, node: &NodeManifest) -> Result<Manifest, String> {
        if !self.takes_node_ops() {
            return if node.ops.is_empty() {
                Ok(self.clone())
            } else {
                Err(format!(
                    "driver \"{}\" brings its own operations, and node `{}` cannot declare others",
                    self.driver, node.name
                ))
            };
        }
        if node.ops.is_empty() {
            return Err(format!(
                "node `{}` declares no operations, and driver \"{}\" only does what its node declares: write them with grusmi node draft",
                node.name, self.driver
            ));
        }
        node.check_ops()?;
        let mut serving = self.clone();
        serving.ops.extend(node.specs_of_ops());
        serving
            .check()
            .map_err(|problem| format!("node `{}`: {problem}", node.name))?;
        Ok(serving)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParameterKind {
    Text,
    Integer,
    Number,
    YesOrNo,
    List,
    Object,
    Unknown,
}

impl ParameterKind {
    pub fn can_be_filled(self) -> bool {
        matches!(
            self,
            ParameterKind::Text
                | ParameterKind::Integer
                | ParameterKind::Number
                | ParameterKind::YesOrNo
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            ParameterKind::Text => "text",
            ParameterKind::Integer => "integer",
            ParameterKind::Number => "number",
            ParameterKind::YesOrNo => "true or false",
            ParameterKind::List => "list, written as JSON",
            ParameterKind::Object => "object, written as JSON",
            ParameterKind::Unknown => "unknown type, written as JSON",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurveyedParameter {
    pub name: String,
    pub kind: ParameterKind,
    pub required: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurveyedTool {
    pub name: String,
    pub description: String,
    pub parameters: Vec<SurveyedParameter>,
    pub hints: Vec<Hint>,
    pub fingerprint: String,
    pub text_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Survey {
    pub revision: String,
    pub tools: Vec<SurveyedTool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing<'s> {
    Same,
    OtherText(&'s SurveyedTool),
    Changed(&'s SurveyedTool),
    Gone,
}

impl Survey {
    pub fn tool(&self, name: &str) -> Option<&SurveyedTool> {
        self.tools.iter().find(|tool| tool.name == name)
    }

    pub fn missing_in(&self, op: &NodeOp) -> Vec<&SurveyedParameter> {
        let parameters = self.tool(&op.tool).map(|tool| tool.parameters.iter());
        parameters
            .into_iter()
            .flatten()
            .filter(|parameter| parameter.required && !op.arguments.contains_key(&parameter.name))
            .collect()
    }

    pub fn standing_of(&self, op: &NodeOp) -> Standing<'_> {
        let Some(tool) = self.tool(&op.tool) else {
            return Standing::Gone;
        };
        if tool.fingerprint != op.fingerprint || tool.problem.is_some() {
            return Standing::Changed(tool);
        }
        match &op.text_fingerprint {
            Some(text) if *text != tool.text_fingerprint => Standing::OtherText(tool),
            _ => Standing::Same,
        }
    }
}

pub fn is_a_hole_name(name: &str) -> bool {
    valid_variable(name) && !PLACES.contains(&name)
}
