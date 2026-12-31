use std::borrow::Cow;

use grusmi_abi::{
    Field, Range, Record, Schema, compare_numbers, exact_number, overflows_integer,
    valid_record_name, valid_variable,
};
use serde_json::Number;

use crate::CompileError;

const AS: &str = ", as ";
const PLURALS: [(&str, &str); 4] = [
    ("file names", "file name"),
    ("integers", "integer"),
    ("numbers", "number"),
    ("texts", "text"),
];

pub(crate) fn split_as(text: &str) -> (&str, Option<&str>) {
    match text.split_once(AS) {
        Some((head, kind)) => (head.trim_end(), Some(kind.trim())),
        None => (text, None),
    }
}

pub fn parse_type(number: u32, text: &str) -> Result<Schema, CompileError> {
    if without_article(text) == "image" {
        return Ok(Schema::Image);
    }
    parse(text).map_err(|message| CompileError::new(number, message))
}

fn parse(text: &str) -> Result<Schema, String> {
    if let Some(schema) = list_or_simple(text)? {
        return Ok(schema);
    }
    match record_parts(text) {
        Some((name, fields)) => record(name, fields),
        None => Err(not_a_type(text)),
    }
}

fn not_a_type(text: &str) -> String {
    format!(
        "{text:?} is not a type; `, as ` is reserved for types such as text, an integer from 1 to 5, yes or no, one of a or b, a file name, a list of text, or a bug with cause and severity from 1 to 5: reword the line if it is not one"
    )
}

pub(crate) fn without_article(text: &str) -> &str {
    text.strip_prefix("a ")
        .or_else(|| text.strip_prefix("an "))
        .unwrap_or(text)
}

fn list_or_simple(text: &str) -> Result<Option<Schema>, String> {
    let Some(items) = text.strip_prefix("a list of ") else {
        return simple(text);
    };
    match simple(&singular(items))? {
        Some(schema) => Ok(Some(Schema::List(Box::new(schema)))),
        None if record_parts(items).is_some() => Err("a list cannot contain an object".to_owned()),
        None => Err(not_a_type(text)),
    }
}

pub(crate) fn singular(items: &str) -> Cow<'_, str> {
    PLURALS
        .iter()
        .find_map(|(plural, singular)| {
            let rest = items.strip_prefix(plural)?;
            let is_whole = !rest.starts_with(char::is_alphanumeric);
            is_whole.then(|| Cow::from(format!("{singular}{rest}")))
        })
        .unwrap_or(Cow::Borrowed(items))
}

pub(crate) fn simple(text: &str) -> Result<Option<Schema>, String> {
    match text {
        "text" => return Ok(Some(Schema::Text)),
        "yes or no" => return Ok(Some(Schema::YesNo)),
        _ => {}
    }
    if let Some(words) = text.strip_prefix("one of ") {
        return options(words).map(|words| Some(Schema::OneOf(words)));
    }
    let bare = without_article(text);
    if bare == "file name" {
        return Ok(Some(Schema::FileName));
    }
    if let Some(rest) = bare.strip_prefix("integer")
        && let Some(range) = optional_range(rest)
    {
        return match range? {
            range if is_whole(&range)? => Ok(Some(Schema::Integer(range))),
            _ => Err("the bounds of an integer cannot have decimals".to_owned()),
        };
    }
    if let Some(rest) = bare.strip_prefix("number")
        && let Some(range) = optional_range(rest)
    {
        return range.map(|range| Some(Schema::Number(range)));
    }
    Ok(None)
}

pub(crate) fn options(text: &str) -> Result<Vec<String>, String> {
    let mut options: Vec<String> = Vec::new();
    for option in text.replace(" or ", ", ").split(", ") {
        let option = option.trim();
        if !valid_variable(option) {
            return Err(format!("invalid option: {option:?}"));
        }
        if options.iter().any(|other| other == option) {
            return Err(format!("the option {option} is repeated"));
        }
        options.push(option.to_owned());
    }
    if options.len() < 2 {
        return Err("a choice needs at least two options".to_owned());
    }
    Ok(options)
}

fn is_within(outer: &Range, inner: &Range) -> bool {
    let starts_inside = match (&outer.minimum, &inner.minimum) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(outer), Some(inner)) => compare_numbers(inner, outer).is_ge(),
    };
    let ends_inside = match (&outer.maximum, &inner.maximum) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(outer), Some(inner)) => compare_numbers(inner, outer).is_le(),
    };
    starts_inside && ends_inside
}

pub(crate) fn accepts(wanted: &Schema, given: &Schema) -> bool {
    match (wanted, given) {
        (Schema::Text, Schema::Text | Schema::OneOf(_) | Schema::FileName) => true,
        (Schema::OneOf(wanted), Schema::OneOf(given)) => {
            given.iter().all(|option| wanted.contains(option))
        }
        (Schema::Integer(wanted), Schema::Integer(given))
        | (Schema::Number(wanted), Schema::Number(given) | Schema::Integer(given)) => {
            is_within(wanted, given)
        }
        (Schema::List(wanted), Schema::List(given)) => accepts(wanted, given),
        (wanted, given) => wanted == given,
    }
}

fn optional_range(rest: &str) -> Option<Result<Range, String>> {
    if rest.is_empty() {
        return Some(Ok(Range::default()));
    }
    rest.strip_prefix(" from ").map(range)
}

fn range(text: &str) -> Result<Range, String> {
    let bounds = text
        .split_once(" to ")
        .and_then(|(minimum, maximum)| Some((literal(minimum)?, literal(maximum)?)));
    let Some((minimum, maximum)) = bounds else {
        return Err("a range must read from <number> to <number>".to_owned());
    };
    if compare_numbers(&minimum, &maximum).is_gt() {
        return Err(format!(
            "the range from {minimum} to {maximum} is backwards"
        ));
    }
    Ok(Range {
        minimum: Some(minimum),
        maximum: Some(maximum),
    })
}

pub(crate) fn literal(text: &str) -> Option<Number> {
    let plain = text
        .chars()
        .all(|c| c.is_ascii_digit() || c == '-' || c == '.');
    plain.then(|| exact_number(text)).flatten()
}

pub(crate) fn fits_an_integer(number: &Number) -> Result<(), String> {
    if overflows_integer(number) {
        return Err(format!(
            "{number} is out of reach: an integer must fit in 64 signed bits"
        ));
    }
    Ok(())
}

fn is_whole(range: &Range) -> Result<bool, String> {
    let bounds = [&range.minimum, &range.maximum].into_iter().flatten();
    for bound in bounds.clone() {
        fits_an_integer(bound)?;
    }
    Ok(bounds.into_iter().all(Number::is_i64))
}

fn record_parts(text: &str) -> Option<(&str, &str)> {
    let rest = text
        .strip_prefix("a ")
        .or_else(|| text.strip_prefix("an "))?;
    let (name, fields) = rest.split_once(" with ")?;
    (valid_record_name(name)).then_some((name, fields))
}

fn record(name: &str, text: &str) -> Result<Schema, String> {
    let mut fields: Vec<Field> = Vec::new();
    for part in split_fields(text)? {
        let field = field(part)?;
        if fields.iter().any(|other| other.name == field.name) {
            return Err(format!("the field {} is repeated", field.name));
        }
        fields.push(field);
    }
    Ok(Schema::Record(Record {
        name: name.to_owned(),
        fields,
    }))
}

fn split_fields(text: &str) -> Result<Vec<&str>, String> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut inside = false;
    let mut last = false;
    for (index, c) in text.char_indices() {
        match c {
            '(' if !inside => inside = true,
            ')' if inside => inside = false,
            '(' | ')' => return Err("the parentheses of the fields do not match".to_owned()),
            ' ' | ',' if !inside && index >= start => {
                let rest = &text[index..];
                let separator = if rest.starts_with(" and ") {
                    " and "
                } else if rest.starts_with(", ") {
                    ", "
                } else {
                    continue;
                };
                if last {
                    return Err(
                        "the fields must read <field>, <field> and <field>, with one `and` before the last"
                            .to_owned(),
                    );
                }
                last = separator == " and ";
                parts.push(&text[start..index]);
                start = index + separator.len();
            }
            _ => {}
        }
    }
    if inside {
        return Err("the parentheses of the fields do not match".to_owned());
    }
    parts.push(&text[start..]);
    Ok(parts)
}

fn field(text: &str) -> Result<Field, String> {
    let (name, kind) = match text.split_once(' ') {
        Some((name, kind)) => (name, Some(kind)),
        None => (text, None),
    };
    if !valid_variable(name) {
        return Err(format!("invalid field name: {name:?}"));
    }
    Ok(Field {
        name: name.to_owned(),
        schema: kind.map_or(Ok(Schema::Text), |kind| field_type(name, kind))?,
    })
}

fn field_type(name: &str, kind: &str) -> Result<Schema, String> {
    if let Some(bounds) = kind.strip_prefix("from ") {
        let range = range(bounds)?;
        return Ok(if is_whole(&range)? {
            Schema::Integer(range)
        } else {
            Schema::Number(range)
        });
    }
    let Some(inner) = kind
        .strip_prefix('(')
        .and_then(|inner| inner.strip_suffix(')'))
    else {
        return Err(format!(
            "the field {name} must read {name}, {name} from <number> to <number> or {name} (<type>)"
        ));
    };
    match list_or_simple(inner)? {
        Some(schema) => Ok(schema),
        None if record_parts(inner).is_some() => {
            Err(format!("the field {name} cannot contain an object"))
        }
        None => Err(not_a_type(inner)),
    }
}
