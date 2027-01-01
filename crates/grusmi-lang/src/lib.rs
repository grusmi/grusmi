mod actions;
mod agent;
mod allows;
mod body;
mod calls;
mod chooser;
mod conditions;
mod copies;
mod described;
mod header;
mod images;
mod limits;
mod lines;
mod link;
mod linker;
mod loops;
mod named_nodes;
mod parts;
mod phrases;
mod quota;
mod reaching;
mod receivers;
mod references;
mod shares;
pub mod types;
mod unvisited;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use grusmi_abi::exe::Reference;
use grusmi_abi::flows::missing_shares;
use grusmi_abi::{EXE_FORMAT, Executable, LineTable, Schema, Step, Value};

use allows::Allow;
use lines::{Line, read_lines};
use linker::Linker;
use parts::{Returned, check_size, check_visible, read_part};

pub use calls::{named_neighbours, named_parts};
pub use parts::{
    LONGEST_PART, LONGEST_SOURCE, MOST_PARTS, PartFacts, Parts, describe_part, is_part,
    valid_part_name,
};
pub use phrases::Phrases;
pub use shares::settle_shares;
pub use unvisited::unvisited;

pub type Compiler = fn(&str, &Phrases) -> Result<Executable, CompileError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompileError {
    pub file: Option<String>,
    pub line: u32,
    pub message: String,
}

impl CompileError {
    pub(crate) fn new(line: u32, message: impl Into<String>) -> Self {
        Self {
            file: None,
            line,
            message: message.into(),
        }
    }

    fn within(self, file: &str) -> Self {
        Self {
            file: Some(file.to_owned()),
            ..self
        }
    }
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.file {
            Some(file) => write!(f, "{file}:{}: {}", self.line, self.message),
            None => write!(f, "line {}: {}", self.line, self.message),
        }
    }
}

impl std::error::Error for CompileError {}

struct Assembled {
    executable: Executable,
    allows: Vec<Allow>,
    names: BTreeSet<String>,
}

fn assemble(
    lines: &[Line],
    phrases: &Phrases,
    linker: &Linker<'_>,
) -> Result<Assembled, CompileError> {
    let (header, rest) = header::parse_header(lines, linker.has_parts_by_others())?;
    let Some(last) = lines.last() else {
        return Err(CompileError::new(1, "the program is empty"));
    };
    if rest.is_empty() {
        return Err(CompileError::new(last.number, "the program has no body"));
    }
    linker.allow(&header.allows);
    let mut scope =
        body::Scope::with_inputs(&header.inputs, &header.input_lines, phrases, Some(linker));
    let mut returns = body::Returns::default();
    let body = body::parse_block(rest, 0, &mut scope, &mut returns)?;
    let can = body::permissions(&body);
    let output = returns.output(&body, last.number)?;
    scope.check_uses()?;
    let executable = Executable {
        format: EXE_FORMAT,
        name: header.name,
        goal: header.goal,
        can: can.into_iter().collect(),
        shares: header.shares,
        commands: BTreeMap::new(),
        operations: BTreeMap::new(),
        inputs: header.inputs,
        body,
        output,
        line_table: linker.table(),
    };
    let names = scope.names();
    Ok(Assembled {
        executable,
        allows: header.allows,
        names,
    })
}

fn settled(
    assembled: Assembled,
    phrases: &Phrases,
    linker: &Linker<'_>,
) -> Result<Executable, CompileError> {
    let Assembled {
        mut executable,
        allows,
        ..
    } = assembled;
    linker.check_allows(&allows)?;
    settle_shares(&mut executable, phrases)?;
    Ok(executable)
}

pub fn compile(source: &str, phrases: &Phrases) -> Result<Executable, CompileError> {
    check_size(source)?;
    phrases.check_parts(source)?;
    let linker = Linker::new(phrases, source, BTreeSet::new());
    let lines = read_lines(source)
        .and_then(|lines| check_visible(source).map(|()| lines))
        .map_err(|error| linker.placed(error))?;
    let assembled = assemble(&lines, phrases, &linker).map_err(|error| linker.placed(error))?;
    if !linker.has_joined() {
        return settled(assembled, phrases, &linker).map_err(|error| linker.placed(error));
    }
    let linker = Linker::new(phrases, source, assembled.names);
    assemble(&lines, phrases, &linker)
        .and_then(|assembled| settled(assembled, phrases, &linker))
        .map_err(|error| linker.placed(error))
}

pub fn compile_part(
    name: &str,
    source: &str,
    phrases: &Phrases,
) -> Result<Executable, CompileError> {
    let part = read_part(name, source, phrases, None)?;
    let mut body = part.body;
    let output = match part.returned {
        Some(Returned { line, name, schema }) => {
            let value = Value::Var(Reference {
                var: name,
                field: None,
            });
            body.push(Step::Return { line, value });
            schema
        }
        None => Schema::Text,
    };
    let mut executable = Executable {
        format: EXE_FORMAT,
        name: name.rsplit('/').next().unwrap_or(name).to_owned(),
        goal: None,
        can: body::permissions(&body).into_iter().collect(),
        shares: Vec::new(),
        commands: BTreeMap::new(),
        operations: BTreeMap::new(),
        inputs: part.inputs,
        body,
        output,
        line_table: LineTable::default(),
    };
    executable.shares = missing_shares(&executable, &|op| phrases.facts(op));
    Ok(executable)
}
