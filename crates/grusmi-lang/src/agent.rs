use std::collections::BTreeSet;

use grusmi_abi::command::{RUN_NODE, operation};
use grusmi_abi::copies::{COPY_NODE, changed_copies, copy_scope, used_copies};
use grusmi_abi::device::OpClass;
use grusmi_abi::exe::{Capability, Piece, Scope as Reach, lists_a_folder};
use grusmi_abi::flows::touches;
use grusmi_abi::{Schema, Step, is_syscall, join_with};

use crate::CompileError;
use crate::actions::check_unquoted;
use crate::body::{Scope, needs_a_name, nested_block};
use crate::calls::names_a_part;
use crate::copies::{check_items_copy, refuse_copies};
use crate::header::GOAL_KEYWORD;
use crate::images::check_bringer;
use crate::limits::{check_messages, read_limits};
use crate::lines::{INDENT_WIDTH, Line};
use crate::loops::FOR_EACH;
use crate::phrases::{KnownCommand, Operation, PATH, Phrases, URL};
use crate::receivers::{Place, capabilities, read_receivers};
use crate::types::parse_type;

const AGENT: &str = "Agent";
const USING: &str = "using ";
const UP_TO: &str = ", up to ";
const AS: &str = ", as ";
const INTO: &str = ", into ";
const TO: &str = " to ";
const AND: &str = " and ";
const RUN: &str = "run";
const CHANGE: &str = "change";
const HTTPS: &str = "https://";
const LINE_WORDS: [&str; 4] = ["Return", "Decide", "Can", "Share"];
const BLOCK_WORDS: [&str; 5] = ["If", "Otherwise", "In parallel", FOR_EACH, AGENT];

struct Resource<'l> {
    place: &'l str,
    modes: Vec<&'l str>,
    receivers: Vec<String>,
}

struct Reached<'p> {
    operations: Vec<Operation<'p>>,
    scope: Option<Reach>,
    written: Option<&'static str>,
}

pub(crate) fn agent_rest(text: &str) -> Option<&str> {
    let rest = text.strip_prefix(AGENT)?;
    (rest.is_empty() || rest.starts_with([' ', ':'])).then_some(rest)
}

pub(crate) fn parse_agent(
    lines: &[Line],
    rest: &str,
    scope: &mut Scope<'_>,
    reading: Option<&Scope<'_>>,
) -> Result<(Step, usize), CompileError> {
    let number = lines[0].number;
    let refuse = |message: String| CompileError::new(number, message);
    let Some(header) = rest.strip_suffix(':') else {
        return Err(refuse(
            "Agent must end with a colon, and its objective goes below with more indentation"
                .to_owned(),
        ));
    };
    let Some(header) = header.trim_start().strip_prefix(USING) else {
        return Err(refuse(
            "an agent must read Agent using <resources>, up to <limits>:".to_owned(),
        ));
    };
    let Some((resources, rest)) = header.split_once(UP_TO) else {
        return Err(refuse(
            "an agent needs a limit after its resources: write `, up to` and, for example, 60 actions and 20 minutes"
                .to_owned(),
        ));
    };
    let (limits, result) = rest.split_at(first_mark(rest));
    let (kind, into) = result_of(result);
    let limits = read_limits(limits.trim()).map_err(refuse)?;
    let can = permissions_of(resources, reading.unwrap_or(scope)).map_err(refuse)?;
    check_messages(&can, &limits, scope.phrases()).map_err(refuse)?;
    check_items_copy(&can, scope).map_err(refuse)?;
    for name in used_copies(&can) {
        scope.use_variable(name);
    }
    let schema = kind.map_or(Ok(Schema::Text), |kind| parse_type(number, kind))?;
    needs_a_name(number, kind, into)?;
    check_bringer(number, &schema, None)?;
    let block = nested_block(lines)?;
    let (objective, reads) = read_objective(block, reading.unwrap_or(scope))?;
    if let Some(name) = into {
        scope.bind(number, name, schema.clone())?;
    }
    Ok((
        Step::Agent {
            line: number,
            objective,
            can,
            limits,
            reads,
            schema,
            into: into.map(str::to_owned),
        },
        1 + block.len(),
    ))
}

fn first_mark(text: &str) -> usize {
    [AS, INTO]
        .iter()
        .filter_map(|mark| text.find(mark))
        .min()
        .unwrap_or(text.len())
}

fn result_of(text: &str) -> (Option<&str>, Option<&str>) {
    let Some(typed) = text.strip_prefix(AS) else {
        return (None, text.strip_prefix(INTO).map(str::trim));
    };
    match typed.rsplit_once(INTO) {
        Some((kind, into)) => (Some(kind.trim()), Some(into.trim())),
        None => (Some(typed.trim()), None),
    }
}

fn read_objective(
    block: &[Line],
    scope: &Scope<'_>,
) -> Result<(String, Vec<String>), CompileError> {
    let base = block[0].depth;
    let mut written = Vec::new();
    let mut reads: Vec<String> = Vec::new();
    for line in block {
        if let Some(word) = structural_word(&line.text) {
            return Err(CompileError::new(
                line.number,
                format!(
                    "{word} cannot start a line of an objective: the kernel does not run what is inside; start it with another word"
                ),
            ));
        }
        if let Some(part) = names_a_part(&line.text, scope) {
            return Err(CompileError::new(
                line.number,
                format!("an objective cannot use {part}: the kernel does not run what is inside"),
            ));
        }
        let names = scope.read(line.number, &line.text)?;
        refuse_copies(line.number, &names, scope)?;
        for name in names {
            if !reads.contains(&name) {
                reads.push(name);
            }
        }
        let indentation = " ".repeat((line.depth - base) * INDENT_WIDTH);
        written.push(format!("{indentation}{}", line.text));
    }
    Ok((written.join("\n"), reads))
}

fn structural_word(text: &str) -> Option<&'static str> {
    if text.starts_with(GOAL_KEYWORD) {
        return Some("Goal");
    }
    let starts = |word: &&str| {
        text.strip_prefix(*word)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', ':']))
    };
    let opens_a_block = text.ends_with(':');
    LINE_WORDS.into_iter().find(starts).or_else(|| {
        BLOCK_WORDS
            .into_iter()
            .filter(|_| opens_a_block)
            .find(starts)
    })
}

fn permissions_of(text: &str, scope: &Scope<'_>) -> Result<Vec<Capability>, String> {
    let mut places = BTreeSet::new();
    let mut can = BTreeSet::new();
    let resources: Vec<Resource<'_>> = text
        .split(", ")
        .map(read_resource)
        .collect::<Result<_, _>>()?;
    for resource in &resources {
        if is_a_command(resource, scope) {
            can.insert(command_use(resource, &resources, scope)?);
        } else {
            can.extend(granted(resource, scope)?);
        }
        if !places.insert(resource.place) {
            return Err(format!("{} is repeated", resource.place));
        }
    }
    Ok(can.into_iter().collect())
}

fn read_resource(text: &str) -> Result<Resource<'_>, String> {
    let text = text.trim();
    let (place, rest) = match text.split_once(TO) {
        Some((place, rest)) => (place.trim(), Some(rest)),
        None => (text, None),
    };
    let (modes, receivers) = match rest.map(|rest| rest.split_once(TO).unwrap_or((rest, ""))) {
        Some((modes, receivers)) => (modes.split(AND).map(str::trim).collect(), receivers),
        None => (Vec::new(), ""),
    };
    if place.contains(['{', '}']) {
        return Err(format!(
            "write the whole resource `{place}`: a variable cannot choose what an agent uses"
        ));
    }
    if place.is_empty() || place.contains(char::is_whitespace) {
        return Err(format!(
            "`{place}` is not a resource: write a folder, a file, https:// and a host, or a node, with commas between them"
        ));
    }
    let receivers = match receivers {
        "" => Vec::new(),
        written => read_receivers(place, written)?,
    };
    let repeated = modes
        .iter()
        .enumerate()
        .find(|(index, mode)| modes[..*index].contains(mode));
    if let Some((_, mode)) = repeated {
        return Err(format!("the mode {mode} of {place} is repeated"));
    }
    Ok(Resource {
        place,
        modes,
        receivers,
    })
}

fn is_a_command(resource: &Resource<'_>, scope: &Scope<'_>) -> bool {
    let known = scope.phrases().command(resource.place).is_some();
    let names_another =
        scope.is_a_copy(resource.place) || scope.phrases().nodes().contains(resource.place);
    known && (resource.modes.contains(&RUN) || !names_another)
}

fn command_use(
    command: &Resource<'_>,
    resources: &[Resource<'_>],
    scope: &Scope<'_>,
) -> Result<Capability, String> {
    let name = command.place;
    if scope.phrases().nodes().contains(name) {
        return Err(format!(
            "{name} is a command and also a node, and an agent cannot tell them apart"
        ));
    }
    let known = scope.phrases().command(name);
    if known == Some(KnownCommand::OnData) {
        return Err(format!(
            "{name} runs on data, not on a copy: an agent cannot use it, only a line that starts with Run {name}"
        ));
    }
    if command.modes != [RUN] {
        return Err(format!("{name} is a command: write {name} to {RUN}"));
    }
    let copies: Vec<&Resource<'_>> = resources
        .iter()
        .filter(|resource| scope.is_a_copy(resource.place) && !is_a_command(resource, scope))
        .collect();
    let copy = match copies.as_slice() {
        [copy] => copy,
        [] => {
            return Err(format!(
                "{name} runs on a copy: name the copy in the same line, as in Agent using work, {name} to {RUN}"
            ));
        }
        [one, another, ..] => {
            return Err(format!(
                "{name} runs on one copy, and this line names {} and {}: leave only one",
                one.place, another.place
            ));
        }
    };
    if known == Some(KnownCommand::Free) && !copy.modes.contains(&CHANGE) {
        return Err(format!(
            "{name} can change the copy: write {} to {CHANGE}",
            copy.place
        ));
    }
    Ok(Capability {
        op: operation(name),
        scope: Some(copy_scope(copy.place)),
    })
}

fn granted(resource: &Resource<'_>, scope: &Scope<'_>) -> Result<Vec<Capability>, String> {
    let Resource {
        place,
        modes,
        receivers,
    } = resource;
    let reached = reach(place, scope)?;
    let offered: BTreeSet<&str> = reached.operations.iter().filter_map(|op| op.mode).collect();
    if let Some(unknown) = modes.iter().find(|mode| !offered.contains(**mode)) {
        let known: Vec<String> = offered.iter().map(ToString::to_string).collect();
        return Err(if known.is_empty() {
            format!("{place} has no mode {unknown} and declares none: an agent can only observe it")
        } else {
            format!(
                "{place} has no mode {unknown}; it has {}",
                join_with(&known, "and")
            )
        });
    }
    let chosen: Vec<&Operation<'_>> = reached
        .operations
        .iter()
        .filter(|op| {
            op.facts.class == OpClass::Observe || op.mode.is_some_and(|mode| modes.contains(&mode))
        })
        .collect();
    if chosen.is_empty() {
        return Err(match offered.first() {
            Some(mode) => format!(
                "{place} has nothing to observe: give the agent a mode, such as {place} to {mode}"
            ),
            None => format!("an agent cannot use {place}: its operations declare no mode"),
        });
    }
    let place = Place {
        name: place,
        scope: reached.scope.clone(),
        written: reached.written,
    };
    capabilities(&place, &chosen, receivers)
}

fn reach<'p>(place: &str, scope: &Scope<'p>) -> Result<Reached<'p>, String> {
    let phrases = scope.phrases();
    if place.contains("://") {
        let host = place
            .strip_prefix(HTTPS)
            .and_then(|host| Reach::host(host).ok())
            .ok_or_else(|| format!("`{place}` must be {HTTPS} and only the name of a host"))?;
        return in_one_node(place, phrases, URL, host);
    }
    let nodes = phrases.nodes();
    if let Some(name) = place.strip_suffix('/').filter(|name| scope.is_a_copy(name)) {
        return Err(format!("{name} is a copy: write it without /"));
    }
    if scope.is_a_copy(place) {
        if nodes.contains(place) {
            return Err(format!(
                "{place} is a copy and also a node: give the copy another name"
            ));
        }
        return Ok(Reached {
            operations: phrases.operations(COPY_NODE),
            scope: Some(copy_scope(place)),
            written: Some(PATH),
        });
    }
    if place == RUN_NODE {
        return Err(
            "run is not a resource: write the name of a command, as in tests to run".to_owned(),
        );
    }
    if nodes.contains(place) {
        return whole_node(place, phrases);
    }
    if scope.type_of(place).is_some() {
        return Err(format!(
            "{place} is a variable, not a resource: write {{{place}}} in the objective to give the agent its value"
        ));
    }
    let could_be_a_node = place
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if could_be_a_node {
        let known: Vec<String> = nodes.iter().map(ToString::to_string).collect();
        return Err(if known.is_empty() {
            format!("{place} is not a node here; there are none")
        } else {
            format!(
                "{place} is not a node here; there are {}, and a folder ends with /",
                join_with(&known, "and")
            )
        });
    }
    check_unquoted(place)?;
    let path = Reach::path(place).map_err(|_| {
        format!("`{place}` must be a path inside the node, without empty, `.` or `..` segments")
    })?;
    in_one_node(place, phrases, PATH, path)
}

fn whole_node<'p>(node: &str, phrases: &'p Phrases) -> Result<Reached<'p>, String> {
    let operations = phrases.operations(node);
    let has = |place: &str| operations.iter().any(|op| op.takes_a(place));
    if has(PATH) {
        return Err(format!(
            "{node} has files: write the folder or the file that the agent can use, such as notes/"
        ));
    }
    if has(URL) {
        return Err(format!(
            "{node} reaches sites: write {HTTPS} and the host that the agent can use"
        ));
    }
    Ok(Reached {
        operations,
        scope: None,
        written: None,
    })
}

fn in_one_node<'p>(
    place: &str,
    phrases: &'p Phrases,
    destination: &'static str,
    scope: Reach,
) -> Result<Reached<'p>, String> {
    let is_a_file = destination == PATH && !place.ends_with('/');
    let mut found: Vec<(&str, Vec<Operation<'_>>)> = Vec::new();
    for node in phrases.nodes() {
        let operations: Vec<Operation<'_>> = phrases
            .operations(node)
            .into_iter()
            .filter(|op| op.takes_a(destination) && !(is_a_file && lists_a_folder(op.name)))
            .collect();
        if !operations.is_empty() {
            found.push((node, operations));
        }
    }
    if found.len() > 1 {
        let nodes: Vec<String> = found.iter().map(|(node, _)| (*node).to_owned()).collect();
        return Err(format!(
            "{place} can be in {}, and an agent cannot tell them apart",
            join_with(&nodes, "and")
        ));
    }
    let Some((_, operations)) = found.pop() else {
        return Err(if destination == PATH {
            format!("no node here has files for {place}")
        } else {
            format!("no node here can reach {place}")
        });
    };
    Ok(Reached {
        operations,
        scope: Some(scope),
        written: Some(destination),
    })
}

fn changed<'s>(step: &'s Step, phrases: &Phrases) -> Vec<&'s Capability> {
    let (Step::Act { can, .. } | Step::Agent { can, .. }) = step else {
        return Vec::new();
    };
    can.iter()
        .filter(|capability| {
            !is_syscall(&capability.op)
                && phrases
                    .facts(&capability.op)
                    .is_none_or(|facts| facts.class != OpClass::Observe)
        })
        .collect()
}

pub(crate) fn check_shared_changes(
    before: &[Step],
    branch: &Step,
    line: u32,
    phrases: &Phrases,
) -> Result<(), CompileError> {
    check_shared_copies(before, branch, line)?;
    let is_agent = |step: &Step| matches!(step, Step::Agent { .. });
    let changes = changed(branch, phrases);
    for other in before {
        let (Step::Act { line: first, .. } | Step::Agent { line: first, .. }) = other else {
            continue;
        };
        if !is_agent(branch) && !is_agent(other) {
            continue;
        }
        let others = changed(other, phrases);
        let shared = changes
            .iter()
            .find(|change| others.iter().any(|other| touches(change, other)));
        if let Some(shared) = shared {
            return Err(CompileError::new(
                line,
                format!(
                    "this branch and the one on line {first} change {}, and an agent cannot share what it changes",
                    place_of(shared)
                ),
            ));
        }
    }
    Ok(())
}

fn check_shared_copies(before: &[Step], branch: &Step, line: u32) -> Result<(), CompileError> {
    let (changed, used) = copies_of(branch);
    for other in before {
        let (Step::Act { line: first, .. } | Step::Agent { line: first, .. }) = other else {
            continue;
        };
        let (other_changed, other_used) = copies_of(other);
        let shared = changed
            .intersection(&other_used)
            .chain(used.intersection(&other_changed))
            .next();
        if let Some(name) = shared {
            return Err(CompileError::new(
                line,
                format!(
                    "this branch and the one on line {first} use {name}, and one of them changes it: write them one after the other"
                ),
            ));
        }
    }
    Ok(())
}

fn copies_of(step: &Step) -> (BTreeSet<&str>, BTreeSet<&str>) {
    match step {
        Step::Agent { can, .. } => (changed_copies(can).collect(), used_copies(can).collect()),
        Step::Act { arguments, .. } => {
            let named = arguments
                .values()
                .flatten()
                .filter_map(|piece| match piece {
                    Piece::Var(name) => Some(name.as_str()),
                    Piece::Text(_) => None,
                });
            (BTreeSet::new(), named.collect())
        }
        _ => (BTreeSet::new(), BTreeSet::new()),
    }
}

fn place_of(capability: &Capability) -> &str {
    match &capability.scope {
        Some(
            Reach::Path(name) | Reach::Host(name) | Reach::Resource(name) | Reach::Address(name),
        ) => name,
        None => capability
            .op
            .split_once('.')
            .map_or(capability.op.as_str(), |(node, _)| node),
    }
}
