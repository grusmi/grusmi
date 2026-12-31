use std::io::{ErrorKind, Write};

use grusmi_abi::with_the_misleading;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::error::Failure;

pub const SCHEMA: u64 = 1;

pub(crate) fn written(result: std::io::Result<()>) -> Result<(), Failure> {
    match result {
        Err(error) if error.kind() != ErrorKind::BrokenPipe => {
            Err(Failure::daemon(format!("cannot write the output: {error}")))
        }
        _ => Ok(()),
    }
}

pub(crate) fn clean(text: &str) -> String {
    with_the_misleading(text)
        .map(|(c, is_misleading)| match c {
            '\n' | '\t' => c,
            _ if is_misleading => ' ',
            c => c,
        })
        .collect()
}

pub(crate) fn escaped(json: &str) -> String {
    let mut text = String::with_capacity(json.len());
    for (c, is_misleading) in with_the_misleading(json) {
        if is_misleading {
            text.extend(
                c.encode_utf16(&mut [0; 2])
                    .iter()
                    .map(|unit| format!("\\u{unit:04x}")),
            );
        } else {
            text.push(c);
        }
    }
    text
}

pub fn print_json(out: &mut impl Write, mut object: Map<String, Value>) -> Result<(), Failure> {
    object.insert("schema".to_owned(), json!(SCHEMA));
    let text = Value::Object(object).to_string();
    written(writeln!(out, "{}", escaped(&text)))
}

pub(crate) fn print_value(out: &mut impl Write, value: Value) -> Result<(), Failure> {
    print_json(out, object(value))
}

pub(crate) fn print_text(out: &mut impl Write, text: &str) -> Result<(), Failure> {
    written(writeln!(out, "{}", clean(text)))
}

pub(crate) fn print_result(
    out: &mut impl Write,
    text: &str,
    terminal: bool,
) -> Result<(), Failure> {
    if terminal {
        return print_text(out, text);
    }
    written(writeln!(out, "{text}"))
}

pub(crate) fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => Map::from_iter([("value".to_owned(), other)]),
    }
}

pub(crate) fn flat<T: Serialize>(value: &T) -> Result<Map<String, Value>, Failure> {
    serde_json::to_value(value)
        .map(object)
        .map_err(|error| Failure::daemon(format!("cannot encode the output: {error}")))
}
