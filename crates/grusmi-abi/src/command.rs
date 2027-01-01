use std::collections::BTreeMap;
use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::destinations::PLACES;
use crate::device::{OpClass, OpSpec, Phrase};
use crate::exe::{Scope, valid_op};
use crate::{Confidentiality, Executable, Field, Record, Schema, join_with, valid_variable};

pub const RUN_NODE: &str = "run";

const IMAGE_PREFIX: &str = "sha256:";
const IMAGE_DIGITS: usize = 64;
const SHORT_IMAGE: usize = 12;
const NAMES_OF_FILE_OPERATIONS: [&str; 3] = ["read", "write", "list"];
const RUN_MODE: &str = "run";
const COPY_HOLE: &str = "copy";

pub const FREE_TEXT: &str = "command";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommandResult {
    #[default]
    Output,
    Check,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommandOn {
    #[default]
    Data,
    Copy,
}

impl CommandOn {
    pub fn is_data(&self) -> bool {
        *self == CommandOn::Data
    }
}

fn is_not_free(free: &bool) -> bool {
    !free
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub image: String,
    pub run: Vec<String>,
    pub phrase: String,
    pub result: CommandResult,
    pub confidential: bool,
    pub memory_mb: NonZeroU64,
    pub seconds: NonZeroU64,
    #[serde(default, skip_serializing_if = "CommandOn::is_data")]
    pub on: CommandOn,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected: Vec<String>,
    #[serde(default, skip_serializing_if = "is_not_free")]
    pub free: bool,
}

fn holes(phrase: &str) -> Vec<&str> {
    phrase
        .split('{')
        .skip(1)
        .filter_map(|rest| rest.split_once('}'))
        .map(|(hole, _)| hole)
        .collect()
}

fn parameters(phrase: &str, on: CommandOn) -> Value {
    let holes = holes(phrase);
    let kind = match on {
        CommandOn::Data => json!({ "type": "string" }),
        CommandOn::Copy => Value::from(Schema::Resource),
    };
    let properties: Map<String, Value> = holes
        .iter()
        .map(|hole| ((*hole).to_owned(), kind.clone()))
        .collect();
    json!({ "type": "object", "properties": properties, "required": holes })
}

fn free_parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            FREE_TEXT: {
                "type": "string",
                "description": "What sh -c runs in /work, which is the copy; what it writes there stays"
            }
        },
        "required": [FREE_TEXT],
    })
}

fn is_image_id(image: &str) -> bool {
    image.strip_prefix(IMAGE_PREFIX).is_some_and(|digits| {
        digits.len() == IMAGE_DIGITS
            && digits
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

pub(crate) fn check_image(image: &str) -> Result<(), String> {
    if is_image_id(image) {
        return Ok(());
    }
    Err(format!(
        "image must be the id of a local image, as in {IMAGE_PREFIX}<{IMAGE_DIGITS} hexadecimal digits>, not `{image}`"
    ))
}

pub(crate) fn short_image(image: &str) -> &str {
    let digits = image.strip_prefix(IMAGE_PREFIX).unwrap_or(image);
    digits.get(..SHORT_IMAGE).unwrap_or(digits)
}

pub(crate) fn shown_words(words: &[String]) -> String {
    let words: Vec<String> = words.iter().map(|word| shown_word(word)).collect();
    words.join(" ")
}

fn check_name(name: &str) -> Result<(), String> {
    let op = operation(name);
    if name.contains('.') || !valid_op(&op) {
        return Err(
            "a name is a lowercase letter followed by lowercase letters, digits or `_`".to_owned(),
        );
    }
    if NAMES_OF_FILE_OPERATIONS.contains(&name) {
        return Err("that is the name of a file operation, choose another one".to_owned());
    }
    Ok(())
}

fn check_phrase(name: &str, phrase: &str) -> Result<(), String> {
    let start = format!("Run {name}");
    let says = |problem: String| format!("the phrase `{phrase}` {problem}");
    let is_named = phrase
        .strip_prefix(&start)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '));
    if !is_named {
        return Err(says(format!("must start with `{start}`")));
    }
    let holes = holes(phrase);
    if holes.len() > 1 {
        return Err(says("can have one hole at most".to_owned()));
    }
    if let Some(place) = holes.iter().find(|hole| PLACES.contains(hole)) {
        return Err(says(format!(
            "cannot name its hole {{{place}}}: it would choose a place, and a command only receives data"
        )));
    }
    if holes.iter().any(|hole| !valid_variable(hole)) {
        return Err(says("can only have words and holes".to_owned()));
    }
    Phrase::read(phrase, &parameters(phrase, CommandOn::Data))
        .map(drop)
        .map_err(says)
}

fn check_protected(paths: &[String]) -> Result<(), String> {
    for (index, path) in paths.iter().enumerate() {
        if Scope::path(path).is_err() || path.contains(':') {
            return Err(format!(
                "`{path}` is not a path to protect: write a folder or a file inside the copy, such as tests/, without `:` or empty, `.` or `..` segments"
            ));
        }
        let folder = |path: &str| format!("{}/", path.trim_end_matches('/'));
        let overlaps = |other: &&String| {
            folder(other).starts_with(&folder(path)) || folder(path).starts_with(&folder(other))
        };
        if let Some(other) = paths[..index].iter().find(overlaps) {
            return Err(format!("`{other}` and `{path}` protect the same place"));
        }
    }
    Ok(())
}

fn shown_word(word: &str) -> String {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "_-./:=@%+,".contains(c);
    if !word.is_empty() && word.chars().all(is_plain) {
        word.to_owned()
    } else {
        Value::from(word).to_string()
    }
}

pub fn operation(name: &str) -> String {
    format!("{RUN_NODE}.{name}")
}

pub fn command_of(op: &str) -> Option<&str> {
    op.strip_prefix(RUN_NODE)?.strip_prefix('.')
}

pub fn default_phrase(name: &str) -> String {
    format!("Run {name} on {{data}}")
}

fn phrase_on_a_copy(name: &str) -> String {
    format!("Run {name} on {{{COPY_HOLE}}}")
}

impl CommandOn {
    pub fn phrase(self, name: &str, free: bool) -> String {
        match self {
            _ if free => String::new(),
            CommandOn::Data => default_phrase(name),
            CommandOn::Copy => phrase_on_a_copy(name),
        }
    }
}

impl CommandResult {
    pub fn by_default(free: bool) -> CommandResult {
        if free {
            CommandResult::Check
        } else {
            CommandResult::Output
        }
    }
}

pub fn check_schema() -> Schema {
    let field = |name: &str, schema: Schema| Field {
        name: name.to_owned(),
        schema,
    };
    Schema::Record(Record {
        name: "check".to_owned(),
        fields: vec![
            field("passed", Schema::YesNo),
            field("output", Schema::Text),
        ],
    })
}

impl Command {
    pub fn check(&self, name: &str) -> Result<(), String> {
        check_name(name)
            .and_then(|()| self.check_box())
            .and_then(|()| self.check_place())
            .and_then(|()| self.check_words(name))
            .map_err(|problem| format!("command `{name}`: {problem}"))
    }

    fn check_box(&self) -> Result<(), String> {
        check_image(&self.image)?;
        if !self.free && self.run.first().is_none_or(String::is_empty) {
            return Err("run needs the program to run".to_owned());
        }
        if self.run.iter().any(|word| word.contains('\0')) {
            return Err("run cannot have null characters".to_owned());
        }
        Ok(())
    }

    fn check_place(&self) -> Result<(), String> {
        match (self.on, self.free) {
            (CommandOn::Data, true) => {
                Err("free needs a copy to work on: write on = \"copy\"".to_owned())
            }
            (CommandOn::Data, false) if !self.protected.is_empty() => {
                Err("protected needs a copy to protect: write on = \"copy\"".to_owned())
            }
            (CommandOn::Copy, true) if !self.protected.is_empty() => Err(
                "protected and free do not go together: what a free command writes stays in the copy"
                    .to_owned(),
            ),
            _ => check_protected(&self.protected),
        }
    }

    fn check_words(&self, name: &str) -> Result<(), String> {
        if !self.free {
            check_phrase(name, &self.phrase)?;
            if self.on == CommandOn::Copy && self.hole().is_none() {
                return Err(format!(
                    "the phrase `{}` needs a hole for the copy, as in `{}`",
                    self.phrase,
                    phrase_on_a_copy(name)
                ));
            }
            return Ok(());
        }
        if !self.run.is_empty() {
            return Err("a free command has no run: the agent writes what it runs".to_owned());
        }
        if !self.phrase.is_empty() {
            return Err(
                "a free command has no phrase: only an agent can use it, with <name> to run"
                    .to_owned(),
            );
        }
        Ok(())
    }

    fn is_used_like(&self, other: &Command) -> bool {
        self.phrase == other.phrase
            && self.result == other.result
            && self.on == other.on
            && self.free == other.free
    }

    pub fn hole(&self) -> Option<&str> {
        holes(&self.phrase).first().copied()
    }

    pub fn short_image(&self) -> &str {
        short_image(&self.image)
    }

    pub fn terms(&self) -> String {
        let runs = if self.free {
            "whatever the agent writes".to_owned()
        } else {
            shown_words(&self.run)
        };
        let place = match (self.on, self.free) {
            (CommandOn::Data, _) => String::new(),
            (CommandOn::Copy, true) => ", on a copy that it can change".to_owned(),
            (CommandOn::Copy, false) if self.protected.is_empty() => {
                ", on a copy that it cannot change".to_owned()
            }
            (CommandOn::Copy, false) => format!(
                ", on a copy that it cannot change, with {} from the original",
                join_with(&self.protected, "and")
            ),
        };
        let kind = match self.result {
            CommandResult::Output => "",
            CommandResult::Check => ", as a check",
        };
        let level = if self.confidential {
            ""
        } else {
            ", with a public result"
        };
        format!(
            "{} in the image {}, up to {} MiB and {} s{place}{kind}{level}",
            runs,
            self.short_image(),
            self.memory_mb,
            self.seconds
        )
    }
}

pub fn command_op(name: &str, command: &Command) -> OpSpec {
    OpSpec {
        mode: (command.on == CommandOn::Copy).then(|| RUN_MODE.to_owned()),
        name: operation(name),
        description: format!("Run {}", command.terms()),
        parameters: if command.free {
            free_parameters()
        } else {
            parameters(&command.phrase, command.on)
        },
        confidentiality: if command.confidential {
            Confidentiality::Confidential
        } else {
            Confidentiality::Public
        },
        exports: false,
        effects: false,
        class: OpClass::Execute,
        destinations: Vec::new(),
        phrases: (!command.free)
            .then(|| command.phrase.clone())
            .into_iter()
            .collect(),
        returns: match command.result {
            CommandResult::Output => None,
            CommandResult::Check => Some(check_schema()),
        },
    }
}

fn used(executable: &Executable) -> impl Iterator<Item = &str> {
    let ops = executable.can.iter();
    ops.filter_map(|capability| command_of(&capability.op))
}

impl Executable {
    pub fn pin_commands(&mut self, known: &BTreeMap<String, Command>) {
        self.commands = used(self)
            .filter_map(|name| Some((name.to_owned(), known.get(name)?.clone())))
            .collect();
    }

    pub fn outdated_command(&self, known: &BTreeMap<String, Command>) -> Option<String> {
        used(self).find_map(|name| match (self.commands.get(name), known.get(name)) {
            (Some(pinned), Some(current)) if pinned == current => None,
            (None, None) => None,
            (Some(_), None) => Some(format!(
                "the command `{name}` is no longer in the configuration"
            )),
            (_, Some(_)) => Some(format!(
                "the command `{name}` changed after the program was approved"
            )),
        })
    }

    pub fn with_current_commands(&self, known: &BTreeMap<String, Command>) -> Option<Executable> {
        let keep_their_result = self.commands.iter().all(|(name, pinned)| {
            known
                .get(name)
                .is_some_and(|current| current.is_used_like(pinned))
        });
        keep_their_result.then(|| {
            let mut renewed = self.clone();
            renewed.pin_commands(known);
            renewed
        })
    }
}
