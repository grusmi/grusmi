use std::collections::BTreeMap;
use std::num::NonZeroU32;

use grusmi_abi::copies::changed_copies;
use grusmi_abi::exe::{Capability, Piece, compares_a_folder};
use grusmi_abi::flows::node_of;
use grusmi_abi::{Loop, Schema, Step};

use crate::CompileError;
use crate::body::Scope;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Copied {
    node: String,
    folder: Vec<Piece>,
}

impl Copied {
    pub(crate) fn new(op: &str, arguments: &BTreeMap<String, Vec<Piece>>) -> Copied {
        Copied {
            node: node_of(op).to_owned(),
            folder: arguments.get("path").cloned().unwrap_or_default(),
        }
    }

    fn literal(&self) -> Option<&str> {
        match self.folder.as_slice() {
            [Piece::Text(text)] => Some(text.trim_end_matches('/')),
            _ => None,
        }
    }

    fn may_be(&self, other: &Copied) -> bool {
        let folders = self.literal().zip(other.literal());
        self.node == other.node && folders.is_none_or(|(one, another)| one == another)
    }

    fn describe(&self) -> String {
        let folder: String = self
            .folder
            .iter()
            .map(|piece| match piece {
                Piece::Text(text) => text.clone(),
                Piece::Var(name) => format!("{{{name}}}"),
            })
            .collect();
        format!("{folder} of {}", self.node)
    }
}

pub(crate) fn check_same_folder(
    op: &str,
    arguments: &BTreeMap<String, Vec<Piece>>,
    scope: &Scope<'_>,
) -> Result<(), String> {
    if !compares_a_folder(op) {
        return Ok(());
    }
    let compared = Copied::new(op, arguments);
    let known = arguments.values().flatten().find_map(|piece| match piece {
        Piece::Var(name) => scope.folder_of(name).map(|from| (name, from)),
        Piece::Text(_) => None,
    });
    match known {
        Some((name, from)) if !from.may_be(&compared) => Err(format!(
            "{name} is a copy of {}, not of {}: compare it with the folder it comes from",
            from.describe(),
            compared.describe()
        )),
        _ => Ok(()),
    }
}

pub(crate) fn not_a_text(name: &str) -> String {
    format!(
        "{name} is a copy of a folder, not a text: give it to an agent with Agent using {name}, to a command that runs on a copy, or to Compare"
    )
}

pub(crate) fn refuse_copies(
    line: u32,
    names: &[String],
    scope: &Scope<'_>,
) -> Result<(), CompileError> {
    match names.iter().find(|name| scope.is_a_copy(name)) {
        Some(name) => Err(CompileError::new(line, not_a_text(name))),
        None => Ok(()),
    }
}

pub(crate) fn check_new_name(
    name: &str,
    schema: &Schema,
    known: Option<&Schema>,
) -> Result<(), String> {
    match (schema, known) {
        (_, Some(Schema::Resource)) => Err(format!(
            "{name} already names a copy of a folder: use another name"
        )),
        (Schema::Resource, Some(_)) => {
            Err(format!("{name} already exists: give the copy another name"))
        }
        _ => Ok(()),
    }
}

pub(crate) fn check_copies_of_items(
    body: &[Step],
    at_once: NonZeroU32,
) -> Result<(), CompileError> {
    if at_once == NonZeroU32::MIN {
        return Ok(());
    }
    for step in body {
        match step {
            Step::Act {
                line,
                schema: Schema::Resource,
                ..
            } => {
                return Err(CompileError::new(
                    *line,
                    "several items at once would make the same copy: remove up to from the loop",
                ));
            }
            Step::If {
                then, otherwise, ..
            } => {
                check_copies_of_items(then, at_once)?;
                check_copies_of_items(otherwise, at_once)?;
            }
            Step::ForEach(Loop { body, .. }) => check_copies_of_items(body, at_once)?,
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn check_items_copy(can: &[Capability], scope: &Scope<'_>) -> Result<(), String> {
    match changed_copies(can).find(|name| scope.is_locked(name)) {
        Some(name) => Err(format!(
            "{name} already exists outside the loop and an item cannot change it: copy the folder inside the loop"
        )),
        None => Ok(()),
    }
}
