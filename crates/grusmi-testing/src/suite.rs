use grusmi_abi::device::{OpSpec, name_in};
use grusmi_abi::flows::node_of;
use grusmi_lang::{
    Compiler, PartFacts, Parts, Phrases, compile, compile_part, describe_part, unvisited,
};

use crate::casefile::CaseFile;
use crate::check::{
    Compile, Origin, Problem, check_sources, commands, operations, phrases, places_of,
};
use crate::harness::{StepBlock, run_case};
use crate::steps::{StepRef, steps};
use crate::verdict::{Mismatch, judge};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finding {
    Problem(Problem),
    Mismatch(Mismatch),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CaseReport {
    pub case: Option<String>,
    pub findings: Vec<Finding>,
    pub ran: Vec<StepRef>,
    pub blocks: Vec<StepBlock>,
}

impl CaseReport {
    pub fn passed(&self) -> bool {
        self.findings.is_empty()
    }

    fn rejected(case: Option<String>, problems: Vec<Problem>) -> CaseReport {
        CaseReport {
            case,
            findings: problems.into_iter().map(Finding::Problem).collect(),
            ..CaseReport::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgramReport {
    pub cases: Vec<CaseReport>,
    pub warnings: Vec<Problem>,
    pub wrong_file: bool,
}

pub fn test_program(source: &str, cases: Option<&str>, filter: Option<&str>) -> ProgramReport {
    test_program_with(compile, source, cases, filter)
}

pub fn test_program_with(
    compiler: Compiler,
    source: &str,
    cases: Option<&str>,
    filter: Option<&str>,
) -> ProgramReport {
    test_sources(&|phrases| compiler(source, &phrases), cases, filter)
}

pub fn test_folder(
    source: &str,
    parts: &Parts,
    cases: Option<&str>,
    filter: Option<&str>,
) -> ProgramReport {
    let compile = |phrases: Phrases| compile(source, &phrases.with_parts(parts.clone()));
    test_sources(&compile, cases, filter)
}

pub fn test_part(
    name: &str,
    source: &str,
    cases: Option<&str>,
    filter: Option<&str>,
) -> ProgramReport {
    test_sources(
        &|phrases| compile_part(name, source, &phrases),
        cases,
        filter,
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartUse {
    pub facts: PartFacts,
    pub names: Vec<String>,
}

fn another(node: &str) -> String {
    format!("{node}_")
}

fn in_another_node(ops: &[OpSpec], node: &str) -> Vec<OpSpec> {
    let another = another(node);
    let renamed = ops.iter().map(|op| match op.node() == node {
        true => OpSpec {
            name: name_in(&another, &op.name),
            ..op.clone()
        },
        false => op.clone(),
    });
    renamed.collect()
}

pub fn part_use(name: &str, source: &str, cases: &str) -> Result<PartUse, String> {
    let file = CaseFile::parse(cases)?;
    let facts =
        describe_part(name, source, &phrases(Some(&file))?).map_err(|error| error.to_string())?;
    let ops = operations(Some(&file))?;
    let mut names = Vec::new();
    for node in &facts.nodes {
        let phrases = Phrases::new(&in_another_node(&ops, node))?.reaching(|op| {
            let is_renamed = node_of(op) == another(node);
            let known = is_renamed.then(|| name_in(node, op));
            places_of(&file, &ops, known.as_deref().unwrap_or(op))
        });
        if describe_part(name, source, &phrases).is_err() {
            names.push(node.clone());
        }
    }
    Ok(PartUse { facts, names })
}

fn test_sources(compile: Compile<'_>, cases: Option<&str>, filter: Option<&str>) -> ProgramReport {
    let file = match cases.map(CaseFile::parse).transpose() {
        Ok(file) => file,
        Err(message) => {
            return ProgramReport {
                cases: vec![CaseReport::rejected(
                    None,
                    vec![Problem::of_file(None, message)],
                )],
                wrong_file: true,
                ..ProgramReport::default()
            };
        }
    };
    let (of_program, of_file): (Vec<Problem>, Vec<Problem>) = check_sources(compile, file.as_ref())
        .into_iter()
        .partition(|problem| problem.origin == Origin::Program);
    if !of_program.is_empty() {
        return ProgramReport {
            cases: vec![CaseReport::rejected(None, of_program)],
            ..ProgramReport::default()
        };
    }
    let warnings = warnings(compile, file.as_ref());
    let report = file.map(|file| run_file(compile, &file, of_file, filter));
    ProgramReport {
        warnings,
        ..report.unwrap_or_default()
    }
}

fn warnings(compile: Compile<'_>, file: Option<&CaseFile>) -> Vec<Problem> {
    let Ok(phrases) = phrases(file) else {
        return Vec::new();
    };
    let Ok(executable) = compile(phrases.clone()) else {
        return Vec::new();
    };
    let found = unvisited(&executable, &phrases).into_iter();
    found
        .map(|found| Problem::at(&executable, found.line, found.told()))
        .collect()
}

fn run_file(
    compile: Compile<'_>,
    file: &CaseFile,
    problems: Vec<Problem>,
    filter: Option<&str>,
) -> ProgramReport {
    let compiled = phrases(Some(file)).map(compile);
    let Ok(Ok(mut executable)) = compiled else {
        return ProgramReport {
            cases: vec![CaseReport::rejected(None, problems)],
            wrong_file: true,
            ..ProgramReport::default()
        };
    };
    executable.pin_commands(&commands(Some(file)));
    let steps = steps(&executable);
    let (of_cases, of_file): (Vec<Problem>, Vec<Problem>) = problems
        .into_iter()
        .partition(|problem| problem.case.is_some());
    let mut report = ProgramReport::default();
    if !of_file.is_empty() {
        report.wrong_file = true;
        report.cases.push(CaseReport::rejected(None, of_file));
    }
    let chosen = file
        .cases
        .iter()
        .filter(|case| filter.is_none_or(|text| case.name.contains(text)));
    for case in chosen {
        let name = Some(case.name.clone());
        let wrong: Vec<Problem> = of_cases
            .iter()
            .filter(|problem| problem.case == name)
            .cloned()
            .collect();
        if !wrong.is_empty() {
            report.wrong_file = true;
            report.cases.push(CaseReport::rejected(name, wrong));
            continue;
        }
        let outcome = run_case(&executable, &file.nodes, case);
        report.cases.push(CaseReport {
            case: name,
            findings: judge(&case.expect, &outcome, &steps)
                .into_iter()
                .map(Finding::Mismatch)
                .collect(),
            ran: outcome
                .ran
                .iter()
                .filter_map(|line| steps.iter().find(|step| step.line == *line))
                .cloned()
                .collect(),
            blocks: outcome.blocks,
        });
    }
    report
}
