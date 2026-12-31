use std::collections::BTreeSet;

use grusmi_abi::is_by_others;

use crate::actions::{AS, INTO, USING, first_mark, is_an_action};
use crate::allows::is_an_allow;
use crate::body::Scope;
use crate::header::{GOAL_KEYWORD, INPUT, PROGRAM, keyword_rest};
use crate::lines::{Line, read_lines};
use crate::parts::{is_program, valid_part_name};
use crate::shares::SHARE;

const WORD: &str = "using";
pub(crate) const HERE: &str = "./";
const BEFORE_A_NAME: [char; 10] = ['(', '[', '{', '<', '`', '\'', '*', '‘', '“', '«'];
const AFTER_A_NAME: [char; 15] = [
    '.', ';', '!', '?', '…', ')', ']', '}', '>', '`', '\'', '*', '’', '”', '»',
];
const SHAPE: &str =
    "a part is used as <its phrase>, using <part>, into <name>, once each and in that order";

pub(crate) struct Call<'l> {
    pub(crate) phrase: &'l str,
    pub(crate) part: &'l str,
    pub(crate) into: Option<&'l str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Named<'l> {
    Path(&'l str),
    ByOthers(&'l str),
    Loosely(&'l str),
    Neighbour(&'l str),
}

struct Mention<'l> {
    at: usize,
    is_alone: bool,
    named: Named<'l>,
}

impl<'l> Mention<'l> {
    fn part(&self) -> Option<&'l str> {
        match self.named {
            Named::Path(path) => part_at(path),
            Named::ByOthers(name) => Some(name),
            Named::Loosely(_) | Named::Neighbour(_) => None,
        }
    }

    fn may_be_a_part(&self) -> Option<&'l str> {
        match self.named {
            Named::Loosely(name) | Named::Neighbour(name) => Some(name),
            Named::Path(_) | Named::ByOthers(_) => None,
        }
    }

    fn is_a_mark(&self) -> bool {
        matches!(self.named, Named::Path(_) | Named::ByOthers(_))
    }
}

fn part_at(path: &str) -> Option<&str> {
    let (name, is_own) = match path.strip_prefix(HERE) {
        Some(name) => (name, true),
        None => (path, false),
    };
    (valid_part_name(name) && is_by_others(name) != is_own).then_some(name)
}

pub(crate) fn path_of(part: &str) -> String {
    if is_by_others(part) {
        part.to_owned()
    } else {
        format!("{HERE}{part}")
    }
}

fn after_a_quote(text: &str, from: usize) -> usize {
    match text[from + 1..].find('"') {
        Some(close) => from + 1 + close + 1,
        None => from + 1,
    }
}

fn after_the_word(text: &str) -> Option<&str> {
    let head = text.get(..WORD.len())?;
    let after = &text[WORD.len()..];
    let value = after.trim_start();
    (head.eq_ignore_ascii_case(WORD) && value.len() < after.len()).then_some(value)
}

fn mention(text: &str, at: usize) -> Option<Mention<'_>> {
    let value = after_the_word(&text[at..])?;
    let before = text[..at].trim_end();
    let follows_a_comma = before.ends_with(',');
    let is_the_end = |c: char| c.is_whitespace() || c == ',';
    let (written, rest) = value.split_at(value.find(is_the_end).unwrap_or(value.len()));
    let token = written.strip_suffix(':').unwrap_or(written);
    let rest = rest.trim_start();
    let is_alone = token != written || rest.is_empty() || rest.starts_with(',');
    let is_exact = follows_a_comma && is_alone;
    let word = token
        .trim_start_matches(BEFORE_A_NAME)
        .trim_end_matches(AFTER_A_NAME);
    let named = if token.starts_with(HERE) {
        Named::Path(token)
    } else if let Some(name) = word.strip_prefix(HERE).filter(|name| valid_part_name(name)) {
        Named::Loosely(name)
    } else if !valid_part_name(word) {
        return None;
    } else if !is_by_others(word) {
        (is_exact && token == word).then_some(Named::Neighbour(word))?
    } else if is_exact && token == word {
        Named::ByOthers(word)
    } else {
        Named::Loosely(word)
    };
    Some(Mention {
        at: if follows_a_comma {
            before.len() - 1
        } else {
            at
        },
        is_alone,
        named,
    })
}

fn mentions(text: &str) -> Vec<Mention<'_>> {
    let mut found = Vec::new();
    let (mut at, mut is_inside_a_word) = (0, false);
    while let Some(c) = text[at..].chars().next() {
        if c == '"' {
            at = after_a_quote(text, at);
            is_inside_a_word = false;
            continue;
        }
        if !is_inside_a_word {
            found.extend(mention(text, at));
        }
        is_inside_a_word = c.is_alphanumeric() || matches!(c, '_' | '-');
        at += c.len_utf8();
    }
    found
}

fn is_of_the_header(line: &Line) -> bool {
    let has = |keyword: &str| keyword_rest(&line.text, keyword).is_some();
    line.text.starts_with(GOAL_KEYWORD)
        || [INPUT, SHARE].into_iter().any(has)
        || is_an_allow(&line.text)
}

fn below_the_header(lines: &[Line]) -> impl Iterator<Item = &Line> {
    let is_the_name = |line: &&Line| keyword_rest(&line.text, PROGRAM).is_some();
    let named = usize::from(lines.first().is_some_and(|line| is_the_name(&line)));
    lines[named..]
        .iter()
        .skip_while(|line| is_of_the_header(line))
}

fn named_in(source: &str, choose: for<'l> fn(&Mention<'l>) -> Option<&'l str>) -> BTreeSet<String> {
    let lines = read_lines(source).unwrap_or_default();
    let mut found = BTreeSet::new();
    for line in below_the_header(&lines) {
        let named = mentions(&line.text);
        found.extend(named.iter().filter_map(choose).map(str::to_owned));
    }
    found
}

pub fn named_parts(source: &str) -> BTreeSet<String> {
    named_in(source, |mention| mention.part())
}

pub fn named_neighbours(source: &str) -> BTreeSet<String> {
    named_in(source, |mention| mention.may_be_a_part())
}

pub(crate) fn uses_parts(source: &str) -> bool {
    let named = named_in(source, |mention| mention.is_a_mark().then_some(WORD));
    !named.is_empty()
}

pub(crate) fn uses_parts_by_others(source: &str) -> bool {
    named_parts(source).iter().any(|name| is_by_others(name))
}

pub(crate) fn node_named<'l>(text: &'l str, scope: &Scope<'_>) -> Option<&'l str> {
    let at_a_comma = |at: usize| text[..at].trim_end().ends_with(',');
    let mut starts = Vec::new();
    let (mut at, mut is_inside_a_word) = (0, false);
    while let Some(c) = text[at..].chars().next() {
        if c == '"' {
            at = after_a_quote(text, at);
            is_inside_a_word = false;
            continue;
        }
        if !is_inside_a_word && at_a_comma(at) {
            starts.push(at);
        }
        is_inside_a_word = c.is_alphanumeric() || matches!(c, '_' | '-');
        at += c.len_utf8();
    }
    starts.into_iter().find_map(|at| {
        let value = after_the_word(&text[at..])?;
        let end = value.find(|c: char| c.is_whitespace() || c == ',');
        let (written, rest) = value.split_at(end.unwrap_or(value.len()));
        let rest = rest.trim_start();
        let word = written
            .trim_start_matches(BEFORE_A_NAME)
            .trim_end_matches(AFTER_A_NAME)
            .trim_end_matches(':');
        let is_alone = word != written || rest.is_empty() || rest.starts_with(',');
        (is_alone && scope.phrases().has_node(word)).then_some(word)
    })
}

pub(crate) fn names_a_part(text: &str, scope: &Scope<'_>) -> Option<String> {
    let named = mentions(text);
    let mut parts = named.iter().filter_map(|mention| {
        let loose = mention.may_be_a_part();
        let known = loose.filter(|name| scope.phrases().has_part(name));
        mention.part().or(known)
    });
    parts.next().map(str::to_owned)
}

fn not_a_part(word: &str) -> String {
    format!(
        "`{word}` is not the name of a part: it is written as ./classify, or as ana/classify when it is by ana, with lowercase letters, digits, `-` and `_`"
    )
}

fn why_there_is_no_part(name: &str, scope: &Scope<'_>) -> String {
    match scope.phrases().part(name) {
        Some(text) if is_program(text) => {
            format!("{name} is a program, not a part: a part starts with To <phrase>")
        }
        Some(_) => format!("{name} is not a part: its first line must read To <phrase>"),
        None => format!(
            "there is no part {name}: write {name}.grus next to the program, or use other words after using to ask a model"
        ),
    }
}

fn check_loose_names(found: &[Mention<'_>], text: &str, scope: &Scope<'_>) -> Result<(), String> {
    let mut named = found.iter().filter(|mention| match mention.named {
        Named::Neighbour(_) => !is_an_action(text, scope),
        _ => true,
    });
    let known = named.find_map(|mention| {
        let name = mention.may_be_a_part()?;
        scope.phrases().has_part(name).then_some(name)
    });
    match known {
        Some(name) => Err(format!(
            "{name} is a part next to the program: to use it, write , using {}; to ask a model instead, use other words",
            path_of(name)
        )),
        None => Ok(()),
    }
}

pub(crate) fn find_call<'l>(line: &'l Line, scope: &Scope<'_>) -> Result<Option<Call<'l>>, String> {
    let text = line.text.as_str();
    let found = mentions(text);
    let marks: Vec<&Mention<'_>> = found.iter().filter(|mention| mention.is_a_mark()).collect();
    let Some(mark) = marks.first() else {
        check_loose_names(&found, text, scope)?;
        return Ok(None);
    };
    let name = match mark.named {
        Named::Path(path) => part_at(path).ok_or_else(|| not_a_part(path))?,
        Named::ByOthers(name) | Named::Loosely(name) | Named::Neighbour(name) => name,
    };
    if scope.is_a_part() {
        return Err(format!(
            "a part cannot use another part: write here what {name} does"
        ));
    }
    if !scope.phrases().has_part(name) {
        return Err(why_there_is_no_part(name, scope));
    }
    let (phrase, marked) = text.split_at(first_mark(text));
    let well_placed = marks.len() == 1 && mark.at == phrase.len() && mark.is_alone;
    let Some(after) = marked.strip_prefix(USING).filter(|_| well_placed) else {
        return Err(SHAPE.to_owned());
    };
    let (path, tail) = after.split_at(first_mark(after));
    if tail.starts_with(AS) {
        return Err(format!(
            "{name} already says the type of what it gives: remove , as"
        ));
    }
    let into = tail.strip_prefix(INTO).map(str::trim);
    let is_read =
        tail.is_empty() || into.is_some_and(|name| !name.is_empty() && !name.contains([' ', ',']));
    let part = part_at(path.trim()).filter(|_| is_read);
    let part = part.ok_or_else(|| SHAPE.to_owned())?;
    Ok(Some(Call { phrase, part, into }))
}
