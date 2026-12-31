use std::fmt;

use grusmi_abi::{Executable, Schema, Step, excerpt};
use grusmi_core::ending::Expects;

use crate::casefile::Selector;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepRef {
    pub line: u32,
    pub text: String,
    pub place: Option<String>,
}

impl fmt::Display for StepRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.place {
            Some(place) => write!(f, "{place} \"{}\"", excerpt(&self.text)),
            None => write!(f, "L{} \"{}\"", self.line, excerpt(&self.text)),
        }
    }
}

impl StepRef {
    fn numbered(&self) -> String {
        match &self.place {
            Some(_) => format!("L{} {self}", self.line),
            None => self.to_string(),
        }
    }
}

pub(crate) struct Detail {
    pub(crate) step: StepRef,
    pub(crate) expects: Expects,
}

pub fn steps(executable: &Executable) -> Vec<StepRef> {
    details(executable)
        .into_iter()
        .map(|detail| detail.step)
        .collect()
}

pub(crate) fn details(executable: &Executable) -> Vec<Detail> {
    let mut found = Vec::new();
    collect(&executable.body, &mut found);
    for Detail { step, .. } in &mut found {
        step.place = executable.line_table.place(step.line);
    }
    found
}

fn collect(body: &[Step], found: &mut Vec<Detail>) {
    for step in body {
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
            }
            | Step::Agent {
                line,
                objective: text,
                schema,
                into,
                ..
            } => found.push(Detail {
                step: StepRef {
                    line: *line,
                    text: text.clone(),
                    place: None,
                },
                expects: Expects {
                    schema: schema.clone(),
                    needs_value: into.is_some(),
                },
            }),
            Step::Decide {
                line,
                question,
                options,
                ..
            } => found.push(Detail {
                step: StepRef {
                    line: *line,
                    text: format!("Decide {question}"),
                    place: None,
                },
                expects: Expects {
                    schema: Schema::OneOf(options.clone()),
                    needs_value: true,
                },
            }),
            Step::If {
                then, otherwise, ..
            } => {
                collect(then, found);
                collect(otherwise, found);
            }
            Step::Parallel { branches, .. } => collect(branches, found),
            Step::ForEach(repeated) => collect(&repeated.body, found),
            Step::Return { .. } => {}
        }
    }
}

fn listed<'a>(steps: impl IntoIterator<Item = &'a StepRef>) -> String {
    steps
        .into_iter()
        .map(StepRef::numbered)
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn find_step<'a>(steps: &'a [StepRef], selector: &Selector) -> Result<&'a StepRef, String> {
    match selector {
        Selector::Line(line) => steps
            .iter()
            .find(|step| step.line == *line)
            .ok_or_else(|| format!("line {line} is not a step; the steps are {}", listed(steps))),
        Selector::Text(text) => {
            let matches: Vec<&StepRef> = steps
                .iter()
                .filter(|step| step.text.starts_with(text))
                .collect();
            match matches.as_slice() {
                [] => Err(format!(
                    "no step starts with \"{text}\"; the steps are {}",
                    listed(steps)
                )),
                [step] => Ok(step),
                _ => Err(format!(
                    "\"{text}\" matches {}; write more of its text or use its line number",
                    listed(matches)
                )),
            }
        }
    }
}
