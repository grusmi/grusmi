use std::collections::BTreeMap;

use grusmi_abi::command::command_of;
use grusmi_abi::copies::{COPY_NAME, copy_scope};
use grusmi_abi::destinations::{canonical, is_address};
use grusmi_abi::device::PhrasePart;
use grusmi_abi::exe::{
    Capability, Piece, Scope as Reach, reference_spans, references, takes_a_folder,
};
use grusmi_abi::flows::is_closed;
use grusmi_abi::needs::use_of_an_action;
use grusmi_abi::network::split_authority;
use grusmi_abi::{SYS_TELL, Schema, Step, join_with, valid_variable};

use crate::CompileError;
use crate::body::{Scope, needs_a_name};
use crate::chooser::Candidate;
use crate::copies::{Copied, check_same_folder, not_a_text};
use crate::images::{check_bringer, check_not_looked_at};
use crate::lines::Line;
use crate::named_nodes::check_names_no_node;
use crate::phrases::{Entry, PATH, URL};
use crate::reaching::{Away, nobody_goes};
use crate::types::parse_type;

pub(crate) const USING: &str = ", using ";
pub(crate) const AS: &str = ", as ";
pub(crate) const INTO: &str = ", into ";
const ALWAYS_ACTIONS: [&str; 6] = ["Read", "Save", "Fetch", "Run", "Send", "Copy"];
const TO_A_MODEL: &str = "To ask a model instead, start with another word.";
const NEVER_IN_A_PATH: [char; 4] = ['"', '`', '\u{201c}', '\u{201d}'];
const SINGLE_QUOTES: [char; 3] = ['\'', '\u{2018}', '\u{2019}'];
const SCHEMES: [&str; 2] = ["http://", "https://"];

struct Written<'l> {
    phrase: &'l str,
    using: Option<&'l str>,
    kind: Option<&'l str>,
    into: Option<&'l str>,
    left_over: Option<&'l str>,
}

enum Misfit {
    Shape,
    Hole(String),
}

struct Fit<'p> {
    entry: &'p Entry,
    arguments: BTreeMap<String, Vec<Piece>>,
    can: Capability,
    was_chosen: bool,
}

impl<'p> Fit<'p> {
    fn away<'s: 'p>(&self, scope: &Scope<'s>) -> Option<Away<'p>> {
        Away::of(self.entry, &self.arguments, scope.phrases())
    }

    fn goes_there<'s: 'p>(&self, scope: &Scope<'s>) -> bool {
        self.away(scope).is_none()
    }
}

pub(crate) fn first_mark(text: &str) -> usize {
    let mut quoted = false;
    for (index, c) in text.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted
                && [USING, AS, INTO]
                    .iter()
                    .any(|mark| text[index..].starts_with(mark)) =>
            {
                return index;
            }
            _ => {}
        }
    }
    text.len()
}

fn written(text: &str) -> Written<'_> {
    let (phrase, mut rest) = text.split_at(first_mark(text));
    let mut using = None;
    if let Some(after) = rest.strip_prefix(USING) {
        let (node, tail) = after.split_at(first_mark(after));
        using = Some(node.trim());
        rest = tail;
    }
    let (kind, into) = match rest.strip_prefix(AS) {
        Some(typed) => match typed.rsplit_once(INTO) {
            Some((kind, into)) => (Some(kind.trim()), Some(into)),
            None => (Some(typed.trim()), None),
        },
        None => (None, rest.strip_prefix(INTO)),
    };
    let is_read = rest.is_empty() || kind.is_some() || into.is_some();
    Written {
        phrase,
        using,
        kind,
        into: into.map(str::trim),
        left_over: (!is_read).then_some(rest),
    }
}

fn quoted_text(rest: &str) -> Option<(Result<Piece, String>, &str)> {
    let (inside, after) = rest.strip_prefix('"')?.split_once('"')?;
    let piece = match references(inside).first() {
        Some(name) => Err(format!(
            "a text between quotes cannot use variables: {{{name}}}"
        )),
        None => Ok(Piece::Text(inside.to_owned())),
    };
    Some((piece, after))
}

fn whole_variable(rest: &str) -> Option<(Result<Piece, String>, &str)> {
    let (name, after) = rest.strip_prefix('{')?.split_once('}')?;
    valid_variable(name).then(|| (Ok(Piece::Var(name.to_owned())), after))
}

fn take_content<'l>(
    hole: &str,
    rest: &'l str,
    next: Option<&str>,
) -> Result<(Vec<Piece>, &'l str), Misfit> {
    if let Some((piece, after)) = quoted_text(rest).or_else(|| whole_variable(rest)) {
        return Ok((vec![piece.map_err(Misfit::Hole)?], after));
    }
    let fits_otherwise = !rest.is_empty() && next.is_none_or(|next| rest.contains(next));
    Err(if fits_otherwise {
        Misfit::Hole(format!(
            "<{hole}> must be a text between quotes or a single variable between braces"
        ))
    } else {
        Misfit::Shape
    })
}

fn check_kind(entry: &Entry, hole: &str, value: &[Piece], scope: &Scope<'_>) -> Result<(), String> {
    let name = match value {
        [Piece::Var(name)] => Some(name),
        _ => None,
    };
    let copy = name.filter(|name| scope.is_a_copy(name));
    match (entry.takes_a_copy(hole), copy) {
        (true, None) => Err(format!(
            "<{hole}> must be a copy of a folder, made with Copy <path>, into <name>"
        )),
        (false, Some(name)) => Err(not_a_text(name)),
        _ => Ok(()),
    }
}

fn take_destination<'l>(rest: &'l str, next: Option<&str>) -> Result<(&'l str, &'l str), Misfit> {
    let run = rest.split(char::is_whitespace).next().unwrap_or_default();
    let attached = next
        .and_then(|next| next.split(char::is_whitespace).next())
        .unwrap_or_default();
    match run.strip_suffix(attached) {
        Some(value) if !value.is_empty() => Ok(rest.split_at(value.len())),
        _ => Err(Misfit::Shape),
    }
}

pub(crate) fn pieces(text: &str) -> Result<Vec<Piece>, String> {
    let mut pieces = Vec::new();
    let mut copied = 0;
    let literal = |from: usize, to: usize| {
        let literal = &text[from..to];
        if literal.contains(['{', '}']) {
            return Err(format!("`{text}` has braces that name no variable"));
        }
        Ok((!literal.is_empty()).then(|| Piece::Text(literal.to_owned())))
    };
    for (name, span) in reference_spans(text) {
        pieces.extend(literal(copied, span.start)?);
        pieces.push(Piece::Var(name.to_owned()));
        copied = span.end;
    }
    pieces.extend(literal(copied, text.len())?);
    Ok(pieces)
}

fn remedy(schema: &Schema, hole: &str) -> &'static str {
    match schema {
        Schema::Integer(_) => "a range, such as an integer from 1 to 9",
        Schema::Number(_) => "a range, such as a number from 0 to 1",
        _ if hole == PATH => "a type that cannot leave its place, such as a file name",
        _ => "a type with few values, such as one of a or b",
    }
}

fn check_choice(name: &str, hole: &str, scope: &Scope<'_>) -> Result<(), String> {
    let Some(schema) = scope.type_of(name) else {
        return Err(format!("{name} is not defined here"));
    };
    let stays_in_its_folder = hole == PATH && *schema == Schema::FileName;
    if stays_in_its_folder || is_closed(schema) {
        return Ok(());
    }
    Err(format!(
        "{name} is {} and cannot choose {}: give it {}",
        schema.describe(),
        place_name(hole),
        remedy(schema, hole)
    ))
}

fn place_name(hole: &str) -> String {
    if matches!(hole, PATH | URL) {
        format!("a {hole}")
    } else {
        format!("<{hole}>")
    }
}

fn check_whole(hole: &str, pieces: &[Piece]) -> Result<(), String> {
    match literal_start(pieces) {
        (_, None) => Ok(()),
        (_, Some(name)) => Err(format!(
            "write the whole <{hole}>: {{{name}}} cannot choose who receives this"
        )),
    }
}

fn check_start(hole: &str, pieces: &[Piece]) -> Result<(), String> {
    match literal_start(pieces) {
        ("", Some(name)) => Err(format!(
            "write the start of <{hole}> before {{{name}}}: a variable cannot choose it"
        )),
        _ => Ok(()),
    }
}

fn literal_start(pieces: &[Piece]) -> (&str, Option<&str>) {
    let start = match pieces.first() {
        Some(Piece::Text(text)) => text.as_str(),
        _ => "",
    };
    let variable = pieces.iter().find_map(|piece| match piece {
        Piece::Var(name) => Some(name.as_str()),
        Piece::Text(_) => None,
    });
    (start, variable)
}

pub(crate) fn check_unquoted(path: &str) -> Result<(), String> {
    let is_wrapped =
        path.len() > 1 && path.starts_with(SINGLE_QUOTES) && path.ends_with(SINGLE_QUOTES);
    if is_wrapped || path.contains(NEVER_IN_A_PATH) {
        return Err(format!("write the path `{path}` without quotes"));
    }
    Ok(())
}

fn path_reach(verb: &str, op: &str, text: &str, pieces: &[Piece]) -> Result<Reach, String> {
    check_unquoted(text)?;
    let filled: String = pieces
        .iter()
        .map(|piece| match piece {
            Piece::Text(text) => text.as_str(),
            Piece::Var(_) => "x",
        })
        .collect();
    let outside =
        |_| format!("`{text}` must be a path inside the node, without empty, `.` or `..` segments");
    let whole = Reach::path(&filled).map_err(outside)?;
    let is_folder = takes_a_folder(op);
    if text.ends_with('/') && !is_folder {
        return Err(format!("`{text}` is a folder and {verb} needs a file"));
    }
    let (start, variable) = literal_start(pieces);
    match (variable, start.rsplit_once('/')) {
        (Some(_), Some((folder, _))) => Reach::path(&format!("{folder}/")).map_err(outside),
        (Some(name), None) => Err(format!(
            "write the folder before {{{name}}}: a variable cannot choose it"
        )),
        (None, _) if is_folder => {
            Reach::path(&format!("{}/", filled.trim_end_matches('/'))).map_err(outside)
        }
        (None, _) => Ok(whole),
    }
}

fn after_scheme(text: &str) -> Option<&str> {
    SCHEMES.iter().find_map(|scheme| {
        text.get(..scheme.len())
            .filter(|head| head.eq_ignore_ascii_case(scheme))
            .map(|head| &text[head.len()..])
    })
}

fn url_reach(text: &str, pieces: &[Piece]) -> Result<Reach, String> {
    let (start, variable) = literal_start(pieces);
    let authority = after_scheme(start).unwrap_or_default();
    let end = authority.find(['/', '?', '#']);
    if let (Some(name), None) = (variable, end) {
        return Err(format!(
            "write the scheme and the host before {{{name}}}: a variable cannot choose them"
        ));
    }
    let authority = &authority[..end.unwrap_or(authority.len())];
    if authority.starts_with('[') {
        return Err(format!(
            "`{text}` names an IPv6 address, which is not supported: write the name of a host or an IPv4 address"
        ));
    }
    let host = authority.split(':').next().unwrap_or_default();
    split_authority(authority)
        .and_then(|_| Reach::host(host))
        .map_err(|_| format!("`{text}` must start with http:// or https:// and the name of a host"))
}

fn fit<'p>(entry: &'p Entry, text: &str, scope: &Scope<'_>) -> Result<Fit<'p>, Misfit> {
    let mut arguments = BTreeMap::new();
    let mut destinations = Vec::new();
    let mut rest = text;
    let parts = entry.phrase.parts();
    for (index, part) in parts.iter().enumerate() {
        let next = match parts.get(index + 1) {
            Some(PhrasePart::Text(next)) => Some(next.as_str()),
            _ => None,
        };
        match part {
            PhrasePart::Text(literal) => {
                rest = rest.strip_prefix(literal.as_str()).ok_or(Misfit::Shape)?;
            }
            PhrasePart::Hole(hole) if entry.chooses_a_place(hole) => {
                let (value, after) = take_destination(rest, next)?;
                destinations.push((hole, value));
                rest = after;
            }
            PhrasePart::Hole(hole) => {
                let (value, after) = take_content(hole, rest, next)?;
                check_kind(entry, hole, &value, scope).map_err(Misfit::Hole)?;
                arguments.insert(hole.clone(), value);
                rest = after;
            }
        }
    }
    if !rest.is_empty() {
        return Err(Misfit::Shape);
    }
    let mut reach = copy_reach(entry, &arguments);
    for (hole, value) in destinations {
        let mut value_pieces = pieces(value).map_err(Misfit::Hole)?;
        if entry.reaches_outside() {
            check_whole(hole, &value_pieces).map_err(Misfit::Hole)?;
        }
        for piece in &value_pieces {
            if let Piece::Var(name) = piece {
                check_choice(name, hole, scope).map_err(Misfit::Hole)?;
            }
        }
        let found = match hole.as_str() {
            URL => url_reach(value, &value_pieces).map(Some),
            PATH => path_reach(entry.phrase.verb(), &entry.op, value, &value_pieces).map(Some),
            _ => check_start(hole, &value_pieces).map(|()| None),
        };
        if let ([Piece::Text(address)], true) = (value_pieces.as_mut_slice(), is_address(hole)) {
            *address = canonical(address);
        }
        reach = found.map_err(Misfit::Hole)?.or(reach);
        arguments.insert(hole.clone(), value_pieces);
    }
    Ok(Fit {
        entry,
        arguments,
        can: Capability {
            op: entry.op.clone(),
            scope: reach,
        },
        was_chosen: false,
    })
}

fn copy_reach(entry: &Entry, arguments: &BTreeMap<String, Vec<Piece>>) -> Option<Reach> {
    command_of(&entry.op)?;
    let named = arguments
        .iter()
        .find(|(hole, _)| entry.takes_a_copy(hole))
        .map(|(_, value)| value.as_slice());
    match named {
        Some([Piece::Var(name)]) => Some(copy_scope(name)),
        _ => None,
    }
}

fn nodes_of(entries: &[&Entry]) -> Vec<String> {
    let mut nodes: Vec<String> = Vec::new();
    for entry in entries {
        if !nodes.iter().any(|node| node == entry.node()) {
            nodes.push(entry.node().to_owned());
        }
    }
    nodes
}

fn choose<'p>(
    entries: Vec<&'p Entry>,
    written: &Written<'_>,
    scope: &Scope<'_>,
) -> Result<Fit<'p>, String> {
    let start = entries[0].phrase.start();
    let offering = nodes_of(&entries);
    let offered = entries.clone();
    let entries: Vec<&Entry> = match written.using {
        None => entries,
        Some(node) => entries
            .into_iter()
            .filter(|entry| entry.node() == node)
            .collect(),
    };
    if let (Some(node), true) = (written.using, entries.is_empty()) {
        return Err(format!(
            "{node} does not offer {start}: it is offered by {}",
            join_with(&offering, "and")
        ));
    }
    let mut fits = Vec::new();
    let mut problem = None;
    for entry in &entries {
        match fit(entry, written.phrase, scope) {
            Ok(found) => fits.push(found),
            Err(Misfit::Hole(message)) => {
                problem.get_or_insert(message);
            }
            Err(Misfit::Shape) => {}
        }
    }
    let away: Vec<Away<'_>> = fits.iter().filter_map(|found| found.away(scope)).collect();
    fits.retain(|found| found.goes_there(scope));
    if fits.is_empty() && !away.is_empty() {
        let others = nodes_that_go(&offered, written.phrase, scope);
        return Err(nobody_goes(&away, &others, written.using));
    }
    let nodes = nodes_of(&fits.iter().map(|found| found.entry).collect::<Vec<_>>());
    if nodes.len() > 1 {
        let Some(chooser) = scope.chooser() else {
            return Err(must_be_chosen(&nodes));
        };
        let candidates = candidates(&nodes, &fits, scope);
        let chosen = chooser.choose(&candidates)?;
        fits.retain(|found| found.entry.node() == chosen);
        fits.iter_mut().for_each(|found| found.was_chosen = true);
    }
    fits.into_iter()
        .next()
        .ok_or_else(|| problem.unwrap_or_else(|| must_be_written(start, &entries)))
}

fn nodes_that_go(entries: &[&Entry], phrase: &str, scope: &Scope<'_>) -> Vec<String> {
    let goes = |entry: &&Entry| {
        let found = fit(entry, phrase, scope);
        found.is_ok_and(|found| found.goes_there(scope))
    };
    let going: Vec<&Entry> = entries.iter().copied().filter(goes).collect();
    nodes_of(&going)
}

fn must_be_chosen(nodes: &[String]) -> String {
    let choices: Vec<String> = nodes.iter().map(|node| format!(", using {node}")).collect();
    format!(
        "{} offer this action: choose one with {}",
        join_with(nodes, "and"),
        choices.join(" or ")
    )
}

fn candidates(nodes: &[String], fits: &[Fit<'_>], scope: &Scope<'_>) -> Vec<Candidate> {
    let use_of = |found: &Fit<'_>| {
        let facts = scope.phrases().facts(&found.entry.op);
        use_of_an_action(&found.arguments, &found.can, facts.as_ref())
    };
    let of_a_node = |node: &String| Candidate {
        node: node.clone(),
        uses: fits
            .iter()
            .filter(|found| found.entry.node() == node)
            .map(use_of)
            .collect(),
    };
    nodes.iter().map(of_a_node).collect()
}

pub(crate) fn shown_phrases(entries: &[&Entry]) -> String {
    let mut shown: Vec<String> = Vec::new();
    for phrase in entries.iter().map(|entry| entry.phrase.shown()) {
        if !shown.contains(&phrase) {
            shown.push(phrase);
        }
    }
    join_with(&shown, "or")
}

fn must_be_written(start: &str, entries: &[&Entry]) -> String {
    format!(
        "{start} is an action here and must be written as: {}. {TO_A_MODEL}",
        shown_phrases(entries)
    )
}

fn check_not_an_action(line: &Line, scope: &Scope<'_>) -> Result<(), CompileError> {
    let is_part_of_a_word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    let end = line.text.find(|c| !is_part_of_a_word(c));
    let first = &line.text[..end.unwrap_or(line.text.len())];
    if !ALWAYS_ACTIONS.contains(&first) {
        return Ok(());
    }
    let known = scope.phrases().of_verb(first);
    let message = if known.is_empty() {
        format!("{first} is an action and no node here offers it. {TO_A_MODEL}")
    } else {
        must_be_written(first, &known)
    };
    Err(CompileError::new(line.number, message))
}

fn result_type(
    line: u32,
    kind: Option<&str>,
    declared: Option<&Schema>,
) -> Result<Schema, CompileError> {
    let Some(kind) = kind else {
        return Ok(declared.cloned().unwrap_or(Schema::Text));
    };
    let schema = parse_type(line, kind)?;
    match declared {
        Some(declared) if *declared != schema => Err(CompileError::new(
            line,
            format!(
                "this action always gives {}: remove , as {kind}",
                declared.describe()
            ),
        )),
        _ => Ok(schema),
    }
}

fn needs_a_copy_and_has_none(entries: &[&Entry], phrase: &str, scope: &Scope<'_>) -> bool {
    entries
        .iter()
        .all(|entry| entry.needs_a_copy() && !ALWAYS_ACTIONS.contains(&entry.phrase.verb()))
        && !references(phrase).iter().any(|name| scope.is_a_copy(name))
}

pub(crate) fn is_an_action(text: &str, scope: &Scope<'_>) -> bool {
    let phrase = written(text).phrase;
    let entries = scope.phrases().starting(phrase);
    !entries.is_empty() && !needs_a_copy_and_has_none(&entries, phrase, scope)
}

pub(crate) fn parse_action(
    line: &Line,
    scope: &mut Scope<'_>,
    reading: Option<&Scope<'_>>,
) -> Result<Option<Step>, CompileError> {
    let written = written(&line.text);
    let entries = scope.phrases().starting(written.phrase);
    if !is_an_action(&line.text, scope) {
        check_not_an_action(line, scope)?;
        check_names_no_node(line, scope)?;
        return Ok(None);
    }
    let number = line.number;
    if let Some(rest) = written.left_over {
        return Err(CompileError::new(
            number,
            format!(
                "`{rest}` is left over: an action ends with , using <node>, as <type>, into <name>, once each and in that order"
            ),
        ));
    }
    let found = choose(entries, &written, reading.unwrap_or(scope))
        .map_err(|message| CompileError::new(number, message))?;
    if let (SYS_TELL, Some(name)) = (found.entry.op.as_str(), written.into) {
        return Err(CompileError::new(
            number,
            format!("Tell gives nothing back: remove , into {name}"),
        ));
    }
    check_same_folder(&found.entry.op, &found.arguments, reading.unwrap_or(scope))
        .map_err(|message| CompileError::new(number, message))?;
    let schema = result_type(number, written.kind, found.entry.returns.as_ref())?;
    let mut arguments = found.arguments;
    if found.entry.gives_a_copy() {
        let name = written
            .into
            .ok_or_else(|| CompileError::new(number, "a copy needs a name: write , into <name>"))?;
        arguments.insert(COPY_NAME.to_owned(), vec![Piece::Text(name.to_owned())]);
    }
    needs_a_name(number, written.kind, written.into)?;
    check_bringer(number, &schema, Some(found.entry))?;
    let known = reading.unwrap_or(scope);
    let reads = known.read(number, written.phrase)?;
    check_not_looked_at(number, &reads, known)?;
    if let Some(name) = written.into {
        scope.bind(number, name, schema.clone())?;
        if found.entry.gives_a_copy() {
            scope.copied(name, Copied::new(&found.entry.op, &arguments));
        }
    }
    let node = found.was_chosen.then(|| found.entry.node());
    let text = match written.using.or(node) {
        Some(node) => format!("{}{USING}{node}", written.phrase),
        None => written.phrase.to_owned(),
    };
    Ok(Some(Step::Act {
        line: number,
        text,
        op: found.entry.op.clone(),
        arguments,
        can: vec![found.can],
        reads,
        schema,
        into: written.into.map(str::to_owned),
    }))
}
