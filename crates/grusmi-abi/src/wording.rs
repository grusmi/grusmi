use serde::{Deserialize, Serialize};

use crate::exe::{Condition, Executable, Input, Reference, Step, Test, Value};
use crate::{LineTable, Loop, Schema, Unit, is_by_others, join_with};

const MOST_CELLS: usize = 4_000_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Written {
    pub line: u32,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

struct Told {
    owner: u32,
    written: Written,
}

impl Written {
    pub fn new(line: u32, text: String, place: Option<String>) -> Written {
        Written {
            line,
            text,
            place,
            author: None,
        }
    }

    fn told(&self, sign: char) -> String {
        match (&self.place, self.line) {
            (Some(place), _) => format!("{sign} {place}: {}", self.text.trim_start()),
            (None, 0) => format!("{sign} {}", self.text),
            (None, line) => format!("{sign} line {line}: {}", self.text.trim_start()),
        }
    }

    fn is_same(&self, other: &Written) -> bool {
        self.text == other.text && self.author == other.author
    }
}

fn told(executable: &Executable) -> Vec<Told> {
    let mut writer = Writer {
        table: &executable.line_table,
        lines: Vec::new(),
    };
    if let Some(goal) = &executable.goal {
        writer.add(0, 0, format!("Goal: {goal}"));
    }
    for input in &executable.inputs {
        writer.add(0, 0, input_line(input));
    }
    writer.steps(&executable.body, 0);
    writer.lines
}

pub fn instructions(executable: &Executable) -> Vec<Written> {
    let told = told(executable).into_iter();
    told.map(|told| told.written).collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Foreign {
    pub file: String,
    pub after: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gives: Option<String>,
    pub lines: Vec<Written>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allows: Vec<String>,
}

impl Foreign {
    pub fn number(&self, written: &Written) -> Option<u32> {
        let line = written.line.checked_sub(self.after);
        line.filter(|line| *line > 0)
    }
}

fn without_the_indentation(mut lines: Vec<Written>) -> Vec<Written> {
    let depth = |line: &Written| line.text.len() - line.text.trim_start().len();
    let least = lines.iter().map(depth).min().unwrap_or(0);
    for line in &mut lines {
        line.text.drain(..least);
    }
    lines
}

pub fn by_others(
    executable: &Executable,
    allows: impl Fn(&str, &[Step]) -> Vec<String>,
) -> Vec<Foreign> {
    let units = executable.line_table.units().iter();
    let units: Vec<&Unit> = units.filter(|unit| unit.is_by_others()).collect();
    if units.is_empty() {
        return Vec::new();
    }
    let text = told(executable);
    let foreign = units.into_iter().map(|unit| {
        let lines = text.iter().filter(|told| unit.holds(told.owner));
        let lines = lines.map(|told| told.written.clone()).collect();
        let mut steps = Vec::new();
        steps_of(unit, &executable.body, &mut steps);
        Foreign {
            file: unit.file.clone(),
            after: unit.after,
            gets: unit.gets.clone(),
            gives: unit.gives.clone(),
            lines: without_the_indentation(lines),
            allows: allows(&unit.file, &steps),
        }
    });
    foreign.collect()
}

fn steps_of(unit: &Unit, body: &[Step], found: &mut Vec<Step>) {
    for step in body {
        if unit.holds(step.line()) {
            found.push(step.clone());
            continue;
        }
        match step {
            Step::If {
                then, otherwise, ..
            } => {
                steps_of(unit, then, found);
                steps_of(unit, otherwise, found);
            }
            Step::ForEach(repeated) => steps_of(unit, &repeated.body, found),
            Step::Parallel { branches, .. } => steps_of(unit, branches, found),
            Step::Instruct { .. }
            | Step::Act { .. }
            | Step::Agent { .. }
            | Step::Decide { .. }
            | Step::Return { .. } => {}
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reworded {
    pub is_new: bool,
    pub written: Written,
}

impl Reworded {
    pub fn sign(&self) -> char {
        if self.is_new { '+' } else { '-' }
    }

    pub fn told(&self) -> String {
        self.written.told(self.sign())
    }
}

pub fn rewritten(before: &[Written], after: &[Written]) -> Vec<Reworded> {
    let reworded = |is_new: bool| {
        move |written: &Written| Reworded {
            is_new,
            written: written.clone(),
        }
    };
    let is_same = |(old, new): &(&Written, &Written)| old.is_same(new);
    let start = before.iter().zip(after).take_while(is_same).count();
    let (before, after) = (&before[start..], &after[start..]);
    let end = before.iter().rev().zip(after.iter().rev());
    let end = end.take_while(is_same).count();
    let (before, after) = (&before[..before.len() - end], &after[..after.len() - end]);
    let kept = kept(before, after);
    let mut told = Vec::new();
    let (mut old, mut new) = (0, 0);
    let ends = std::iter::once((before.len(), after.len()));
    for (to_old, to_new) in kept.into_iter().chain(ends) {
        told.extend(before[old..to_old].iter().map(reworded(false)));
        told.extend(after[new..to_new].iter().map(reworded(true)));
        (old, new) = (to_old + 1, to_new + 1);
    }
    told
}

fn kept(before: &[Written], after: &[Written]) -> Vec<(usize, usize)> {
    let width = after.len() + 1;
    if (before.len() + 1).saturating_mul(width) > MOST_CELLS {
        return Vec::new();
    }
    let mut longest = vec![0_u32; (before.len() + 1) * width];
    for old in (0..before.len()).rev() {
        for new in (0..after.len()).rev() {
            longest[old * width + new] = if before[old].is_same(&after[new]) {
                longest[(old + 1) * width + new + 1] + 1
            } else {
                longest[(old + 1) * width + new].max(longest[old * width + new + 1])
            };
        }
    }
    let mut kept = Vec::new();
    let (mut old, mut new) = (0, 0);
    while old < before.len() && new < after.len() {
        if before[old].is_same(&after[new]) {
            kept.push((old, new));
            (old, new) = (old + 1, new + 1);
        } else if longest[(old + 1) * width + new] >= longest[old * width + new + 1] {
            old += 1;
        } else {
            new += 1;
        }
    }
    kept
}

fn input_line(input: &Input) -> String {
    let public = if input.public { " (public)" } else { "" };
    let schema = typed(&input.schema);
    format!(
        "Input {}{public}: {}{schema}",
        input.name, input.description
    )
}

fn typed(schema: &Schema) -> String {
    match schema {
        Schema::Text | Schema::Resource => String::new(),
        schema => format!(", as {}", schema.written()),
    }
}

fn result(schema: &Schema, into: Option<&String>) -> String {
    let into = into
        .map(|name| format!(", into {name}"))
        .unwrap_or_default();
    format!("{}{into}", typed(schema))
}

fn reference(reference: &Reference) -> String {
    match &reference.field {
        Some(field) => format!("{} {field}", reference.var),
        None => reference.var.clone(),
    }
}

fn condition(condition: &Condition) -> String {
    let test = match &condition.test {
        Test::Word(word) => word.clone(),
        Test::Flag(true) => "yes".to_owned(),
        Test::Flag(false) => "no".to_owned(),
        Test::Equal(number) => number.to_string(),
        Test::AtLeast(number) => format!("{number} or more"),
    };
    format!("If {} is {test}:", reference(&condition.of))
}

fn loop_line(each: &Loop) -> String {
    let mut text = each.to_string();
    if each.at_once.get() > 1 {
        text.push_str(&format!(", up to {} at once", each.at_once));
    }
    if let Some(quota) = each.messages {
        text.push_str(&format!(", up to {} messages", quota.most));
    }
    if let Some(collect) = &each.collect {
        text.push_str(&format!(
            ", collecting {} into {}",
            collect.var, collect.into
        ));
    }
    text.push(':');
    text
}

struct Writer<'t> {
    table: &'t LineTable,
    lines: Vec<Told>,
}

impl Writer<'_> {
    fn add(&mut self, line: u32, depth: usize, text: String) {
        let text = format!("{}{text}", "  ".repeat(depth));
        let place = self.table.place(line);
        self.push(line, Written::new(line, text, place));
    }

    fn push(&mut self, owner: u32, written: Written) {
        let file = self.table.find(owner).map(|(file, _)| file);
        let author = file.filter(|file| is_by_others(file)).map(str::to_owned);
        self.lines.push(Told {
            owner,
            written: Written { author, ..written },
        });
    }

    fn add_below(&mut self, line: u32, depth: usize, text: &str) {
        let text = format!("{}{text}", "  ".repeat(depth));
        let place = self.table.find(line).map(|(file, _)| file.to_owned());
        self.push(line, Written::new(0, text, place));
    }

    fn steps(&mut self, steps: &[Step], depth: usize) {
        for step in steps {
            self.step(step, depth);
        }
    }

    fn step(&mut self, step: &Step, depth: usize) {
        match step {
            Step::Instruct {
                line,
                text,
                schema,
                into,
                ..
            }
            | Step::Act {
                line,
                text,
                schema,
                into,
                ..
            } => self.add(
                *line,
                depth,
                format!("{text}{}", result(schema, into.as_ref())),
            ),
            Step::Agent {
                line,
                objective,
                can,
                limits,
                schema,
                into,
                ..
            } => {
                let can: Vec<String> = can.iter().map(ToString::to_string).collect();
                let using = join_with(&can, "and");
                let result = result(schema, into.as_ref());
                self.add(
                    *line,
                    depth,
                    format!("Agent using {using}, up to {limits}{result}:"),
                );
                for text in objective.lines() {
                    self.add_below(*line, depth + 1, text);
                }
            }
            Step::Decide {
                line,
                question,
                options,
                into,
                ..
            } => {
                let options = join_with(options, "or");
                self.add(
                    *line,
                    depth,
                    format!("Decide {question}: {options}, into {into}"),
                );
            }
            Step::If {
                line,
                condition: when,
                then,
                otherwise,
            } => {
                self.add(*line, depth, condition(when));
                self.steps(then, depth + 1);
                if !otherwise.is_empty() {
                    self.add_below(*line, depth, "Otherwise:");
                    self.steps(otherwise, depth + 1);
                }
            }
            Step::Parallel { line, branches } => {
                self.add(*line, depth, "In parallel:".to_owned());
                self.steps(branches, depth + 1);
            }
            Step::ForEach(each) => {
                self.add(each.line, depth, loop_line(each));
                self.steps(&each.body, depth + 1);
            }
            Step::Return { line, value } => {
                let value = match value {
                    Value::Var(var) => reference(var),
                    Value::Text(text) => format!("{text:?}"),
                };
                self.add(*line, depth, format!("Return {value}"));
            }
        }
    }
}
