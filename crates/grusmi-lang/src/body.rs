use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::exe::{Capability, Input, Reference, references};
use grusmi_abi::{Schema, Step, Value, join_with, valid_variable};

use crate::CompileError;
use crate::actions::parse_action;
use crate::agent::{agent_rest, check_shared_changes, parse_agent};
use crate::allows::refuse_allow;
use crate::calls::find_call;
use crate::chooser::Chooser;
use crate::conditions::parse_condition;
use crate::copies::{Copied, check_new_name, not_a_text, refuse_copies};
use crate::header::{keyword_rest, refuse_can, refuse_goal};
use crate::images::{check_bringer, needs_a_look};
use crate::lines::Line;
use crate::linker::Linker;
use crate::loops::{FOR_EACH, loop_rest, parse_loop, refuse_inside};
use crate::phrases::Phrases;
use crate::references::Uses;
use crate::shares::refuse_share;
use crate::types::{options, parse_type, split_as};

const PARALLEL_HEADER: &str = "In parallel:";
const OTHERWISE_HEADER: &str = "Otherwise:";

#[derive(Clone)]
pub(crate) struct Scope<'p> {
    phrases: &'p Phrases,
    inputs: BTreeSet<String>,
    types: BTreeMap<String, Schema>,
    outer: BTreeMap<String, Schema>,
    locked: BTreeSet<String>,
    copied: BTreeMap<String, Copied>,
    in_loop: bool,
    uses: Uses,
    linker: Option<&'p Linker<'p>>,
    chooser: Option<&'p Chooser>,
}

impl<'p> Scope<'p> {
    pub(crate) fn with_inputs(
        inputs: &[Input],
        lines: &[u32],
        phrases: &'p Phrases,
        linker: Option<&'p Linker<'p>>,
    ) -> Self {
        let uses = Uses::default();
        for (input, line) in inputs.iter().zip(lines) {
            uses.declare(&input.name, *line);
        }
        Self {
            phrases,
            inputs: inputs.iter().map(|input| input.name.clone()).collect(),
            types: inputs
                .iter()
                .map(|input| (input.name.clone(), input.schema.clone()))
                .collect(),
            outer: BTreeMap::new(),
            locked: BTreeSet::new(),
            copied: BTreeMap::new(),
            in_loop: false,
            uses,
            linker,
            chooser: None,
        }
    }

    pub(crate) fn choosing(self, chooser: Option<&'p Chooser>) -> Self {
        Self { chooser, ..self }
    }

    pub(crate) fn chooser(&self) -> Option<&'p Chooser> {
        self.chooser
    }

    pub(crate) fn phrases(&self) -> &'p Phrases {
        self.phrases
    }

    pub(crate) fn is_a_part(&self) -> bool {
        self.linker.is_none()
    }

    pub(crate) fn is_in_a_loop(&self) -> bool {
        self.in_loop
    }

    fn has_parts_by_others(&self) -> bool {
        self.linker.is_some_and(Linker::has_parts_by_others)
    }

    pub(crate) fn names(&self) -> BTreeSet<String> {
        self.uses.names()
    }

    pub(crate) fn check_uses(&self) -> Result<(), CompileError> {
        self.uses.check()
    }

    pub(crate) fn read(&self, line: u32, text: &str) -> Result<Vec<String>, CompileError> {
        let names = references(text);
        if let Some(missing) = names.iter().find(|name| self.type_of(name).is_none()) {
            return Err(CompileError::new(
                line,
                format!("{missing} is not defined here"),
            ));
        }
        for name in &names {
            self.uses.mark(name);
        }
        Ok(names.into_iter().map(str::to_owned).collect())
    }

    fn branch(&self) -> Scope<'p> {
        Scope {
            outer: self.types.clone(),
            ..self.clone()
        }
    }

    pub(crate) fn repeated(&self) -> Scope<'p> {
        Scope {
            in_loop: true,
            ..self.clone()
        }
    }

    pub(crate) fn lock(&mut self) {
        self.locked = self.types.keys().cloned().collect();
    }

    pub(crate) fn is_locked(&self, name: &str) -> bool {
        self.locked.contains(name)
    }

    pub(crate) fn use_variable(&self, name: &str) {
        self.uses.mark(name);
    }

    pub(crate) fn type_of(&self, name: &str) -> Option<&Schema> {
        self.types.get(name)
    }

    pub(crate) fn is_a_copy(&self, name: &str) -> bool {
        self.type_of(name) == Some(&Schema::Resource)
    }

    pub(crate) fn folder_of(&self, copy: &str) -> Option<&Copied> {
        self.copied.get(copy)
    }

    pub(crate) fn copied(&mut self, name: &str, from: Copied) {
        self.copied.insert(name.to_owned(), from);
    }

    pub(crate) fn bind(
        &mut self,
        line: u32,
        name: &str,
        schema: Schema,
    ) -> Result<(), CompileError> {
        if !valid_variable(name) {
            return Err(CompileError::new(
                line,
                format!("invalid variable name: {name:?}"),
            ));
        }
        if self.inputs.contains(name) {
            return Err(CompileError::new(
                line,
                format!("into cannot redefine the input {name}"),
            ));
        }
        if self.is_locked(name) {
            return Err(CompileError::new(
                line,
                format!(
                    "{name} already exists outside the loop and an item cannot change it: use another name, or collecting"
                ),
            ));
        }
        check_new_name(name, &schema, self.type_of(name))
            .map_err(|message| CompileError::new(line, message))?;
        if let Some(outer) = self.outer.get(name)
            && *outer != schema
        {
            return Err(CompileError::new(
                line,
                format!(
                    "{name} is {} outside this branch and cannot become {} here",
                    outer.describe(),
                    schema.describe()
                ),
            ));
        }
        self.types.insert(name.to_owned(), schema);
        self.uses.declare(name, line);
        Ok(())
    }

    pub(crate) fn resolve(
        &self,
        line: u32,
        keyword: &str,
        text: &str,
    ) -> Result<(Reference, &Schema), CompileError> {
        let (var, field) = match text.split_once(' ') {
            Some((var, field)) => (var, Some(field.trim())),
            None => (text, None),
        };
        let Some(schema) = self.type_of(var) else {
            return Err(CompileError::new(
                line,
                format!("{keyword} uses {var:?}, which is not defined here"),
            ));
        };
        self.uses.mark(var);
        let schema = match field {
            Some(field) => field_schema(var, schema, field)
                .map_err(|message| CompileError::new(line, message))?,
            None => schema,
        };
        Ok((
            Reference {
                var: var.to_owned(),
                field: field.map(str::to_owned),
            },
            schema,
        ))
    }
}

fn field_schema<'a>(var: &str, schema: &'a Schema, field: &str) -> Result<&'a Schema, String> {
    let Schema::Record(record) = schema else {
        return Err(format!("{var} is {} and has no fields", schema.describe()));
    };
    record
        .fields
        .iter()
        .find(|known| known.name == field)
        .map(|known| &known.schema)
        .ok_or_else(|| {
            let names: Vec<String> = record
                .fields
                .iter()
                .map(|field| field.name.clone())
                .collect();
            format!(
                "{var} has no field {field:?}; it has {}",
                join_with(&names, "and")
            )
        })
}

#[derive(Default)]
pub(crate) struct Returns {
    first: Option<(u32, Schema)>,
}

impl Returns {
    fn add(&mut self, line: u32, schema: Schema) -> Result<(), CompileError> {
        let Some((first, known)) = &mut self.first else {
            self.first = Some((line, schema));
            return Ok(());
        };
        if *known == schema {
            return Ok(());
        }
        if is_textual(known) && is_textual(&schema) {
            *known = Schema::Text;
            return Ok(());
        }
        Err(CompileError::new(
            line,
            format!(
                "this Return gives {} and the one on line {first} gives {}",
                schema.describe(),
                known.describe()
            ),
        ))
    }

    pub(crate) fn output(self, body: &[Step], last_line: u32) -> Result<Schema, CompileError> {
        let Some((line, schema)) = self.first else {
            return Ok(Schema::Text);
        };
        if schema != Schema::Text && !always_returns(body) {
            return Err(CompileError::new(
                last_line,
                format!(
                    "the program returns {} on line {line}, so every path must end in Return",
                    schema.describe()
                ),
            ));
        }
        Ok(schema)
    }
}

fn is_textual(schema: &Schema) -> bool {
    matches!(schema, Schema::Text | Schema::OneOf(_) | Schema::FileName)
}

fn always_returns(body: &[Step]) -> bool {
    match body.last() {
        Some(Step::Return { .. }) => true,
        Some(Step::If {
            then, otherwise, ..
        }) => always_returns(then) && always_returns(otherwise),
        _ => false,
    }
}

pub(crate) fn parse_block(
    lines: &[Line],
    depth: usize,
    scope: &mut Scope<'_>,
    returns: &mut Returns,
) -> Result<Vec<Step>, CompileError> {
    let mut steps = Vec::new();
    let mut index = 0;
    while let Some(line) = lines.get(index) {
        if line.depth != depth {
            return Err(CompileError::new(line.number, "unexpected indentation"));
        }
        if let Some(joined) = parse_call(line, scope)? {
            steps.extend(joined);
            index += 1;
            continue;
        }
        let (step, consumed) = parse_line(&lines[index..], scope, returns)?;
        index += consumed;
        let is_return = matches!(step, Step::Return { .. });
        steps.push(step);
        if is_return && let Some(next) = lines.get(index) {
            return Err(CompileError::new(
                next.number,
                "nothing can follow a Return in the same block",
            ));
        }
    }
    Ok(steps)
}

fn opens_with_a_keyword(text: &str) -> bool {
    text == PARALLEL_HEADER
        || agent_rest(text).is_some()
        || ["Return", "If", "Otherwise", FOR_EACH]
            .iter()
            .any(|keyword| keyword_rest(text, keyword).is_some())
}

fn parse_call(line: &Line, scope: &mut Scope<'_>) -> Result<Option<Vec<Step>>, CompileError> {
    if opens_with_a_keyword(&line.text) {
        return Ok(None);
    }
    let call = find_call(line, scope).map_err(|message| CompileError::new(line.number, message))?;
    match call.zip(scope.linker) {
        Some((call, linker)) => linker.join(&call, line, scope).map(Some),
        None => Ok(None),
    }
}

fn parse_line(
    lines: &[Line],
    scope: &mut Scope<'_>,
    returns: &mut Returns,
) -> Result<(Step, usize), CompileError> {
    let line = &lines[0];
    if let Some(rest) = keyword_rest(&line.text, "Return") {
        if scope.in_loop {
            return Err(refuse_inside(line, "Return"));
        }
        return Ok((parse_return(line.number, rest, scope, returns)?, 1));
    }
    if let Some(rest) = keyword_rest(&line.text, "Decide") {
        return Ok((parse_decide(line.number, rest, scope)?, 1));
    }
    if let Some(rest) = keyword_rest(&line.text, "If") {
        return parse_if(lines, rest, scope, returns);
    }
    if line.text == PARALLEL_HEADER {
        if scope.in_loop {
            return Err(refuse_inside(line, "In parallel"));
        }
        return parse_parallel(lines, scope);
    }
    if let Some(rest) = loop_rest(line) {
        if scope.in_loop {
            return Err(refuse_inside(line, "another loop"));
        }
        return parse_loop(lines, rest, scope);
    }
    if let Some(rest) = agent_rest(&line.text) {
        return parse_agent(lines, rest, scope, None);
    }
    if is_otherwise(line)? {
        return Err(CompileError::new(
            line.number,
            "Otherwise must come right after the block of an If",
        ));
    }
    Ok((parse_work(line, scope, None)?, 1))
}

pub(crate) fn nested_block(lines: &[Line]) -> Result<&[Line], CompileError> {
    let opener = &lines[0];
    let length = lines[1..]
        .iter()
        .take_while(|line| line.depth > opener.depth)
        .count();
    let block = &lines[1..=length];
    let Some(first) = block.first() else {
        return Err(CompileError::new(opener.number, "the block is empty"));
    };
    if first.depth != opener.depth + 1 {
        return Err(CompileError::new(
            first.number,
            "indentation cannot skip a level",
        ));
    }
    Ok(block)
}

fn parse_if(
    lines: &[Line],
    rest: &str,
    scope: &mut Scope<'_>,
    returns: &mut Returns,
) -> Result<(Step, usize), CompileError> {
    let opener = &lines[0];
    let number = opener.number;
    let Some(condition) = rest.strip_suffix(':') else {
        return Err(CompileError::new(number, "If must end with a colon"));
    };
    let condition = parse_condition(number, condition, scope)?;
    let block = nested_block(lines)?;
    let then = parse_block(block, opener.depth + 1, &mut scope.branch(), returns)?;
    let mut consumed = 1 + block.len();
    let mut otherwise = Vec::new();
    if let Some(next) = lines.get(consumed)
        && next.depth == opener.depth
        && is_otherwise(next)?
    {
        let block = nested_block(&lines[consumed..])?;
        otherwise = parse_block(block, opener.depth + 1, &mut scope.branch(), returns)?;
        consumed += 1 + block.len();
    }
    Ok((
        Step::If {
            line: number,
            condition,
            then,
            otherwise,
        },
        consumed,
    ))
}

fn is_otherwise(line: &Line) -> Result<bool, CompileError> {
    if line.text == OTHERWISE_HEADER {
        return Ok(true);
    }
    let keyword = line.text.strip_prefix("Otherwise").is_some_and(|rest| {
        !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '-')
    });
    if keyword {
        return Err(CompileError::new(
            line.number,
            "Otherwise must read Otherwise:",
        ));
    }
    Ok(false)
}

fn parse_return(
    number: u32,
    rest: &str,
    scope: &Scope<'_>,
    returns: &mut Returns,
) -> Result<Step, CompileError> {
    let value = if let Some(quoted) = rest.strip_prefix('"') {
        let Some(text) = quoted.strip_suffix('"') else {
            return Err(CompileError::new(number, "unterminated text in Return"));
        };
        returns.add(number, Schema::Text)?;
        Value::Text(text.to_owned())
    } else {
        let (reference, schema) = scope.resolve(number, "Return", rest)?;
        if *schema == Schema::Image {
            return Err(CompileError::new(number, needs_a_look(&reference.var)));
        }
        if *schema == Schema::Resource {
            return Err(CompileError::new(number, not_a_text(&reference.var)));
        }
        returns.add(number, schema.clone())?;
        Value::Var(reference)
    };
    Ok(Step::Return {
        line: number,
        value,
    })
}

pub(crate) fn needs_a_name(
    line: u32,
    kind: Option<&str>,
    into: Option<&str>,
) -> Result<(), CompileError> {
    if kind.is_some() && into.is_none() {
        return Err(CompileError::new(
            line,
            "a typed result needs a name: write , as <type>, into <name>",
        ));
    }
    Ok(())
}

fn parse_work(
    line: &Line,
    scope: &mut Scope<'_>,
    reading: Option<&Scope<'_>>,
) -> Result<Step, CompileError> {
    match parse_action(line, scope, reading)? {
        Some(action) => Ok(action),
        None => parse_instruction(line, scope, reading),
    }
}

fn parse_instruction(
    line: &Line,
    scope: &mut Scope<'_>,
    reading: Option<&Scope<'_>>,
) -> Result<Step, CompileError> {
    refuse_goal(line)?;
    refuse_can(line)?;
    refuse_share(line)?;
    refuse_allow(line, scope.has_parts_by_others())?;
    let (head, into) = split_into(&line.text);
    let (text, kind) = split_as(head);
    if text.is_empty() {
        return Err(CompileError::new(line.number, "the instruction is empty"));
    }
    let schema = kind.map_or(Ok(Schema::Text), |kind| parse_type(line.number, kind))?;
    needs_a_name(line.number, kind, into)?;
    check_bringer(line.number, &schema, None)?;
    let known = reading.unwrap_or(scope);
    let reads = known.read(line.number, text)?;
    refuse_copies(line.number, &reads, known)?;
    if let Some(name) = into {
        scope.bind(line.number, name, schema.clone())?;
    }
    Ok(Step::Instruct {
        line: line.number,
        text: text.to_owned(),
        schema,
        into: into.map(str::to_owned),
        can: Vec::new(),
        reads,
    })
}

pub(crate) fn permissions(body: &[Step]) -> BTreeSet<Capability> {
    let mut found = BTreeSet::new();
    for step in body {
        match step {
            Step::Instruct { can, .. } | Step::Act { can, .. } | Step::Agent { can, .. } => {
                found.extend(can.iter().cloned());
            }
            Step::If {
                then, otherwise, ..
            } => {
                found.extend(permissions(then));
                found.extend(permissions(otherwise));
            }
            Step::Parallel { branches, .. } => found.extend(permissions(branches)),
            Step::ForEach(repeated) => found.extend(permissions(&repeated.body)),
            Step::Decide { .. } | Step::Return { .. } => {}
        }
    }
    found
}

fn parse_parallel(lines: &[Line], scope: &mut Scope<'_>) -> Result<(Step, usize), CompileError> {
    let opener = &lines[0];
    let block = nested_block(lines)?;
    let mut written: BTreeSet<String> = BTreeSet::new();
    let mut branches = Vec::new();
    let outside = scope.clone();
    let mut index = 0;
    while let Some(line) = block.get(index) {
        if line.depth != opener.depth + 1 {
            return Err(CompileError::new(
                line.number,
                "In parallel cannot contain nested blocks",
            ));
        }
        if is_structured(&line.text) {
            return Err(CompileError::new(
                line.number,
                "In parallel can only contain instructions, actions and agents",
            ));
        }
        let is_an_agent = agent_rest(&line.text).is_some();
        let call = if is_an_agent {
            Ok(None)
        } else {
            find_call(line, scope)
        };
        if let Some(call) = call.map_err(|message| CompileError::new(line.number, message))? {
            return Err(CompileError::new(
                line.number,
                format!(
                    "a part cannot go inside In parallel: use {} before it or after it",
                    call.part
                ),
            ));
        }
        let (step, consumed) = match agent_rest(&line.text) {
            Some(rest) => parse_agent(&block[index..], rest, scope, Some(&outside))?,
            None => (parse_work(line, scope, Some(&outside))?, 1),
        };
        index += consumed;
        check_shared_changes(&branches, &step, line.number, scope.phrases())?;
        if let Step::Instruct {
            into: Some(name), ..
        }
        | Step::Act {
            into: Some(name), ..
        }
        | Step::Agent {
            into: Some(name), ..
        } = &step
            && !written.insert(name.clone())
        {
            return Err(CompileError::new(
                line.number,
                format!("two branches of In parallel write {name}"),
            ));
        }
        branches.push(step);
    }
    Ok((
        Step::Parallel {
            line: opener.number,
            branches,
        },
        1 + block.len(),
    ))
}

fn is_structured(text: &str) -> bool {
    text == PARALLEL_HEADER
        || text == OTHERWISE_HEADER
        || ["Return", "Decide", "If", "Otherwise", FOR_EACH]
            .iter()
            .any(|keyword| keyword_rest(text, keyword).is_some())
}

fn parse_decide(number: u32, rest: &str, scope: &mut Scope<'_>) -> Result<Step, CompileError> {
    let (head, into) = split_into(rest);
    let Some(into) = into else {
        return Err(CompileError::new(
            number,
            "Decide must end with , into <variable>",
        ));
    };
    let Some((question, options_text)) = head.rsplit_once(':') else {
        return Err(CompileError::new(
            number,
            "Decide must read Decide <question>: <options>, into <variable>",
        ));
    };
    let question = question.trim();
    if question.is_empty() {
        return Err(CompileError::new(number, "the Decide question is empty"));
    }
    let options =
        options(options_text.trim()).map_err(|message| CompileError::new(number, message))?;
    let reads = scope.read(number, question)?;
    refuse_copies(number, &reads, scope)?;
    scope.bind(number, into, Schema::OneOf(options.clone()))?;
    Ok(Step::Decide {
        line: number,
        question: question.to_owned(),
        options,
        into: into.to_owned(),
        reads,
    })
}

pub(crate) fn split_into(text: &str) -> (&str, Option<&str>) {
    match text.rsplit_once(", into ") {
        Some((head, word)) if !word.is_empty() && !word.contains(char::is_whitespace) => {
            (head, Some(word))
        }
        _ => (text, None),
    }
}
