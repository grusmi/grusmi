use serde::{Deserialize, Serialize};

use crate::exe::Executable;
use crate::{Input, JobId, LogLine};

const AUTHOR: char = '/';

pub fn is_by_others(file: &str) -> bool {
    file.contains(AUTHOR)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unit {
    pub file: String,
    pub after: u32,
    pub lines: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gives: Option<String>,
}

impl Unit {
    pub fn holds(&self, line: u32) -> bool {
        line > self.after && line - self.after <= self.lines
    }

    pub fn is_by_others(&self) -> bool {
        is_by_others(&self.file)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LineTable {
    units: Vec<Unit>,
}

impl LineTable {
    pub fn new(units: Vec<Unit>) -> LineTable {
        LineTable { units }
    }

    pub fn is_empty(&self) -> bool {
        self.units.is_empty()
    }

    pub fn of_job(log: &[LogLine], job: JobId) -> LineTable {
        log.iter()
            .find_map(|line| match line {
                LogLine::Input {
                    input:
                        Input::JobSubmitted {
                            job: known,
                            job_spec,
                        },
                    ..
                } if *known == job => Some(job_spec.executable.line_table.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    pub fn units(&self) -> &[Unit] {
        &self.units
    }

    pub fn find(&self, line: u32) -> Option<(&str, u32)> {
        let unit = self.units.iter().find(|unit| unit.holds(line))?;
        Some((&unit.file, line - unit.after))
    }

    pub fn place(&self, line: u32) -> Option<String> {
        self.find(line).map(|(file, line)| format!("{file}:{line}"))
    }

    pub fn label(&self, line: u32) -> String {
        self.place(line).unwrap_or_else(|| format!("line {line}"))
    }
}

impl Executable {
    pub fn label(&self, line: u32) -> String {
        self.line_table.label(line)
    }
}
