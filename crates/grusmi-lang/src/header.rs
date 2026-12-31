use grusmi_abi::exe::{Input, Share, references};
use grusmi_abi::{valid_name, valid_variable};

use crate::CompileError;
use crate::allows::{Allow, allow_rest, parse_allow};
use crate::described::described_type;
use crate::images::check_input;
use crate::lines::Line;
use crate::parts::is_part;
use crate::shares::{parse_share, share_rest};
use crate::types::{parse_type, split_as};

pub(crate) const GOAL_KEYWORD: &str = "Goal:";
pub(crate) const PROGRAM: &str = "Program";
const LONGEST_GOAL: usize = 500;
pub(crate) const INPUT: &str = "Input";
const PUBLIC: &str = " (public)";

pub(crate) struct Header {
    pub(crate) name: String,
    pub(crate) goal: Option<String>,
    pub(crate) inputs: Vec<Input>,
    pub(crate) input_lines: Vec<u32>,
    pub(crate) shares: Vec<Share>,
    pub(crate) allows: Vec<Allow>,
}

pub(crate) fn keyword_rest<'a>(text: &'a str, keyword: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(keyword)?;
    if rest.is_empty() {
        Some(rest)
    } else {
        rest.strip_prefix(' ').map(str::trim)
    }
}

fn add_input(
    line: &Line,
    rest: &str,
    inputs: &mut Vec<Input>,
    lines: &mut Vec<u32>,
) -> Result<(), CompileError> {
    require_flat(line)?;
    let input = parse_input(line.number, rest)?;
    if inputs.iter().any(|other| other.name == input.name) {
        return Err(CompileError::new(
            line.number,
            format!("input {} is declared twice", input.name),
        ));
    }
    inputs.push(input);
    lines.push(line.number);
    Ok(())
}

pub(crate) type Inputs<'l> = (Vec<Input>, Vec<u32>, &'l [Line]);

pub(crate) fn parse_inputs(lines: &[Line]) -> Result<Inputs<'_>, CompileError> {
    let (mut inputs, mut numbers) = (Vec::new(), Vec::new());
    let mut index = 0;
    while let Some(line) = lines.get(index) {
        refuse_can(line)?;
        let Some(rest) = keyword_rest(&line.text, INPUT) else {
            break;
        };
        add_input(line, rest, &mut inputs, &mut numbers)?;
        index += 1;
    }
    Ok((inputs, numbers, &lines[index..]))
}

pub(crate) fn parse_header(
    lines: &[Line],
    has_parts_by_others: bool,
) -> Result<(Header, &[Line]), CompileError> {
    let Some(first) = lines.first() else {
        return Err(CompileError::new(1, "the program must start with Program"));
    };
    let name = parse_program(first)?;
    let mut header = Header {
        name,
        goal: None,
        inputs: Vec::new(),
        input_lines: Vec::new(),
        shares: Vec::new(),
        allows: Vec::new(),
    };
    let mut index = 1;
    while let Some(line) = lines.get(index) {
        refuse_can(line)?;
        if let Some(rest) = line.text.strip_prefix(GOAL_KEYWORD) {
            if index != 1 {
                return Err(misplaced_goal(line.number));
            }
            require_flat(line)?;
            header.goal = Some(parse_goal(line.number, rest)?);
        } else if let Some(rest) = keyword_rest(&line.text, INPUT) {
            add_input(line, rest, &mut header.inputs, &mut header.input_lines)?;
        } else if let Some(rest) = share_rest(line) {
            require_flat(line)?;
            header.shares.push(parse_share(line.number, rest)?);
        } else if let Some(rest) = allow_rest(line, has_parts_by_others) {
            require_flat(line)?;
            header.allows.push(parse_allow(line.number, rest)?);
        } else {
            break;
        }
        index += 1;
    }
    Ok((header, &lines[index..]))
}

fn require_flat(line: &Line) -> Result<(), CompileError> {
    if line.depth == 0 {
        Ok(())
    } else {
        Err(CompileError::new(
            line.number,
            "header lines cannot be indented",
        ))
    }
}

pub(crate) fn first_rest<'s>(source: &'s str, keyword: &str) -> Option<&'s str> {
    let first = source.lines().find(|line| !line.trim().is_empty())?;
    keyword_rest(first.trim_end(), keyword)
}

pub(crate) fn program_name(source: &str) -> Option<&str> {
    first_rest(source, PROGRAM).filter(|name| valid_name(name))
}

fn parse_program(line: &Line) -> Result<String, CompileError> {
    let Some(rest) = keyword_rest(&line.text, PROGRAM) else {
        return Err(CompileError::new(
            line.number,
            if is_part(&line.text) {
                "this is a part, not a program: install the program that uses it"
            } else {
                "the program must start with Program"
            },
        ));
    };
    require_flat(line)?;
    if !valid_name(rest) {
        return Err(CompileError::new(
            line.number,
            format!("invalid program name: {rest:?}"),
        ));
    }
    Ok(rest.to_owned())
}

pub(crate) fn refuse_goal(line: &Line) -> Result<(), CompileError> {
    if line.text.starts_with(GOAL_KEYWORD) {
        Err(misplaced_goal(line.number))
    } else {
        Ok(())
    }
}

pub(crate) fn refuse_can(line: &Line) -> Result<(), CompileError> {
    if keyword_rest(&line.text, "Can").is_none() {
        return Ok(());
    }
    Err(CompileError::new(
        line.number,
        "permissions come from the actions of the program; remove Can",
    ))
}

fn misplaced_goal(number: u32) -> CompileError {
    CompileError::new(number, "Goal must appear once, right after Program")
}

fn parse_goal(number: u32, rest: &str) -> Result<String, CompileError> {
    let goal = rest.trim();
    if !(1..=LONGEST_GOAL).contains(&goal.chars().count()) {
        return Err(CompileError::new(
            number,
            format!("a goal needs between 1 and {LONGEST_GOAL} characters"),
        ));
    }
    if let Some(name) = references(goal).first() {
        return Err(CompileError::new(
            number,
            format!("a goal cannot use variables: {{{name}}}"),
        ));
    }
    Ok(goal.to_owned())
}

fn parse_input(number: u32, rest: &str) -> Result<Input, CompileError> {
    let Some((name, description)) = rest.split_once(':') else {
        return Err(CompileError::new(
            number,
            "an input must read Input <name>: <description>",
        ));
    };
    let written = name.trim();
    let public = written.strip_suffix(PUBLIC);
    let name = public.unwrap_or(written);
    if !valid_variable(name) {
        return Err(CompileError::new(
            number,
            format!("invalid input name: {written:?}"),
        ));
    }
    let (description, kind) = split_as(description);
    let description = description.trim();
    let schema = match kind {
        Some(kind) => parse_type(number, kind),
        None => described_type(number, description),
    }?;
    check_input(number, name, &schema)?;
    Ok(Input {
        name: name.to_owned(),
        description: description.to_owned(),
        public: public.is_some(),
        schema,
    })
}
