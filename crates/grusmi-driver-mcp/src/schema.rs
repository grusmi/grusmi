use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::bridge::{ParameterKind, SurveyedParameter};
use serde_json::{Map, Value};

const DEEPEST_REFERENCE: usize = 16;
const MOST_OPTIONS: usize = 8;
const NESTED_OPTIONS: usize = 8;
const HEADER: &str = "x-mcp-header";
const LARGEST_SAFE_INTEGER: i64 = (1 << 53) - 1;
const HEADER_TYPES: [&str; 3] = ["string", "integer", "boolean"];
const REFERENCES: [&str; 2] = ["$ref", "$dynamicRef"];

type Kinds = BTreeSet<&'static str>;

const EVERY_KIND: [&str; 7] = [
    "string", "integer", "number", "boolean", "null", "array", "object",
];

fn kind_named(name: &str) -> Option<&'static str> {
    EVERY_KIND.into_iter().find(|kind| *kind == name)
}

fn kind_of(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(number) if number.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn kinds(schema: &Value, root: &Value, depth: usize) -> Kinds {
    if depth > DEEPEST_REFERENCE {
        return Kinds::new();
    }
    match schema.get("type") {
        Some(Value::String(name)) => return kind_named(name).into_iter().collect(),
        Some(Value::Array(names)) => {
            let names = names.iter().filter_map(Value::as_str);
            return names.filter_map(kind_named).collect();
        }
        _ => {}
    }
    if let Some(value) = schema.get("const") {
        return [kind_of(value)].into();
    }
    if let Some(Value::Array(values)) = schema.get("enum") {
        return values.iter().map(kind_of).collect();
    }
    for choice in ["anyOf", "oneOf"] {
        if let Some(Value::Array(options)) = schema.get(choice) {
            let options = options.iter().take(MOST_OPTIONS);
            return options
                .flat_map(|option| kinds(option, root, depth + NESTED_OPTIONS))
                .collect();
        }
    }
    let local = schema
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|reference| reference.strip_prefix('#'))
        .and_then(|pointer| root.pointer(pointer));
    local.map_or_else(Kinds::new, |schema| kinds(schema, root, depth + 1))
}

fn parameter_kind(kinds: &Kinds) -> ParameterKind {
    let order = [
        ("string", ParameterKind::Text),
        ("integer", ParameterKind::Integer),
        ("number", ParameterKind::Number),
        ("boolean", ParameterKind::YesOrNo),
        ("array", ParameterKind::List),
        ("object", ParameterKind::Object),
    ];
    let known = order.into_iter().find(|(name, _)| kinds.contains(name));
    known.map_or(ParameterKind::Unknown, |(_, kind)| kind)
}

fn properties(schema: &Value) -> Option<&Map<String, Value>> {
    schema.get("properties").and_then(Value::as_object)
}

pub(crate) fn required(schema: &Value) -> BTreeSet<&str> {
    let names = schema.get("required").and_then(Value::as_array);
    names
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

pub(crate) fn parameters(schema: &Value) -> Vec<SurveyedParameter> {
    let required = required(schema);
    let known = properties(schema).into_iter().flatten();
    let mut found: Vec<SurveyedParameter> = known
        .map(|(name, property)| SurveyedParameter {
            name: name.clone(),
            kind: parameter_kind(&kinds(property, schema, 0)),
            required: required.contains(name.as_str()),
        })
        .collect();
    let undescribed = required
        .iter()
        .filter(|name| properties(schema).is_none_or(|known| !known.contains_key(**name)));
    let undescribed: Vec<SurveyedParameter> = undescribed
        .map(|name| SurveyedParameter {
            name: (*name).to_owned(),
            kind: ParameterKind::Unknown,
            required: true,
        })
        .collect();
    found.extend(undescribed);
    found
}

fn as_json(text: &str, kinds: &Kinds) -> Option<Value> {
    let value: Value = serde_json::from_str(text).ok()?;
    let fits = kinds.is_empty()
        || kinds.contains(kind_of(&value))
        || (kind_of(&value) == "integer" && kinds.contains("number"));
    fits.then_some(value)
}

fn simple(text: &str, kinds: &Kinds) -> Option<Value> {
    if kinds.contains("integer")
        && let Ok(number) = text.trim().parse::<i64>()
    {
        return Some(Value::from(number));
    }
    if kinds.contains("number") {
        let value = serde_json::from_str::<Value>(text.trim()).ok();
        if let Some(number) = value.filter(Value::is_number) {
            return Some(number);
        }
    }
    if kinds.contains("boolean") {
        return text.trim().parse::<bool>().ok().map(Value::Bool);
    }
    None
}

pub(crate) fn typed(
    schema: &Value,
    name: &str,
    text: &str,
    is_fixed: bool,
) -> Result<Value, String> {
    let property = properties(schema).and_then(|known| known.get(name));
    let kinds = property.map_or_else(Kinds::new, |property| kinds(property, schema, 0));
    if kinds.contains("string") {
        return Ok(Value::String(text.to_owned()));
    }
    let kind = parameter_kind(&kinds);
    if is_fixed {
        let value = simple(text, &kinds).or_else(|| as_json(text, &kinds));
        return value
            .ok_or_else(|| format!("the node writes `{name}`, and it must be {}", kind.label()));
    }
    if !kind.can_be_filled() {
        return Err(format!(
            "`{name}` is {}, and a line can only fill text, numbers and true or false: write its value in the node",
            kind.label()
        ));
    }
    simple(text, &kinds).ok_or_else(|| format!("`{name}` must be {}", kind.label()))
}

fn has_a_far_reference(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, inner)| {
            let is_far = REFERENCES.contains(&key.as_str())
                && inner.as_str().is_some_and(|text| !text.starts_with('#'));
            is_far || has_a_far_reference(inner)
        }),
        Value::Array(items) => items.iter().any(has_a_far_reference),
        _ => false,
    }
}

fn is_a_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

fn count_headers(value: &Value) -> usize {
    match value {
        Value::Object(map) => {
            usize::from(map.get(HEADER).is_some_and(|name| !name.is_object()))
                + map.values().map(count_headers).sum::<usize>()
        }
        Value::Array(items) => items.iter().map(count_headers).sum(),
        _ => 0,
    }
}

fn collect_headers(
    schema: &Value,
    path: &[String],
    found: &mut BTreeMap<String, Vec<String>>,
) -> Result<(), String> {
    for (name, property) in properties(schema).into_iter().flatten() {
        let mut path = path.to_vec();
        path.push(name.clone());
        if let Some(header) = property.get(HEADER).filter(|header| !header.is_object()) {
            let kind = property.get("type").and_then(Value::as_str);
            let header = header
                .as_str()
                .filter(|header| is_a_token(header))
                .filter(|_| kind.is_some_and(|kind| HEADER_TYPES.contains(&kind)))
                .ok_or("it asks for a header that cannot be written")?;
            if found
                .insert(header.to_ascii_lowercase(), path.clone())
                .is_some()
            {
                return Err("it asks for the same header twice".to_owned());
            }
        }
        collect_headers(property, &path, found)?;
    }
    Ok(())
}

pub(crate) fn headers(schema: &Value) -> Result<BTreeMap<String, Vec<String>>, String> {
    let mut found = BTreeMap::new();
    collect_headers(schema, &[], &mut found)?;
    if found.len() != count_headers(schema) {
        return Err("it asks for a header where none can be written".to_owned());
    }
    Ok(found)
}

pub(crate) fn header_value(arguments: &Value, path: &[String]) -> Result<Option<String>, String> {
    let mut value = arguments;
    for name in path {
        match value.get(name) {
            Some(inner) => value = inner,
            None => return Ok(None),
        }
    }
    match value {
        Value::Null => Ok(None),
        Value::Bool(value) => Ok(Some(value.to_string())),
        Value::String(text) => Ok(Some(text.clone())),
        Value::Number(number) => number
            .as_i64()
            .filter(|number| number.abs() <= LARGEST_SAFE_INTEGER)
            .map(|number| Some(number.to_string()))
            .ok_or_else(|| "a number does not fit in the header the server asks for".to_owned()),
        _ => Err("a value does not fit in the header the server asks for".to_owned()),
    }
}

pub(crate) fn problem_of(input: &Value, output: Option<&Value>) -> Option<String> {
    if input.get("type").and_then(Value::as_str) != Some("object") {
        return Some("its arguments are not an object".to_owned());
    }
    if has_a_far_reference(input) || output.is_some_and(has_a_far_reference) {
        return Some("its schema points outside itself".to_owned());
    }
    headers(input).err()
}
