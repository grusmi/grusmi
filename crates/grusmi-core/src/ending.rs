use std::fmt;

use grusmi_abi::{SYS_EXIT, Schema, canonical_json};
use serde_json::Value;

use crate::frame::data_frame;

pub const MAX_REPAIRS: u8 = 2;

const MAX_EXIT_CODE: u64 = 255;

const BLOCKED_SOURCE: &str = "blocked operations";
const ACCOUNT_FOR_BLOCKS: &str = "error: EPERM: some operations were blocked and are not accounted for. If the instruction is done without them, call sys_exit with outcome \"done\" and copy the label of each one into `despite`, exactly as listed. If not, call sys_exit with outcome \"failed\".";

const NO_CLOSING: &str = "error: EINVAL: the step is still open. Call sys_exit with outcome \"done\" and the result, or with outcome \"failed\" and the reason.";

const ACCOUNT_BY_FORMAT: &str = "error: EPERM: some operations were blocked and are not accounted for. If the instruction is done without them, answer with the whole JSON object again, `outcome` \"done\", and copy the label of each one into `despite`, exactly as listed. If not, set `outcome` to \"failed\".";

const NO_CLOSING_BY_FORMAT: &str = "error: EINVAL: the step is still open. Answer with the JSON object alone: `outcome` \"done\" and the result, or `outcome` \"failed\" and the reason.";

const EMPTY_LIST: &str = " If there is nothing to list, the result is the empty list [].";

const OUTCOME: &str = "outcome";
const EXIT_FIELDS: [&str; 5] = [OUTCOME, "result", "reason", "code", "despite"];
const MALFORMED: &str = "_raw";
const NOT_JSON: &str = "the closing is not valid JSON or repeats a key";
const NOT_AN_OBJECT: &str = "the closing must be a JSON object";
pub(crate) const NO_OUTCOME: &str = "`outcome` is missing: it must be done or failed";
const NO_REASON: &str = "it failed without a reason";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closing {
    Call,
    Format,
}

impl Closing {
    pub(crate) fn order(self, schema: &Schema) -> String {
        let shape = match schema {
            Schema::Text => String::new(),
            typed => format!(
                " The result must be {}.{}",
                typed.describe(),
                empty_list(typed)
            ),
        };
        match self {
            Closing::Call => format!(
                "Finish by calling sys_exit with outcome \"done\" and the result as `result`.{shape} If you could not do it, call sys_exit with outcome \"failed\" and say why in `reason`."
            ),
            Closing::Format => format!(
                "Answer with a single JSON object and nothing else: `outcome` \"done\", the result as `result`, `reason` null and `despite` an empty list.{shape} If you could not do it, set `outcome` to \"failed\" and `result` to null, and say why in `reason`."
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expects {
    pub schema: Schema,
    pub needs_value: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exit {
    pub has_outcome: bool,
    pub failed: bool,
    pub result: Value,
    pub reason: String,
    pub despite: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    Unaccounted(Vec<String>),
    Invalid(String),
    NotAlone,
    NoClosing,
    Cut(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ending {
    Done(String),
    Failed(String),
    Repair(Problem),
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Problem::Unaccounted(labels) => {
                let labels: Vec<String> = labels
                    .iter()
                    .map(|label| escaped(label).replace('`', "\\u0060"))
                    .collect();
                write!(
                    f,
                    "blocked and not accounted for: `{}`",
                    labels.join("`, `")
                )
            }
            Problem::Invalid(problem) => f.write_str(problem),
            Problem::NotAlone => f.write_str("sys_exit must be the only call of its turn"),
            Problem::NoClosing => f.write_str("the step ended without declaring a closing"),
            Problem::Cut(tokens) => write!(f, "the answer was cut at {tokens} tokens"),
        }
    }
}

impl Problem {
    pub fn reply(&self, schema: &Schema, closing: Closing) -> String {
        let by_format = closing == Closing::Format;
        let empty = empty_list(schema);
        match self {
            Problem::Unaccounted(labels) => {
                let labels: Vec<String> = labels.iter().map(|label| quoted(label)).collect();
                let list = data_frame(BLOCKED_SOURCE, &format!("[{}]", labels.join(", ")));
                let order = if by_format {
                    ACCOUNT_BY_FORMAT
                } else {
                    ACCOUNT_FOR_BLOCKS
                };
                format!("{order}\n{list}")
            }
            Problem::Invalid(_) if by_format => format!(
                "error: EINVAL: {self}. Answer with the whole JSON object again.{empty}"
            ),
            Problem::Invalid(_) => {
                format!("error: EINVAL: {self}. Call sys_exit again.{empty}")
            }
            Problem::NotAlone if by_format => {
                "error: EINVAL: the closing came with other calls. Answer with the JSON object alone."
                    .to_owned()
            }
            Problem::NotAlone => {
                format!("error: EINVAL: {self}; call it again after the other calls answer")
            }
            Problem::NoClosing if by_format => format!("{NO_CLOSING_BY_FORMAT}{empty}"),
            Problem::NoClosing => format!("{NO_CLOSING}{empty}"),
            Problem::Cut(tokens) if by_format => format!(
                "error: EMSGSIZE: your answer was cut at {tokens} tokens and nothing in it counts. Answer again with the JSON object alone and make it shorter."
            ),
            Problem::Cut(tokens) => format!(
                "error: EMSGSIZE: your answer was cut at {tokens} tokens and nothing in it counts, not even its calls. Answer again and make it shorter."
            ),
        }
    }
}

fn empty_list(schema: &Schema) -> &'static str {
    match schema {
        Schema::List(_) => EMPTY_LIST,
        _ => "",
    }
}

fn escaped(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' | '\\' => escaped.extend(['\\', c]),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            c if c.is_alphanumeric() || (' '..='~').contains(&c) => escaped.push(c),
            c => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    escaped.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    escaped
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", escaped(text))
}

fn strict_object(text: &str) -> Result<Value, String> {
    match canonical_json(text) {
        Some(value @ Value::Object(_)) => Ok(value),
        Some(_) => Err(NOT_AN_OBJECT.to_owned()),
        None => Err(NOT_JSON.to_owned()),
    }
}

fn unfenced(text: &str) -> Option<&str> {
    let Some(inner) = text.strip_prefix("```") else {
        return Some(text);
    };
    let inner = inner.strip_suffix("```")?;
    if inner.contains("```") {
        return None;
    }
    let is_label = |label: &str| {
        label
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '.'))
    };
    let body = match inner.split_once('\n') {
        Some((label, rest)) if is_label(label.trim()) => rest,
        _ => inner,
    };
    Some(body.trim())
}

fn call_arguments(text: &str) -> Option<&str> {
    let rest = text.strip_prefix(SYS_EXIT)?.trim_start();
    let rest = rest.strip_prefix('(')?;
    let rest = rest.trim_end();
    let rest = rest.strip_suffix(';').unwrap_or(rest).trim_end();
    rest.strip_suffix(')')
}

fn declares_outcome(arguments: &Value) -> bool {
    arguments
        .get(OUTCOME)
        .and_then(Value::as_str)
        .is_some_and(|outcome| {
            outcome.eq_ignore_ascii_case("done") || outcome.eq_ignore_ascii_case("failed")
        })
}

fn has_only_exit_fields(arguments: &Value) -> bool {
    arguments.as_object().is_some_and(|fields| {
        fields
            .keys()
            .all(|name| EXIT_FIELDS.contains(&name.as_str()))
    })
}

fn is_the_result(arguments: &Value, schema: &Schema) -> bool {
    let Schema::Record(record) = schema else {
        return false;
    };
    let fields = &record.fields;
    fields.iter().any(|field| field.name == OUTCOME)
        && arguments
            .as_object()
            .is_some_and(|written| written.len() == fields.len())
        && schema.accept(arguments).is_ok()
}

fn is_a_closing(arguments: &Value, schema: &Schema, closing: Closing) -> bool {
    declares_outcome(arguments)
        && (closing == Closing::Format
            || (has_only_exit_fields(arguments) && !is_the_result(arguments, schema)))
}

pub fn written_exit(text: &str, schema: &Schema, closing: Closing) -> Option<Result<Exit, String>> {
    let body = unfenced(text.trim())?;
    if let Some(arguments) = call_arguments(body) {
        return Some(strict_object(arguments).and_then(|arguments| read_exit(&arguments)));
    }
    if !(body.starts_with('{') && body.ends_with('}')) {
        return None;
    }
    match strict_object(body) {
        Err(problem) => Some(Err(problem)),
        Ok(arguments) if is_a_closing(&arguments, schema, closing) => Some(read_exit(&arguments)),
        Ok(_) => None,
    }
}

pub(crate) fn tries_to_close(text: &str, schema: &Schema, closing: Closing) -> bool {
    let tries = |arguments: &Value| {
        declares_outcome(arguments)
            && (closing == Closing::Format || !is_the_result(arguments, schema))
    };
    unfenced(text.trim()).is_some_and(|body| {
        call_arguments(body).is_some()
            || serde_json::from_str(body).is_ok_and(|value| tries(&value))
    })
}

pub fn read_exit(arguments: &Value) -> Result<Exit, String> {
    if !arguments.is_object() {
        return Err("the arguments of sys_exit must be an object".to_owned());
    }
    if arguments.get(MALFORMED).is_some() {
        return Err("the arguments of sys_exit are malformed JSON".to_owned());
    }
    let field = |name: &str| arguments.get(name).filter(|value| !value.is_null());
    let declared = match field(OUTCOME) {
        None => false,
        Some(Value::String(outcome)) if outcome.eq_ignore_ascii_case("done") => false,
        Some(Value::String(outcome)) if outcome.eq_ignore_ascii_case("failed") => true,
        Some(_) => return Err("`outcome` must be done or failed".to_owned()),
    };
    let coded = match field("code") {
        None => false,
        Some(code) => code
            .as_u64()
            .filter(|code| *code <= MAX_EXIT_CODE)
            .map(|code| code != 0)
            .ok_or_else(|| "`code` must be an integer between 0 and 255".to_owned())?,
    };
    let result = field("result").cloned().unwrap_or(Value::Null);
    let reason = [field("reason"), field("result")]
        .into_iter()
        .flatten()
        .map(Schema::render)
        .find(|reason| !reason.trim().is_empty())
        .unwrap_or_else(|| NO_REASON.to_owned());
    let failed = declared || coded;
    Ok(Exit {
        has_outcome: field("outcome").is_some(),
        failed,
        result,
        reason: if failed { reason } else { String::new() },
        despite: read_despite(field("despite"))?,
    })
}

fn read_despite(value: Option<&Value>) -> Result<Vec<String>, String> {
    let texts = match value {
        None => Some(Vec::new()),
        Some(Value::String(text)) => Some(vec![text.clone()]),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect(),
        Some(_) => None,
    };
    texts.ok_or_else(|| "`despite` must be a list of text".to_owned())
}

fn named_label<'a>(labels: &'a [String], name: &str) -> Option<&'a str> {
    let trimmed = name.trim_matches(|c: char| c == '`' || c.is_whitespace());
    let written_as =
        |form: fn(&str) -> String, name: &str| labels.iter().find(|label| form(label) == name);
    [name, trimmed]
        .into_iter()
        .find_map(|name| {
            written_as(str::to_owned, name)
                .or_else(|| written_as(escaped, name))
                .or_else(|| written_as(quoted, name))
        })
        .map(String::as_str)
}

pub fn unaccounted(labels: &[String], despite: &[String]) -> Vec<String> {
    let named: Vec<&str> = despite
        .iter()
        .filter_map(|name| named_label(labels, name))
        .collect();
    labels
        .iter()
        .filter(|label| !named.contains(&label.as_str()))
        .cloned()
        .collect()
}

pub fn judge(expects: &Expects, blocked: &[String], exit: &Exit) -> Ending {
    if exit.failed {
        return Ending::Failed(exit.reason.clone());
    }
    let silent = unaccounted(blocked, &exit.despite);
    if !silent.is_empty() {
        return Ending::Repair(Problem::Unaccounted(silent));
    }
    match value_of(expects, &exit.result) {
        Ok(text) => Ending::Done(text),
        Err(problem) => Ending::Repair(Problem::Invalid(problem)),
    }
}

fn value_of(expects: &Expects, result: &Value) -> Result<String, String> {
    if !expects.needs_value {
        return Ok(match result {
            Value::Null => String::new(),
            value => Schema::render(value),
        });
    }
    let blank = match result {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        _ => false,
    };
    if blank && expects.schema == Schema::Text {
        return Err("the result must be text and cannot be empty".to_owned());
    }
    expects
        .schema
        .accept(result)
        .map(|value| Schema::render(&value))
}
