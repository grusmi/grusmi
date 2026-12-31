use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::command::RUN_NODE;
use grusmi_abi::copies::COPY_NODE;
use grusmi_abi::exe::{Input, Piece, Reference, reference_spans};
use grusmi_abi::flows::node_of;
use grusmi_abi::{Schema, Step, Value, is_syscall, valid_name, with_the_misleading};

use crate::CompileError;
use crate::actions::{first_mark, pieces};
use crate::allows::{ALLOW, Asked, asked_by, is_an_allow};
use crate::body::{Returns, Scope, parse_block, permissions};
use crate::chooser::Chooser;
use crate::header::{GOAL_KEYWORD, PROGRAM, first_rest, keyword_rest, parse_inputs};
use crate::lines::{Line, count_lines, read_lines};
use crate::phrases::Phrases;
use crate::shares::SHARE;

pub type Parts = BTreeMap<String, String>;

pub const MOST_PARTS: usize = 64;
pub const LONGEST_PART: usize = 64 * 1024;
pub const LONGEST_SOURCE: usize = 1024 * 1024;
pub(crate) const MOST_LINES: u32 = 100_000;
const TO: &str = "To";

pub fn valid_part_name(name: &str) -> bool {
    match name.split_once('/') {
        Some((author, part)) => valid_name(author) && valid_name(part),
        None => valid_name(name),
    }
}

pub fn is_part(source: &str) -> bool {
    first_rest(source, TO).is_some()
}

pub(crate) fn is_program(source: &str) -> bool {
    first_rest(source, PROGRAM).is_some()
}

pub(crate) struct Part {
    pub(crate) shown: String,
    pub(crate) inputs: Vec<Input>,
    pub(crate) names: BTreeSet<String>,
    pub(crate) body: Vec<Step>,
    pub(crate) returned: Option<Returned>,
    pub(crate) lines: u32,
    pub(crate) asked: Vec<Asked>,
    phrase: Vec<Piece>,
}

pub(crate) struct Returned {
    pub(crate) line: u32,
    pub(crate) name: String,
    pub(crate) schema: Schema,
}

impl Part {
    pub(crate) fn given(&self, written: &str) -> Option<Vec<(&Input, String)>> {
        let written = pieces(written).ok()?;
        if written.len() != self.phrase.len() {
            return None;
        }
        let mut given = Vec::new();
        for (known, written) in self.phrase.iter().zip(written) {
            match (known, written) {
                (Piece::Text(known), Piece::Text(written)) if *known == written => {}
                (Piece::Var(name), Piece::Var(variable)) => {
                    let input = self.inputs.iter().find(|input| input.name == *name)?;
                    given.push((input, variable));
                }
                _ => return None,
            }
        }
        Some(given)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartFacts {
    pub phrase: String,
    pub returns: bool,
    pub allows: Vec<String>,
    pub nodes: BTreeSet<String>,
}

pub fn describe_part(
    name: &str,
    source: &str,
    phrases: &Phrases,
) -> Result<PartFacts, CompileError> {
    let part = read_part(name, source, phrases, None)?;
    let uses = permissions(&part.body);
    let of_a_node = |op: &String| !is_syscall(op) && ![COPY_NODE, RUN_NODE].contains(&node_of(op));
    let nodes = uses.iter().map(|used| &used.op).filter(|op| of_a_node(op));
    let nodes = nodes.map(|op| node_of(op).to_owned()).collect();
    let mut allows: Vec<String> = Vec::new();
    for asked in part.asked {
        if !allows.contains(&asked.allow) {
            allows.push(asked.allow);
        }
    }
    Ok(PartFacts {
        phrase: part.shown,
        returns: part.returned.is_some(),
        allows,
        nodes,
    })
}

fn capitalized(phrase: &str) -> String {
    let mut letters = phrase.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

pub(crate) fn check_visible(source: &str) -> Result<(), CompileError> {
    for (line, number) in source.lines().zip(1u32..) {
        let hidden = with_the_misleading(line).find(|(c, hides)| *hides && *c != '\t');
        if let Some((hidden, _)) = hidden {
            return Err(CompileError::new(
                number,
                format!(
                    "this line has a character that nobody can see (U+{:04X}): remove it",
                    u32::from(hidden)
                ),
            ));
        }
    }
    Ok(())
}

pub(crate) fn check_size(source: &str) -> Result<(), CompileError> {
    let refuse = |message: String| Err(CompileError::new(1, message));
    if source.len() > LONGEST_SOURCE {
        return refuse(format!("a program has at most {LONGEST_SOURCE} bytes"));
    }
    if count_lines(source) > MOST_LINES {
        return refuse(format!("a program has at most {MOST_LINES} lines"));
    }
    Ok(())
}

pub(crate) fn check_length(source: &str) -> Result<(), CompileError> {
    if source.len() <= LONGEST_PART {
        return Ok(());
    }
    let message = format!("a part has at most {LONGEST_PART} bytes");
    Err(CompileError::new(1, message))
}

fn read_phrase(line: &Line) -> Result<(String, Vec<Piece>), CompileError> {
    let refuse = |message: String| CompileError::new(line.number, message);
    let Some(rest) = keyword_rest(&line.text, TO) else {
        return Err(refuse(
            "the first line of a part must read To <phrase>, such as To classify {message}"
                .to_owned(),
        ));
    };
    if line.depth > 0 {
        return Err(refuse("header lines cannot be indented".to_owned()));
    }
    if !rest.starts_with(char::is_alphabetic) {
        return Err(refuse("the phrase of a part starts with a word".to_owned()));
    }
    if rest.contains(['"', ',', ':']) || first_mark(rest) < rest.len() {
        return Err(refuse(
            "the phrase of a part can only have words and holes such as {message}".to_owned(),
        ));
    }
    let shown = capitalized(rest);
    let phrase = pieces(&shown).map_err(refuse)?;
    Ok((shown, phrase))
}

fn check_holes(
    shown: &str,
    inputs: &[Input],
    lines: &[u32],
    first: u32,
) -> Result<(), CompileError> {
    let mut holes: Vec<&str> = Vec::new();
    for (hole, _) in reference_spans(shown) {
        if holes.contains(&hole) {
            return Err(CompileError::new(
                first,
                format!("the phrase of the part repeats {{{hole}}}"),
            ));
        }
        if !inputs.iter().any(|input| input.name == hole) {
            return Err(CompileError::new(
                first,
                format!("{{{hole}}} needs a line below: Input {hole}: <what it is>"),
            ));
        }
        holes.push(hole);
    }
    let unnamed = inputs
        .iter()
        .zip(lines)
        .find(|(input, _)| !holes.contains(&input.name.as_str()));
    match unnamed {
        Some((input, line)) => Err(CompileError::new(
            *line,
            format!(
                "input {0} is not in the phrase of the part: write {{{0}}} in it",
                input.name
            ),
        )),
        None => Ok(()),
    }
}

fn refuse_lines_of_a_program(lines: &[Line]) -> Result<(), CompileError> {
    for line in lines {
        let of_a_program = [SHARE, PROGRAM]
            .into_iter()
            .find(|keyword| keyword_rest(&line.text, keyword).is_some())
            .or_else(|| is_an_allow(&line.text).then_some(ALLOW))
            .or_else(|| {
                line.text
                    .starts_with(GOAL_KEYWORD)
                    .then(|| GOAL_KEYWORD.trim_end_matches(':'))
            });
        if let Some(keyword) = of_a_program {
            return Err(CompileError::new(
                line.number,
                format!("a part cannot have lines of {keyword}: only the program that uses it can"),
            ));
        }
    }
    Ok(())
}

fn misplaced_return(body: &[Step]) -> Option<u32> {
    body.iter().find_map(|step| match step {
        Step::Return { line, .. } => Some(*line),
        Step::If {
            then, otherwise, ..
        } => misplaced_return(then).or_else(|| misplaced_return(otherwise)),
        _ => None,
    })
}

fn take_return(
    body: &mut Vec<Step>,
    inputs: &[Input],
    scope: &Scope<'_>,
) -> Result<Option<Returned>, CompileError> {
    let last = match body.last() {
        Some(Step::Return { line, value }) => Some((*line, value.clone())),
        _ => None,
    };
    if last.is_some() {
        body.pop();
    }
    if let Some(line) = misplaced_return(body) {
        return Err(CompileError::new(
            line,
            "a part has only one Return, and it is its last line",
        ));
    }
    let Some((line, value)) = last else {
        return Ok(None);
    };
    let name = match value {
        Value::Var(Reference { var, field: None })
            if !inputs.iter().any(|input| input.name == var) =>
        {
            var
        }
        _ => {
            return Err(CompileError::new(
                line,
                "a part returns a whole variable that one of its lines creates",
            ));
        }
    };
    let schema = scope.type_of(&name).cloned().unwrap_or(Schema::Text);
    Ok(Some(Returned { line, name, schema }))
}

pub(crate) fn read_part(
    name: &str,
    source: &str,
    phrases: &Phrases,
    chooser: Option<&Chooser>,
) -> Result<Part, CompileError> {
    check_length(source)?;
    let lines = read_lines(source)?;
    check_visible(source)?;
    let Some((first, rest)) = lines.split_first() else {
        return Err(CompileError::new(1, "the part is empty"));
    };
    let (shown, phrase) = read_phrase(first)?;
    refuse_lines_of_a_program(rest)?;
    let (inputs, input_lines, rest) = parse_inputs(rest)?;
    if let Some((input, line)) = inputs
        .iter()
        .zip(&input_lines)
        .find(|(input, _)| input.public)
    {
        return Err(CompileError::new(
            *line,
            format!(
                "a part cannot make {} public: only the program says which of its inputs are",
                input.name
            ),
        ));
    }
    check_holes(&shown, &inputs, &input_lines, first.number)?;
    if rest.is_empty() {
        let last = lines.last().map_or(first.number, |line| line.number);
        return Err(CompileError::new(last, "the part has no steps"));
    }
    let mut scope = Scope::with_inputs(&inputs, &input_lines, phrases, None).choosing(chooser);
    let mut body = parse_block(rest, 0, &mut scope, &mut Returns::default())?;
    let returned = take_return(&mut body, &inputs, &scope)?;
    if body.is_empty() {
        return Err(CompileError::new(first.number, "the part has no steps"));
    }
    scope.check_uses()?;
    Ok(Part {
        shown,
        inputs,
        names: scope.names(),
        asked: asked_by(name, &body, phrases),
        body,
        returned,
        lines: count_lines(source),
        phrase,
    })
}
