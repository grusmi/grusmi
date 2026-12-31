use std::num::NonZeroU32;

use grusmi_abi::command::command_of;
use grusmi_abi::device::OpClass;
use grusmi_abi::exe::{Capability, Piece, Scope as Reach};
use grusmi_abi::{Collect, Loop, MAX_AT_ONCE, Over, PART, Schema, Step, is_syscall};

use crate::CompileError;
use crate::body::{Returns, Scope, nested_block, parse_block};
use crate::copies::check_copies_of_items;
use crate::header::keyword_rest;
use crate::lines::Line;
use crate::phrases::{PATH, Phrases, URL};
use crate::quota::quota_of;

pub(crate) const FOR_EACH: &str = "For each";
const UP_TO: &str = ", up to ";
const AT_ONCE: &str = "at once";
const MESSAGES: [&str; 2] = ["message", "messages"];
const COLLECTING: &str = ", collecting ";
const INTO: &str = " into ";
const SHAPE: &str = "a loop must read For each <name> in {<list>}: or For each part of {<text>}:, with , up to <n> at once, up to <n> messages and , collecting <variable> into <name> before the colon; to ask a model instead, start with another word";

struct Header<'l> {
    each: &'l str,
    over: Over,
    limits: Limits,
    collecting: Option<(&'l str, &'l str)>,
}

#[derive(Default)]
struct Limits {
    at_once: Option<NonZeroU32>,
    messages: Option<NonZeroU32>,
}

pub(crate) fn loop_rest(line: &Line) -> Option<&str> {
    let rest = keyword_rest(&line.text, FOR_EACH);
    rest.or_else(|| {
        line.text
            .strip_prefix(FOR_EACH)?
            .starts_with(':')
            .then_some("")
    })
}

pub(crate) fn refuse_inside(line: &Line, word: &str) -> CompileError {
    CompileError::new(line.number, format!("{word} cannot go inside a loop"))
}

pub(crate) fn parse_loop(
    lines: &[Line],
    rest: &str,
    scope: &mut Scope<'_>,
) -> Result<(Step, usize), CompileError> {
    let opener = &lines[0];
    let refuse = |message: String| CompileError::new(opener.number, message);
    if !opener.text.ends_with(':') {
        return Err(refuse(
            "For each must end with a colon, and its lines go below with more indentation"
                .to_owned(),
        ));
    }
    let header = read_header(rest.trim_end_matches(':')).map_err(refuse)?;
    let known = scope.read(opener.number, &format!("{{{}}}", header.over.name()))?;
    let schema = known
        .first()
        .and_then(|name| scope.type_of(name))
        .ok_or_else(|| SHAPE.to_owned())
        .and_then(|schema| item_type(&header, schema))
        .map_err(refuse)?;
    let mut inside = scope.repeated();
    if scope.type_of(header.each).is_some() {
        return Err(refuse(format!(
            "{} already exists here: give the items another name",
            header.each
        )));
    }
    inside.bind(opener.number, header.each, schema.clone())?;
    inside.lock();
    let block = nested_block(lines)?;
    let body = parse_block(
        block,
        opener.depth + 1,
        &mut inside,
        &mut Returns::default(),
    )?;
    let collect = header
        .collecting
        .map(|(var, into)| collected(var, into, scope, &inside))
        .transpose()
        .map_err(refuse)?;
    if let Some(Collect { into, schema, .. }) = &collect {
        scope.bind(opener.number, into, schema.clone())?;
    }
    let Limits { at_once, messages } = header.limits;
    let at_once = at_once.unwrap_or(NonZeroU32::MIN);
    check_effects(&body, header.each, at_once, scope.phrases())?;
    check_copies_of_items(&body, at_once)?;
    let mut repeated = Loop {
        line: opener.number,
        each: header.each.to_owned(),
        over: header.over,
        schema,
        at_once,
        messages: None,
        collect,
        body,
    };
    repeated.messages = quota_of(&repeated, messages, scope.phrases()).map_err(refuse)?;
    Ok((Step::ForEach(repeated), 1 + block.len()))
}

fn read_header(text: &str) -> Result<Header<'_>, String> {
    let shape = || SHAPE.to_owned();
    let (text, collecting) = match text.split_once(COLLECTING) {
        Some((text, tail)) => (text, Some(tail.split_once(INTO).ok_or_else(shape)?)),
        None => (text, None),
    };
    if collecting.is_some_and(|(var, into)| !is_word(var) || !is_word(into)) {
        return Err(shape());
    }
    let mut written = text.split(UP_TO);
    let text = written.next().unwrap_or_default();
    let limits = read_limits(written)?;
    let (each, source) = text.split_once(' ').ok_or_else(shape)?;
    let over = if let Some(name) = source.strip_prefix("in ") {
        Over::Items(braced(name).ok_or_else(shape)?)
    } else if let Some(name) = source.strip_prefix("of ") {
        Over::Parts(braced(name).ok_or_else(shape)?)
    } else {
        return Err(shape());
    };
    Ok(Header {
        each,
        over,
        limits,
        collecting,
    })
}

fn is_word(text: &str) -> bool {
    !text.is_empty() && !text.contains([' ', ','])
}

fn braced(text: &str) -> Option<String> {
    let name = text.strip_prefix('{')?.strip_suffix('}')?;
    grusmi_abi::valid_variable(name).then(|| name.to_owned())
}

fn read_limits<'l>(written: impl Iterator<Item = &'l str>) -> Result<Limits, String> {
    let mut limits = Limits::default();
    for clause in written {
        let (count, unit) = clause
            .split_once(' ')
            .filter(|_| clause != AT_ONCE)
            .unwrap_or(("", clause));
        let (limit, read) = if unit == AT_ONCE {
            (&mut limits.at_once, read_at_once(count)?)
        } else if MESSAGES.contains(&unit) {
            (&mut limits.messages, read_messages(count)?)
        } else {
            return Err(SHAPE.to_owned());
        };
        if limit.replace(read).is_some() {
            return Err(format!("up to <n> {unit} is written twice"));
        }
    }
    Ok(limits)
}

fn plain_number(text: &str) -> Option<NonZeroU32> {
    let is_plain = text.chars().all(|c| c.is_ascii_digit());
    text.parse().ok().filter(|_| is_plain)
}

fn read_at_once(text: &str) -> Result<NonZeroU32, String> {
    plain_number(text)
        .filter(|limit| limit.get() <= MAX_AT_ONCE)
        .ok_or_else(|| {
            format!(
                "`{text}` items at once is not possible: write a number from 1 to {MAX_AT_ONCE}"
            )
        })
}

fn read_messages(text: &str) -> Result<NonZeroU32, String> {
    plain_number(text)
        .ok_or_else(|| format!("`{text}` messages is not possible: write a number from 1"))
}

fn item_type(header: &Header<'_>, schema: &Schema) -> Result<Schema, String> {
    let name = header.over.name();
    let kind = schema.describe();
    match (&header.over, schema) {
        (Over::Items(_), Schema::List(items)) => Ok((**items).clone()),
        (Over::Parts(_), Schema::Text) if header.each == PART => Ok(Schema::Text),
        (Over::Parts(_), Schema::Text) => Err(format!(
            "a text only has parts: write {FOR_EACH} {PART} of {{{name}}}"
        )),
        (Over::Items(_), Schema::Text) => Err(format!(
            "{name} is {kind} and has no items: write {FOR_EACH} {PART} of {{{name}}}"
        )),
        (Over::Parts(_), Schema::List(_)) => Err(format!(
            "{name} is {kind} and has no parts: write {FOR_EACH} <name> in {{{name}}}"
        )),
        _ => Err(format!(
            "{name} is {kind}: {FOR_EACH} goes through a list or through the parts of a text"
        )),
    }
}

fn collected(
    var: &str,
    into: &str,
    outside: &Scope<'_>,
    inside: &Scope<'_>,
) -> Result<Collect, String> {
    let created = inside
        .type_of(var)
        .filter(|_| !inside.is_locked(var) && outside.type_of(var).is_none());
    let Some(schema) = created else {
        return Err(format!(
            "collecting needs a variable that every item creates, and not every path creates {var}"
        ));
    };
    inside.use_variable(var);
    let schema = match schema {
        Schema::Record(_) => {
            return Err(format!(
                "{var} is {}, and a list cannot contain an object: collect a text or a simple value",
                schema.describe()
            ));
        }
        Schema::Image => {
            return Err(format!(
                "{var} is an image, and a list cannot contain one: ask a model about it and collect the answer"
            ));
        }
        Schema::Resource => {
            return Err(format!(
                "{var} is {}, and a list cannot contain one",
                schema.describe()
            ));
        }
        Schema::List(_) => schema.clone(),
        simple => Schema::List(Box::new(simple.clone())),
    };
    Ok(Collect {
        var: var.to_owned(),
        into: into.to_owned(),
        schema,
    })
}

fn check_effects(
    body: &[Step],
    each: &str,
    at_once: NonZeroU32,
    phrases: &Phrases,
) -> Result<(), CompileError> {
    for step in body {
        match step {
            Step::Act { line, can, .. } | Step::Agent { line, can, .. } => {
                check_step(step, can, each, at_once, phrases)
                    .map_err(|message| CompileError::new(*line, message))?;
            }
            Step::If {
                then, otherwise, ..
            } => {
                check_effects(then, each, at_once, phrases)?;
                check_effects(otherwise, each, at_once, phrases)?;
            }
            Step::Instruct { .. }
            | Step::Decide { .. }
            | Step::Parallel { .. }
            | Step::ForEach(_)
            | Step::Return { .. } => {}
        }
    }
    Ok(())
}

fn check_step(
    step: &Step,
    can: &[Capability],
    each: &str,
    at_once: NonZeroU32,
    phrases: &Phrases,
) -> Result<(), String> {
    for capability in can.iter().filter(|held| !is_syscall(&held.op)) {
        let op = &capability.op;
        let class = phrases
            .facts(op)
            .map_or(OpClass::Commit, |facts| facts.class);
        match class {
            OpClass::Observe => {}
            OpClass::Execute if command_of(op).is_some() => {}
            OpClass::Commit => {
                return Err(format!(
                    "{op} cannot go inside a loop: what it does cannot be undone"
                ));
            }
            OpClass::Emit if matches!(step, Step::Act { .. }) => {}
            _ if at_once == NonZeroU32::MIN => {}
            _ => match step {
                Step::Act { arguments, .. } => {
                    let chosen = arguments
                        .iter()
                        .filter(|(name, _)| is_destination(op, name, phrases))
                        .flat_map(|(_, pieces)| pieces)
                        .any(|piece| matches!(piece, Piece::Var(name) if name == each));
                    if !chosen {
                        return Err(format!(
                            "several items at once would change the same place: use {{{each}}} in its destination, or remove up to {at_once} at once from the loop"
                        ));
                    }
                }
                _ => {
                    return Err(format!(
                        "several items at once would change {} through this agent: remove up to {at_once} at once from the loop",
                        place_of(capability)
                    ));
                }
            },
        }
    }
    Ok(())
}

fn is_destination(op: &str, argument: &str, phrases: &Phrases) -> bool {
    matches!(argument, PATH | URL)
        || phrases
            .facts(op)
            .is_some_and(|facts| facts.destinations.iter().any(|name| name == argument))
}

fn place_of(capability: &Capability) -> &str {
    match &capability.scope {
        Some(
            Reach::Path(name) | Reach::Host(name) | Reach::Resource(name) | Reach::Address(name),
        ) => name,
        None => grusmi_abi::flows::node_of(&capability.op),
    }
}
