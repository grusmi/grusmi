use grusmi_abi::control::JobStatus;
use grusmi_abi::{Schema, compare_numbers};
use serde_json::{Value, json};

use crate::casefile::{Expect, ExpectedStatus, Selector};
use crate::harness::Outcome;
use crate::steps::{StepRef, find_step};

const WHOLE_SCRIPT: &str = "one reply for each turn and none left over";
const ABLE_TO_START: &str = "a case that can start";
const NOTHING: &str = "nothing";
const A_STEP: &str = "a step of the program";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mismatch {
    pub field: String,
    pub expected: String,
    pub actual: String,
}

impl Mismatch {
    fn new(
        field: impl Into<String>,
        expected: impl Into<String>,
        actual: impl Into<String>,
    ) -> Mismatch {
        Mismatch {
            field: field.into(),
            expected: expected.into(),
            actual: actual.into(),
        }
    }
}

pub fn judge(expect: &Expect, outcome: &Outcome, steps: &[StepRef]) -> Vec<Mismatch> {
    let (field, expected) = if outcome.ran.is_empty() && outcome.status.is_none() {
        ("start", ABLE_TO_START)
    } else {
        ("script", WHOLE_SCRIPT)
    };
    let mut found: Vec<Mismatch> = outcome
        .script_errors
        .iter()
        .map(|error| Mismatch::new(field, expected, error))
        .collect();
    let Some(status) = outcome.status else {
        return found;
    };
    found.extend(judge_status(expect.status, status, outcome));
    found.extend(judge_output(expect, outcome));
    for (field, expected, actual) in [
        ("calls", &expect.calls, &outcome.calls),
        ("told", &expect.told, &outcome.told),
    ] {
        if let Some(expected) = expected.as_ref().filter(|expected| *expected != actual) {
            found.push(Mismatch::new(field, list(expected), list(actual)));
        }
    }
    found.extend(judge_blocks(expect, outcome));
    found.extend(judge_steps(expect, outcome, steps));
    found.extend(judge_files(expect, outcome));
    found
}

fn judge_status(
    expected: ExpectedStatus,
    status: JobStatus,
    outcome: &Outcome,
) -> Option<Mismatch> {
    match (expected, status == JobStatus::Done) {
        (ExpectedStatus::Done, true) | (ExpectedStatus::Failed, false) => None,
        (ExpectedStatus::Failed, true) => Some(Mismatch::new("status", "failed", "done")),
        (ExpectedStatus::Done, false) => {
            let reason = outcome.failure.as_deref().unwrap_or_default();
            Some(Mismatch::new("status", "done", format!("failed: {reason}")))
        }
    }
}

fn judge_output(expect: &Expect, outcome: &Outcome) -> Vec<Mismatch> {
    let mut found = Vec::new();
    let value = outcome.value.as_ref();
    let shown = || value.map_or_else(|| NOTHING.to_owned(), Value::to_string);
    if let Some(expected) = &expect.output
        && !value.is_some_and(|value| same(expected, value))
    {
        found.push(Mismatch::new("output", expected.to_string(), shown()));
    }
    if let Some(part) = &expect.output_contains
        && !value.is_some_and(|value| Schema::render(value).contains(part))
    {
        found.push(Mismatch::new(
            "output_contains",
            json!(part).to_string(),
            shown(),
        ));
    }
    if let Some(part) = &expect.failure_contains
        && !outcome
            .failure
            .as_ref()
            .is_some_and(|failure| failure.contains(part))
    {
        found.push(Mismatch::new(
            "failure_contains",
            json!(part).to_string(),
            outcome
                .failure
                .as_ref()
                .map_or_else(|| NOTHING.to_owned(), |failure| json!(failure).to_string()),
        ));
    }
    found
}

fn judge_blocks(expect: &Expect, outcome: &Outcome) -> Option<Mismatch> {
    let mut expected = expect.blocked.clone();
    let mut actual: Vec<String> = outcome
        .blocks
        .iter()
        .map(|blocked| blocked.block.label())
        .collect();
    expected.sort();
    actual.sort();
    (expected != actual).then(|| Mismatch::new("blocked", list(&expected), list(&actual)))
}

fn judge_steps(expect: &Expect, outcome: &Outcome, steps: &[StepRef]) -> Vec<Mismatch> {
    let check = |field: &'static str, selectors: &[Selector], wanted: bool| -> Vec<Mismatch> {
        selectors
            .iter()
            .filter_map(|selector| match find_step(steps, selector) {
                Err(problem) => Some(Mismatch::new(field, A_STEP, problem)),
                Ok(step) if outcome.ran.contains(&step.line) == wanted => None,
                Ok(step) => Some(Mismatch::new(
                    field,
                    step.to_string(),
                    if wanted { "it did not run" } else { "it ran" },
                )),
            })
            .collect()
    };
    let mut found = check("ran", &expect.ran, true);
    found.extend(check("skipped", &expect.skipped, false));
    found
}

fn judge_files(expect: &Expect, outcome: &Outcome) -> Vec<Mismatch> {
    expect
        .files
        .iter()
        .flat_map(|(prefix, files)| files.iter().map(move |(path, text)| (prefix, path, text)))
        .filter_map(|(prefix, path, text)| {
            let actual = outcome.files.get(&(prefix.clone(), path.clone()));
            (actual != Some(text)).then(|| {
                Mismatch::new(
                    format!("files.{prefix} \"{path}\""),
                    json!(text).to_string(),
                    actual.map_or_else(|| "no file".to_owned(), |text| json!(text).to_string()),
                )
            })
        })
        .collect()
}

fn list(items: &[String]) -> String {
    json!(items).to_string()
}

fn same(expected: &Value, actual: &Value) -> bool {
    match (expected, actual) {
        (Value::Number(expected), Value::Number(actual)) => {
            compare_numbers(expected, actual).is_eq()
        }
        (Value::Array(expected), Value::Array(actual)) => {
            expected.len() == actual.len()
                && expected
                    .iter()
                    .zip(actual)
                    .all(|(expected, actual)| same(expected, actual))
        }
        (Value::Object(expected), Value::Object(actual)) => {
            expected.len() == actual.len()
                && expected.iter().all(|(name, expected)| {
                    actual
                        .get(name)
                        .is_some_and(|actual| same(expected, actual))
                })
        }
        _ => expected == actual,
    }
}
