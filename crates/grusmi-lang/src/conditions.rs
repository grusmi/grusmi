use grusmi_abi::Schema;
use grusmi_abi::exe::{Condition, Test};
use serde_json::Number;

use crate::CompileError;
use crate::body::Scope;
use crate::copies::not_a_text;
use crate::images::needs_a_look;
use crate::types::{fits_an_integer, literal};

const OR_MORE: &str = " or more";

pub(crate) fn parse_condition(
    line: u32,
    text: &str,
    scope: &Scope<'_>,
) -> Result<Condition, CompileError> {
    let Some((subject, wanted)) = text.split_once(" is ") else {
        return Err(CompileError::new(
            line,
            "If must read If <variable> is <value>:",
        ));
    };
    let (of, schema) = scope.resolve(line, "If", subject.trim())?;
    let test = parse_test(subject.trim(), schema, wanted.trim())
        .map_err(|message| CompileError::new(line, message))?;
    Ok(Condition { of, test })
}

fn parse_test(subject: &str, schema: &Schema, wanted: &str) -> Result<Test, String> {
    match schema {
        Schema::Text if numeric_test(wanted).is_some() => Err(format!(
            "{subject} is text and cannot be compared with a number; give it a type with `as`, such as an integer"
        )),
        Schema::Text | Schema::FileName => word(wanted),
        Schema::Image => Err(needs_a_look(subject)),
        Schema::Resource => Err(not_a_text(subject)),
        Schema::OneOf(options) => {
            let test = word(wanted)?;
            if options.iter().any(|option| option == wanted) {
                Ok(test)
            } else {
                Err(format!(
                    "{subject} is {}, never {wanted:?}",
                    schema.describe()
                ))
            }
        }
        Schema::YesNo => match wanted {
            "yes" => Ok(Test::Flag(true)),
            "no" => Ok(Test::Flag(false)),
            _ => Err(format!("{subject} can only be compared with yes or no")),
        },
        Schema::Number(_) | Schema::Integer(_) => {
            let test = numeric_test(wanted).ok_or_else(|| {
                format!("{subject} can only be compared with <number> or <number> or more")
            })?;
            if let (Schema::Integer(_), Test::Equal(number) | Test::AtLeast(number)) =
                (schema, &test)
            {
                fits_an_integer(number)?;
            }
            Ok(test)
        }
        Schema::List(_) => Err("a list cannot be compared".to_owned()),
        Schema::Record(_) => Err(format!(
            "{subject} is {}; compare one of its fields",
            schema.describe()
        )),
    }
}

fn word(wanted: &str) -> Result<Test, String> {
    if wanted.is_empty() || wanted.contains(char::is_whitespace) {
        return Err("If compares against a single word".to_owned());
    }
    Ok(Test::Word(wanted.to_owned()))
}

fn numeric_test(wanted: &str) -> Option<Test> {
    let build: fn(Number) -> Test = if wanted.ends_with(OR_MORE) {
        Test::AtLeast
    } else {
        Test::Equal
    };
    literal(wanted.strip_suffix(OR_MORE).unwrap_or(wanted)).map(build)
}
