use grusmi_abi::Schema;

use crate::CompileError;
use crate::body::Scope;
use crate::phrases::Entry;

const BRINGERS: [&str; 2] = ["Read", "Fetch"];
const HOW_TO_READ: &str = "Read <path>, as an image, into <name>";

pub(crate) fn check_bringer(
    line: u32,
    schema: &Schema,
    entry: Option<&Entry>,
) -> Result<(), CompileError> {
    let brings =
        entry.is_some_and(|entry| entry.only_observes() && BRINGERS.contains(&entry.phrase.verb()));
    if *schema != Schema::Image || brings {
        return Ok(());
    }
    Err(CompileError::new(
        line,
        format!("only Read and Fetch can bring an image: write {HOW_TO_READ}"),
    ))
}

pub(crate) fn check_input(line: u32, name: &str, schema: &Schema) -> Result<(), CompileError> {
    if *schema != Schema::Image {
        return Ok(());
    }
    Err(CompileError::new(
        line,
        format!(
            "input {name} cannot be an image: take the name of the file and read it with {HOW_TO_READ}"
        ),
    ))
}

pub(crate) fn needs_a_look(name: &str) -> String {
    format!("{name} is an image: only a step that asks a model, Decide or an agent can look at it")
}

pub(crate) fn check_not_looked_at(
    line: u32,
    names: &[String],
    scope: &Scope<'_>,
) -> Result<(), CompileError> {
    let image = names
        .iter()
        .find(|name| scope.type_of(name) == Some(&Schema::Image));
    match image {
        Some(name) => Err(CompileError::new(line, needs_a_look(name))),
        None => Ok(()),
    }
}
