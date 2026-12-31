use std::cmp::Ordering;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value, json};

use crate::ImageRef;
use crate::json::{Parsed, containers, parse};
use crate::number::{canonical_number, compare_numbers, is_integer};

const VOWELS: [char; 5] = ['a', 'e', 'i', 'o', 'u'];
const FENCE: &str = "```";
const JSON_TAG: &str = "json";
const SEARCH_LIMIT: usize = 1024 * 1024;
const TYPE_WORDS: [&str; 6] = ["text", "number", "integer", "yes", "one", "list"];
const FEWEST_OPTIONS: usize = 2;
const WHOLE: &str = "the result";
const FILE_NAME_TITLE: &str = "file_name";
const IMAGE_TITLE: &str = "image";
const RESOURCE_TITLE: &str = "resource";
const LONGEST_FILE_NAME: usize = 255;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Value", into = "Value")]
pub enum Schema {
    Text,
    Number(Range),
    Integer(Range),
    YesNo,
    OneOf(Vec<String>),
    FileName,
    Image,
    Resource,
    List(Box<Schema>),
    Record(Record),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Range {
    pub minimum: Option<Number>,
    pub maximum: Option<Number>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub name: String,
    pub fields: Vec<Field>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub schema: Schema,
}

pub fn valid_variable(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

pub fn valid_record_name(name: &str) -> bool {
    valid_variable(name) && !TYPE_WORDS.contains(&name)
}

pub fn valid_file_name(name: &str) -> bool {
    (1..=LONGEST_FILE_NAME).contains(&name.len())
        && name.trim() == name
        && !matches!(name, "." | "..")
        && !name
            .chars()
            .any(|c| matches!(c, '/' | '\\') || c.is_control())
}

pub fn normalize_word(text: &str) -> String {
    let text = text.trim();
    let unended = text.strip_suffix('.').unwrap_or(text);
    let unquoted = unended
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'));
    let word = match unquoted {
        Some(inner) if unended.len() == text.len() => inner.strip_suffix('.').unwrap_or(inner),
        Some(inner) => inner,
        None => unended,
    };
    word.to_lowercase()
}

pub fn join_with(items: &[String], last: &str) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [head @ .., tail] => format!("{} {last} {tail}", head.join(", ")),
    }
}

fn fenced_blocks(text: &str) -> [Vec<&str>; 2] {
    let mut blocks = [Vec::new(), Vec::new()];
    let mut pieces = text.split(FENCE).skip(1);
    while let (Some(block), Some(_)) = (pieces.next(), pieces.next()) {
        let (tag, content) = match block.split_once('\n') {
            Some((tag, rest)) if tag.trim().chars().all(char::is_alphanumeric) => {
                (tag.trim(), rest)
            }
            _ => ("", block),
        };
        let other = usize::from(!tag.eq_ignore_ascii_case(JSON_TAG));
        blocks[other].push(content);
    }
    blocks
}

fn canonical(value: Value) -> Value {
    match value {
        Value::Number(number) => Value::Number(canonical_number(&number)),
        Value::Array(values) => values.into_iter().map(canonical).collect(),
        Value::Object(object) => object
            .into_iter()
            .map(|(name, value)| (name, canonical(value)))
            .collect::<Map<String, Value>>()
            .into(),
        other => other,
    }
}

pub fn canonical_json(json: &str) -> Option<Value> {
    parse(json)
        .filter(|parsed| !parsed.repeated)
        .map(|parsed| canonical(parsed.value))
}

pub fn text_reads_as(text: &str, known: &Value) -> bool {
    match known {
        Value::String(known) => text == known,
        Value::Bool(_) => Schema::YesNo.read(text).as_ref() == Ok(known),
        _ => text.trim() == text && canonical_json(text).as_ref() == Some(known),
    }
}

impl Range {
    fn contains(&self, number: &Number) -> bool {
        self.minimum
            .as_ref()
            .is_none_or(|minimum| compare_numbers(number, minimum) != Ordering::Less)
            && self
                .maximum
                .as_ref()
                .is_none_or(|maximum| compare_numbers(number, maximum) != Ordering::Greater)
    }

    fn describe(&self) -> String {
        match (&self.minimum, &self.maximum) {
            (Some(minimum), Some(maximum)) => format!(" from {minimum} to {maximum}"),
            (Some(minimum), None) => format!(" of {minimum} or more"),
            (None, Some(maximum)) => format!(" of {maximum} or less"),
            (None, None) => String::new(),
        }
    }

    fn into_json(self, kind: &str) -> Value {
        let mut object = Map::new();
        object.insert("type".to_owned(), Value::from(kind));
        if let Some(minimum) = self.minimum {
            object.insert("minimum".to_owned(), Value::Number(minimum));
        }
        if let Some(maximum) = self.maximum {
            object.insert("maximum".to_owned(), Value::Number(maximum));
        }
        Value::Object(object)
    }
}

impl Schema {
    pub fn describe(&self) -> String {
        match self {
            Schema::Text | Schema::YesNo | Schema::OneOf(_) => self.noun(),
            Schema::Integer(_) | Schema::Image | Schema::Record(_) => format!("an {}", self.noun()),
            Schema::Number(_) | Schema::FileName | Schema::Resource | Schema::List(_) => {
                format!("a {}", self.noun())
            }
        }
    }

    pub fn written(&self) -> String {
        match self {
            Schema::Record(record) => {
                let article = if record.name.starts_with(VOWELS) {
                    "an"
                } else {
                    "a"
                };
                format!("{article} {}", record.written())
            }
            Schema::List(items) => format!("a list of {}", items.written_as_an_item()),
            schema => schema.describe(),
        }
    }

    fn written_as_an_item(&self) -> String {
        match self {
            Schema::Record(record) => record.written(),
            Schema::List(items) => format!("list of {}", items.written_as_an_item()),
            schema => schema.noun(),
        }
    }

    fn noun(&self) -> String {
        match self {
            Schema::Text => "text".to_owned(),
            Schema::Number(range) => format!("number{}", range.describe()),
            Schema::Integer(range) => format!("integer{}", range.describe()),
            Schema::YesNo => "yes or no".to_owned(),
            Schema::FileName => "file name".to_owned(),
            Schema::Image => "image".to_owned(),
            Schema::Resource => "copy of a folder".to_owned(),
            Schema::OneOf(options) => format!("one of {}", join_with(options, "or")),
            Schema::List(items) => format!("list of {}", items.noun()),
            Schema::Record(record) => {
                let fields: Vec<String> = record
                    .fields
                    .iter()
                    .map(|field| format!("{} ({})", field.name, field.schema.noun()))
                    .collect();
                format!("object with {}", join_with(&fields, "and"))
            }
        }
    }

    pub fn render(value: &Value) -> String {
        match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        }
    }

    pub fn read(&self, text: &str) -> Result<Value, String> {
        self.read_as(WHOLE, text)
    }

    pub fn read_result(&self, text: &str) -> Result<Value, String> {
        self.read_with(WHOLE, text, OF_AN_ACTION)
    }

    pub fn read_reply(&self, text: &str) -> Result<Value, String> {
        self.read_result(text)
            .or_else(|_| self.convert_text(WHOLE, text, OF_AN_ACTION))
    }

    pub(crate) fn read_as(&self, place: &str, text: &str) -> Result<Value, String> {
        self.read_with(place, text, STRICT)
    }

    fn read_with(&self, place: &str, text: &str, reading: Reading) -> Result<Value, String> {
        match self {
            Schema::Text
            | Schema::OneOf(_)
            | Schema::FileName
            | Schema::Image
            | Schema::Resource => self.take(place, &Value::from(text), reading),
            Schema::YesNo if text == "yes" => Ok(Value::Bool(true)),
            Schema::YesNo if text == "no" => Ok(Value::Bool(false)),
            _ if text.trim() != text => Err(self.expected(place)),
            _ => self.parse(place, text, reading),
        }
    }

    pub fn check(&self, value: &Value) -> Result<Value, String> {
        self.take(WHOLE, value, STRICT)
    }

    pub fn accept(&self, value: &Value) -> Result<Value, String> {
        self.take(WHOLE, value, TOLERANT)
    }

    fn expected(&self, place: &str) -> String {
        format!("{place} must be {}", self.describe())
    }

    pub(crate) fn check_json(&self, place: &str, json: &str) -> Result<Value, String> {
        let parsed = parse(json).ok_or_else(|| format!("{place} is not valid JSON"))?;
        self.take_parsed(place, &parsed, STRICT)
    }

    fn parse(&self, place: &str, text: &str, reading: Reading) -> Result<Value, String> {
        let parsed = parse(text).ok_or_else(|| self.expected(place))?;
        self.take_parsed(place, &parsed, reading)
    }

    fn take_parsed(&self, place: &str, parsed: &Parsed, reading: Reading) -> Result<Value, String> {
        if parsed.repeated {
            return Err(format!("{place} repeats a field"));
        }
        self.take(place, &parsed.value, reading.of_text())
    }

    fn take(&self, place: &str, value: &Value, reading: Reading) -> Result<Value, String> {
        match (self, value) {
            (Schema::Text, Value::String(_)) | (Schema::YesNo, Value::Bool(_)) => Ok(value.clone()),
            (Schema::Text, Value::Number(_) | Value::Bool(_)) if reading.scalars_as_text => {
                Ok(Value::from(Schema::render(value)))
            }
            (Schema::OneOf(options), Value::String(text)) if options.contains(text) => {
                Ok(value.clone())
            }
            (Schema::FileName, Value::String(text)) if valid_file_name(text) => Ok(value.clone()),
            (Schema::Image, Value::String(text)) if text.parse::<ImageRef>().is_ok() => {
                Ok(value.clone())
            }
            (Schema::Resource, Value::String(text)) if valid_variable(text) => Ok(value.clone()),
            (Schema::Number(range), Value::Number(number)) if range.contains(number) => {
                Ok(Value::Number(canonical_number(number)))
            }
            (Schema::Integer(range), Value::Number(number))
                if is_integer(number, reading.from_text) && range.contains(number) =>
            {
                Ok(Value::Number(canonical_number(number)))
            }
            (Schema::List(items), Value::Array(values)) => values
                .iter()
                .map(|value| {
                    items
                        .take("", value, reading)
                        .map_err(|_| self.expected(place))
                })
                .collect(),
            (Schema::Record(record), Value::Object(object)) => {
                let fields = record.read_fields(object, reading)?;
                if !reading.drops_extra_fields && object.len() > record.fields.len() {
                    return Err(format!("{place} has a field that is not declared"));
                }
                Ok(fields)
            }
            (_, Value::String(text)) if reading.tolerant => self.rescue(place, text, reading),
            _ => Err(self.expected(place)),
        }
    }

    fn rescue(&self, place: &str, text: &str, reading: Reading) -> Result<Value, String> {
        let direct = self.convert_text(place, text, reading);
        if direct.is_ok() || text.len() > SEARCH_LIMIT {
            return direct;
        }
        let reading = Reading {
            scalars_as_text: false,
            ..reading
        };
        let [fenced_json, fenced] = fenced_blocks(text);
        let embedded = match self {
            Schema::Record(_) | Schema::List(_) => containers(text),
            _ => Vec::new(),
        };
        let candidates = [fenced_json, fenced, embedded];
        let candidates = candidates.iter().flat_map(|group| group.iter().rev());
        for candidate in candidates.clone() {
            if let Ok(value) = self.convert_text(place, candidate, reading) {
                return Ok(value);
            }
        }
        let mut closest = None;
        for candidate in candidates {
            if let Some(score) = self.closeness(candidate, reading)
                && closest.is_none_or(|(best, _)| score > best)
            {
                closest = Some((score, *candidate));
            }
        }
        match closest {
            Some((_, candidate)) => self.convert_text(place, candidate, reading),
            None => direct,
        }
    }

    fn closeness(&self, text: &str, reading: Reading) -> Option<usize> {
        let value = parse(text)?.value;
        match (self, &value) {
            (Schema::Record(record), Value::Object(object)) => Some(
                record
                    .fields
                    .iter()
                    .filter(|field| field.read_from(object, reading.of_text()).is_ok())
                    .count(),
            ),
            (Schema::List(_), Value::Array(_)) => Some(0),
            _ => None,
        }
    }

    fn convert_text(&self, place: &str, text: &str, reading: Reading) -> Result<Value, String> {
        let trimmed = text.trim();
        match self {
            Schema::Text => Ok(Value::from(text)),
            Schema::YesNo => match normalize_word(trimmed).as_str() {
                "yes" | "true" => Ok(Value::Bool(true)),
                "no" | "false" => Ok(Value::Bool(false)),
                _ => Err(self.expected(place)),
            },
            Schema::OneOf(options) => {
                let normalized = normalize_word(trimmed);
                options
                    .iter()
                    .find(|option| option.to_lowercase() == normalized)
                    .map(|option| Value::from(option.as_str()))
                    .ok_or_else(|| self.expected(place))
            }
            Schema::FileName if valid_file_name(trimmed) => Ok(Value::from(trimmed)),
            Schema::FileName | Schema::Image | Schema::Resource => Err(self.expected(place)),
            _ if trimmed.starts_with('"') => Err(self.expected(place)),
            _ => self.parse(place, trimmed, reading),
        }
    }
}

#[derive(Clone, Copy)]
struct Reading {
    tolerant: bool,
    drops_extra_fields: bool,
    from_text: bool,
    scalars_as_text: bool,
}

const STRICT: Reading = Reading {
    tolerant: false,
    drops_extra_fields: false,
    from_text: false,
    scalars_as_text: false,
};

const OF_AN_ACTION: Reading = Reading {
    drops_extra_fields: true,
    ..STRICT
};

const TOLERANT: Reading = Reading {
    tolerant: true,
    drops_extra_fields: true,
    from_text: false,
    scalars_as_text: true,
};

impl Reading {
    fn of_text(self) -> Reading {
        Reading {
            from_text: true,
            ..self
        }
    }
}

impl Field {
    fn find<'a>(
        &self,
        object: &'a Map<String, Value>,
        reading: Reading,
    ) -> Result<&'a Value, String> {
        if let Some(value) = object.get(&self.name) {
            return Ok(value);
        }
        let mut found = object
            .iter()
            .filter(|(name, _)| reading.tolerant && name.eq_ignore_ascii_case(&self.name))
            .map(|(_, value)| value);
        match (found.next(), found.next()) {
            (Some(value), None) => Ok(value),
            (Some(_), Some(_)) => Err(format!("`{}` is written more than once", self.name)),
            _ => Err(format!("`{}` is missing", self.name)),
        }
    }

    fn read_from(&self, object: &Map<String, Value>, reading: Reading) -> Result<Value, String> {
        let value = self.find(object, reading)?;
        self.schema
            .take(&format!("`{}`", self.name), value, reading)
    }
}

impl Record {
    fn written(&self) -> String {
        let fields: Vec<String> = self
            .fields
            .iter()
            .map(|field| format!("{} ({})", field.name, field.schema.written_as_an_item()))
            .collect();
        format!("{} with {}", self.name, join_with(&fields, "and"))
    }

    fn read_fields(&self, object: &Map<String, Value>, reading: Reading) -> Result<Value, String> {
        self.fields
            .iter()
            .map(|field| Ok((field.name.clone(), field.read_from(object, reading)?)))
            .collect::<Result<Map<String, Value>, String>>()
            .map(Value::Object)
    }
}

impl From<Schema> for Value {
    fn from(schema: Schema) -> Value {
        match schema {
            Schema::Text => json!({ "type": "string" }),
            Schema::Number(range) => range.into_json("number"),
            Schema::Integer(range) => range.into_json("integer"),
            Schema::YesNo => json!({ "type": "boolean" }),
            Schema::OneOf(options) => json!({ "type": "string", "enum": options }),
            Schema::FileName => json!({ "type": "string", "title": FILE_NAME_TITLE }),
            Schema::Image => json!({ "type": "string", "title": IMAGE_TITLE }),
            Schema::Resource => json!({ "type": "string", "title": RESOURCE_TITLE }),
            Schema::List(items) => json!({ "type": "array", "items": Value::from(*items) }),
            Schema::Record(record) => {
                let required: Vec<&str> = record
                    .fields
                    .iter()
                    .map(|field| field.name.as_str())
                    .collect();
                let required = json!(required);
                let properties: Map<String, Value> = record
                    .fields
                    .into_iter()
                    .map(|field| (field.name, Value::from(field.schema)))
                    .collect();
                json!({
                    "type": "object",
                    "title": record.name,
                    "properties": properties,
                    "required": required,
                    "additionalProperties": false,
                })
            }
        }
    }
}

struct Keywords(Map<String, Value>);

impl Keywords {
    fn take(&mut self, name: &str) -> Option<Value> {
        self.0.remove(name)
    }

    fn need(&mut self, name: &str) -> Result<Value, String> {
        self.take(name)
            .ok_or_else(|| format!("the schema needs `{name}`"))
    }

    fn text(&mut self, name: &str) -> Result<String, String> {
        match self.need(name)? {
            Value::String(text) => Ok(text),
            _ => Err(format!("`{name}` must be text in a schema")),
        }
    }

    fn names(&mut self, name: &str) -> Result<Vec<String>, String> {
        let names: Vec<String> = serde_json::from_value(self.need(name)?)
            .map_err(|_| format!("`{name}` must be a list of text in a schema"))?;
        if !names.iter().all(|name| valid_variable(name)) {
            return Err(format!(
                "`{name}` must list lowercase names without spaces in a schema"
            ));
        }
        let repeated = names
            .iter()
            .enumerate()
            .any(|(index, name)| names[..index].contains(name));
        if names.is_empty() || repeated {
            return Err(format!("`{name}` must list different values in a schema"));
        }
        Ok(names)
    }

    fn options(&mut self) -> Result<Vec<String>, String> {
        let options = self.names("enum")?;
        if options.len() < FEWEST_OPTIONS {
            return Err("`enum` needs at least two options in a schema".to_owned());
        }
        Ok(options)
    }

    fn bound(&mut self, name: &str) -> Result<Option<Number>, String> {
        match self.take(name) {
            None => Ok(None),
            Some(Value::Number(number)) => Ok(Some(number)),
            Some(_) => Err(format!("`{name}` must be a number in a schema")),
        }
    }

    fn range(&mut self) -> Result<Range, String> {
        let range = Range {
            minimum: self.bound("minimum")?,
            maximum: self.bound("maximum")?,
        };
        match (&range.minimum, &range.maximum) {
            (Some(minimum), Some(maximum))
                if compare_numbers(minimum, maximum) == Ordering::Greater =>
            {
                Err("`minimum` is above `maximum` in a schema".to_owned())
            }
            (Some(_), None) | (None, Some(_)) => {
                Err("a schema needs both `minimum` and `maximum`, or neither".to_owned())
            }
            _ => Ok(range),
        }
    }

    fn record(&mut self) -> Result<Record, String> {
        let name = self.text("title")?;
        if !valid_record_name(&name) {
            return Err("`title` must be a lowercase name without spaces in a schema".to_owned());
        }
        let Value::Object(mut properties) = self.need("properties")? else {
            return Err("`properties` must be an object in a schema".to_owned());
        };
        let fields = self
            .names("required")?
            .into_iter()
            .map(|name| {
                let schema = properties
                    .remove(&name)
                    .ok_or_else(|| format!("the required field `{name}` has no type"))?;
                let schema = Schema::try_from(schema)?;
                if matches!(schema, Schema::Record(_)) {
                    return Err("a field of a schema cannot be an object".to_owned());
                }
                if matches!(schema, Schema::Image | Schema::Resource) {
                    return Err(format!(
                        "a field of a schema cannot be {}",
                        schema.describe()
                    ));
                }
                Ok(Field { name, schema })
            })
            .collect::<Result<Vec<Field>, String>>()?;
        if !properties.is_empty() {
            return Err("every field must be required in a schema".to_owned());
        }
        if self.need("additionalProperties")? != Value::Bool(false) {
            return Err("`additionalProperties` must be false in a schema".to_owned());
        }
        Ok(Record { name, fields })
    }
}

impl TryFrom<Value> for Schema {
    type Error = String;

    fn try_from(value: Value) -> Result<Schema, String> {
        let Value::Object(object) = value else {
            return Err("a schema must be an object".to_owned());
        };
        let mut keywords = Keywords(object);
        let kind = keywords.text("type")?;
        let schema = match kind.as_str() {
            "string" if keywords.0.contains_key("enum") => Schema::OneOf(keywords.options()?),
            "string" if keywords.0.contains_key("title") => {
                match keywords.text("title")?.as_str() {
                    FILE_NAME_TITLE => Schema::FileName,
                    IMAGE_TITLE => Schema::Image,
                    RESOURCE_TITLE => Schema::Resource,
                    other => return Err(format!("the text title `{other}` is not supported")),
                }
            }
            "string" => Schema::Text,
            "number" => Schema::Number(keywords.range()?),
            "integer" => {
                let range = keywords.range()?;
                let whole = [&range.minimum, &range.maximum]
                    .into_iter()
                    .flatten()
                    .all(Number::is_i64);
                if !whole {
                    return Err(
                        "the bounds of an integer must be signed 64-bit integers".to_owned()
                    );
                }
                Schema::Integer(range)
            }
            "boolean" => Schema::YesNo,
            "array" => match Schema::try_from(keywords.need("items")?)? {
                Schema::Image | Schema::Resource | Schema::List(_) | Schema::Record(_) => {
                    return Err("a list of a schema can only hold simple values".to_owned());
                }
                items => Schema::List(Box::new(items)),
            },
            "object" => Schema::Record(keywords.record()?),
            other => return Err(format!("the schema type `{other}` is not supported")),
        };
        match keywords.0.keys().next() {
            Some(extra) => Err(format!("the schema keyword `{extra}` is not supported")),
            None => Ok(schema),
        }
    }
}
