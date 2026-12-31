use grusmi_abi::exe::valid_op;
use grusmi_abi::needs::{allow_line, needs};
use grusmi_abi::{Step, is_by_others, is_syscall};

use crate::CompileError;
use crate::header::keyword_rest;
use crate::lines::Line;
use crate::parts::valid_part_name;
use crate::phrases::Phrases;

const AN_AGENT: &str = "agent using ";
pub(crate) const ALLOW: &str = "Allow";
const TO: &str = " to ";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Allow {
    line: u32,
    pub(crate) part: String,
    pub(crate) permission: String,
}

fn is_a_permission(text: &str) -> bool {
    let first = text.split([' ', ',']).next().unwrap_or_default();
    is_syscall(first) || valid_op(first) || text.starts_with(AN_AGENT)
}

pub(crate) fn is_an_allow(text: &str) -> bool {
    keyword_rest(text, ALLOW)
        .and_then(|rest| rest.split_once(TO))
        .is_some_and(|(part, permission)| {
            is_by_others(part) && valid_part_name(part) && is_a_permission(permission.trim())
        })
}

pub(crate) fn allow_rest(line: &Line, has_parts_by_others: bool) -> Option<&str> {
    let rest = keyword_rest(&line.text, ALLOW)?;
    (has_parts_by_others || is_an_allow(&line.text)).then_some(rest)
}

pub(crate) fn refuse_allow(line: &Line, has_parts_by_others: bool) -> Result<(), CompileError> {
    match allow_rest(line, has_parts_by_others) {
        Some(_) => Err(CompileError::new(
            line.number,
            "Allow goes in the header, before the first step; to ask a model instead, start with another word",
        )),
        None => Ok(()),
    }
}

pub(crate) fn parse_allow(line: u32, rest: &str) -> Result<Allow, CompileError> {
    let refuse = |message: String| CompileError::new(line, message);
    let Some((part, permission)) = rest.split_once(TO) else {
        return Err(refuse(
            "an Allow must read Allow <author>/<part> to <permission>".to_owned(),
        ));
    };
    if !valid_part_name(part) {
        return Err(refuse(format!("`{part}` is not the name of a part")));
    }
    if !is_by_others(part) {
        return Err(refuse(format!(
            "{part} is yours and needs no Allow: remove the line"
        )));
    }
    Ok(Allow {
        line,
        part: part.to_owned(),
        permission: permission.trim().to_owned(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Asked {
    pub(crate) line: u32,
    pub(crate) allow: String,
}

pub(crate) fn asked_by(part: &str, body: &[Step], phrases: &Phrases) -> Vec<Asked> {
    if !is_by_others(part) {
        return Vec::new();
    }
    let needs = needs(body, &|op| phrases.spec(op)).into_iter();
    needs
        .map(|need| Asked {
            line: need.line,
            allow: allow_line(part, &need.permission),
        })
        .collect()
}

pub(crate) fn check_allows(allows: &[Allow], needs: &[Asked]) -> Result<(), CompileError> {
    let written: Vec<String> = allows
        .iter()
        .map(|allow| allow_line(&allow.part, &allow.permission))
        .collect();
    let missing: Vec<&Asked> = needs
        .iter()
        .filter(|need| !written.contains(&need.allow))
        .collect();
    if let Some(first) = missing.first() {
        let lines: Vec<&str> = missing.iter().map(|need| need.allow.as_str()).collect();
        return Err(CompileError::new(
            first.line,
            format!(
                "a part by others does only what the header of the program allows; add:\n{}",
                lines.join("\n")
            ),
        ));
    }
    for (index, (allow, text)) in allows.iter().zip(&written).enumerate() {
        let refuse = |message: String| Err(CompileError::new(allow.line, message));
        if written[..index].contains(text) {
            return refuse(format!("this program already has {text}"));
        }
        if !needs.iter().any(|need| need.allow == *text) {
            return refuse(format!(
                "nothing in this program uses {text}: remove the line"
            ));
        }
    }
    Ok(())
}
