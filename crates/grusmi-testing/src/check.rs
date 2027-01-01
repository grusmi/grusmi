use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use grusmi_abi::command::{Command, RUN_NODE, command_of, operation};
use grusmi_abi::copies::COPY_NODE;
use grusmi_abi::destinations::{Listed, written_destinations};
use grusmi_abi::device::{OpSpec, name_in};
use grusmi_abi::exe::{is_file_op, valid_file_prefix};
use grusmi_abi::flows::{leaks, node_of};
use grusmi_abi::network::HTTP_DRIVER;
use grusmi_abi::{Executable, SYS_EXIT, SYS_REQUEST_HUMAN, SYSCALL_PAIRS, is_syscall};
use grusmi_core::ending::{Ending, Exit, MAX_REPAIRS, judge};
use grusmi_devices::{
    DEFAULT_PREFIX, commands_manifest, copies_manifest, http_manifest, prefixed_files_manifest,
};
use grusmi_lang::{CompileError, Compiler, Phrases, compile};
use url::Url;

use crate::casefile::{
    Case, CaseFile, ExpectedStatus, Files, HttpAnswer, NodeSection, Reply, Turn,
};
use crate::commands::resolved;
use crate::images::check_images;
use crate::simulated::{check_name, manifest};
use crate::steps::{Detail, StepRef, details, find_step};

const HTTP_GET: &str = "http.get";
pub(crate) const DAEMON_PREFIXES: [&str; 4] = ["files", "openai", RUN_NODE, COPY_NODE];

pub(crate) type Nodes = BTreeMap<String, NodeSection>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Program,
    CaseFile,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub origin: Origin,
    pub case: Option<String>,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub message: String,
}

impl Problem {
    fn of_source(error: CompileError) -> Problem {
        Problem {
            file: error.file,
            ..Problem::of_program(Some(error.line), error.message)
        }
    }

    fn of_program(line: Option<u32>, message: String) -> Problem {
        Problem {
            origin: Origin::Program,
            case: None,
            file: None,
            line,
            message,
        }
    }

    pub(crate) fn at(executable: &Executable, line: u32, message: String) -> Problem {
        let found = executable.line_table.find(line);
        let (file, line) = found.map_or((None, line), |(file, line)| (Some(file), line));
        Problem {
            file: file.map(str::to_owned),
            ..Problem::of_program(Some(line), message)
        }
    }

    pub(crate) fn of_file(case: Option<&str>, message: String) -> Problem {
        Problem {
            origin: Origin::CaseFile,
            case: case.map(str::to_owned),
            file: None,
            line: None,
            message,
        }
    }
}

pub(crate) fn commands(file: Option<&CaseFile>) -> BTreeMap<String, Command> {
    file.and_then(|file| resolved(&file.commands).ok())
        .unwrap_or_default()
}

pub(crate) fn sites(nodes: &Nodes) -> Vec<&str> {
    let named = nodes.iter().filter(|(_, section)| section.reaches_sites());
    let named: Vec<&str> = named.map(|(name, _)| name.as_str()).collect();
    if named.is_empty() {
        vec![HTTP_DRIVER]
    } else {
        named
    }
}

fn site_ops(nodes: &Nodes) -> Result<Vec<OpSpec>, String> {
    let mut ops = Vec::new();
    for node in sites(nodes) {
        if node != HTTP_DRIVER {
            check_name(node)?;
        }
        let of_the_site = http_manifest().in_node(node)?.ops;
        if let Some(section) = nodes.get(node) {
            section.check_settings(node, &of_the_site)?;
        }
        ops.extend(of_the_site);
    }
    Ok(ops)
}

pub(crate) fn phrases(file: Option<&CaseFile>) -> Result<Phrases, String> {
    let level_of = |op: &str| {
        file?
            .nodes
            .get(node_of(op))
            .map(NodeSection::confidentiality)
    };
    let ops = operations(file)?;
    Ok(Phrases::new(&ops)?
        .limited(level_of)
        .reaching(|op| places_of(file?, &ops, op)))
}

pub(crate) fn places_of(file: &CaseFile, ops: &[OpSpec], op: &str) -> Option<Listed> {
    let spec = ops.iter().find(|spec| spec.name == op)?;
    let section = file.nodes.get(node_of(op))?;
    Some(section.places(spec))
}

pub(crate) fn operations(file: Option<&CaseFile>) -> Result<Vec<OpSpec>, String> {
    let mut nodes: BTreeSet<&str> = BTreeSet::new();
    let mut simulated: Vec<OpSpec> = Vec::new();
    if let Some(file) = file {
        nodes.extend(file.nodes.keys().map(String::as_str));
        for case in &file.cases {
            let named = case
                .files
                .keys()
                .chain(case.images.keys())
                .chain(case.expect.files.keys());
            nodes.extend(named.map(String::as_str));
        }
    }
    for (node, section) in file.iter().flat_map(|file| &file.nodes) {
        if section.is_simulated() {
            nodes.remove(node.as_str());
            simulated.extend(manifest(node, section)?.ops);
        } else if section.reaches_sites() {
            nodes.remove(node.as_str());
        } else {
            section.check_settings(node, &[])?;
        }
    }
    nodes.retain(|node| valid_file_prefix(node) && !DAEMON_PREFIXES.contains(node));
    if nodes.is_empty() {
        nodes.insert(DEFAULT_PREFIX);
    }
    let ops = nodes
        .into_iter()
        .map(|node| {
            let section = file.and_then(|file| file.nodes.get(node));
            prefixed_files_manifest(node, section.is_none_or(|section| section.confidential))
        })
        .chain([commands_manifest(&commands(file)), copies_manifest()])
        .flat_map(|manifest| manifest.ops)
        .chain(site_ops(file.map_or(&Nodes::new(), |file| &file.nodes))?)
        .chain(simulated)
        .collect();
    Ok(ops)
}

pub fn check(source: &str, file: Option<&CaseFile>) -> Vec<Problem> {
    check_with(compile, source, file)
}

pub fn check_with(compiler: Compiler, source: &str, file: Option<&CaseFile>) -> Vec<Problem> {
    check_sources(&|phrases| compiler(source, &phrases), file)
}

pub(crate) type Compile<'c> = &'c dyn Fn(Phrases) -> Result<Executable, CompileError>;

pub(crate) fn check_sources(compile: Compile<'_>, file: Option<&CaseFile>) -> Vec<Problem> {
    let phrases = match phrases(file) {
        Ok(phrases) => phrases,
        Err(problem) => return vec![Problem::of_file(None, problem)],
    };
    let none = Nodes::new();
    let nodes = file.map_or(&none, |file| &file.nodes);
    match compile(phrases.clone()) {
        Err(error) => vec![Problem::of_source(error)],
        Ok(executable) => {
            let mut problems = check_program(&executable, nodes);
            problems.extend(refused_places(&executable, &phrases));
            problems.extend(
                leaks(&executable, &|op| phrases.facts(op))
                    .into_iter()
                    .map(|leak| Problem::of_program(None, leak)),
            );
            problems.extend(
                file.map(|file| check_file(&executable, file))
                    .unwrap_or_default(),
            );
            problems
        }
    }
}

fn refused_places(executable: &Executable, phrases: &Phrases) -> Vec<Problem> {
    let written = written_destinations(executable, &|op| phrases.facts(op));
    let refused = written.iter().filter_map(|written| {
        let refusal = phrases.refuses(written)?;
        Some(Problem::at(executable, written.line, refusal))
    });
    refused.collect()
}

fn check_program(executable: &Executable, nodes: &Nodes) -> Vec<Problem> {
    executable
        .can
        .iter()
        .filter(|capability| !offered(executable, nodes, &capability.op))
        .map(|capability| {
            Problem::of_program(
                None,
                format!(
                    "no node of a case offers `{}`; a case has file nodes, `{HTTP_GET}`, the nodes with driver = \"http\" and the operations written in [[nodes.<name>.ops]]",
                    capability.op
                ),
            )
        })
        .collect()
}

fn check_file(executable: &Executable, file: &CaseFile) -> Vec<Problem> {
    let mut problems: Vec<Problem> = unused_nodes(executable, &file.nodes)
        .into_iter()
        .map(|message| Problem::of_file(None, message))
        .collect();
    let mut names = BTreeSet::new();
    for case in &file.cases {
        let mut messages = check_case(executable, &file.nodes, case);
        if case.name.trim().is_empty() {
            messages.push("a case needs a name".to_owned());
        }
        if !names.insert(&case.name) {
            messages.push(format!("two cases are named \"{}\"", case.name));
        }
        problems.extend(
            messages
                .into_iter()
                .map(|message| Problem::of_file(Some(&case.name), message)),
        );
    }
    problems
}

fn is_simulated(nodes: &Nodes, name: &str) -> bool {
    nodes.get(name).is_some_and(NodeSection::is_simulated)
}

fn used_nodes(executable: &Executable) -> impl Iterator<Item = &str> {
    let ops = executable.can.iter().map(|capability| &capability.op);
    ops.filter_map(|op| op.split_once('.'))
        .map(|(node, _)| node)
}

pub(crate) fn file_prefixes<'e>(executable: &'e Executable, nodes: &Nodes) -> BTreeSet<&'e str> {
    executable
        .can
        .iter()
        .filter(|capability| is_file_op(&capability.op))
        .filter_map(|capability| capability.op.split_once('.'))
        .map(|(prefix, _)| prefix)
        .filter(|prefix| !DAEMON_PREFIXES.contains(prefix) && !is_simulated(nodes, prefix))
        .collect()
}

fn declares(executable: &Executable, op: &str) -> bool {
    executable.can.iter().any(|capability| capability.op == op)
}

fn may_call(executable: &Executable, syscall: &str) -> bool {
    let brought = SYSCALL_PAIRS
        .iter()
        .any(|(call, pair)| *pair == syscall && declares(executable, call));
    syscall != SYS_EXIT && (brought || declares(executable, syscall))
}

fn simulates(nodes: &Nodes, op: &str) -> bool {
    op.split_once('.').is_some_and(|(node, name)| {
        nodes.get(node).is_some_and(|section| {
            let ops = section.ops.iter();
            ops.map(|known| &known.name)
                .any(|known| known == name || known == op)
        })
    })
}

fn reaches_a_site(nodes: &Nodes, op: &str) -> bool {
    let mut sites = sites(nodes).into_iter();
    sites.any(|node| name_in(node, HTTP_GET) == op)
}

fn offered(executable: &Executable, nodes: &Nodes, op: &str) -> bool {
    let of_a_node = is_file_op(op)
        && op
            .split_once('.')
            .is_some_and(|(prefix, _)| file_prefixes(executable, nodes).contains(prefix));
    let of_the_kernel = is_syscall(op) && may_call(executable, op);
    let of_the_operator = command_of(op).is_some() && declares(executable, op);
    let of_a_copy = node_of(op) == COPY_NODE && declares(executable, op);
    reaches_a_site(nodes, op)
        || simulates(nodes, op)
        || of_a_node
        || of_the_kernel
        || of_the_operator
        || of_a_copy
}

fn check_operation(executable: &Executable, nodes: &Nodes, op: &str) -> Option<String> {
    if offered(executable, nodes, op) {
        return None;
    }
    Some(match op.split_once('.') {
        _ if op == SYS_EXIT => format!("write `result` or `failed` instead of calling `{op}`"),
        _ if is_syscall(op) => format!("the program does not declare `{op}`"),
        Some((node, _)) if is_simulated(nodes, node) => {
            format!("the node `{node}` of the case has no operation `{op}`")
        }
        Some((COPY_NODE, _)) => format!("no agent of the program can call `{op}`"),
        Some((prefix, _)) if is_file_op(op) => unused_node(prefix),
        _ => format!("`{op}` is not an operation of a case"),
    })
}

fn unused_node(prefix: &str) -> String {
    format!("the program uses no file node `{prefix}`")
}

fn unused_nodes(executable: &Executable, nodes: &Nodes) -> Vec<String> {
    let used: BTreeSet<&str> = used_nodes(executable).collect();
    let (others, files): (Vec<_>, Vec<_>) = nodes
        .iter()
        .partition(|(_, section)| section.is_simulated() || section.reaches_sites());
    let of_files = unused_files(executable, nodes, files.into_iter().map(|(name, _)| name));
    others
        .into_iter()
        .filter(|(name, _)| !used.contains(name.as_str()))
        .map(|(name, _)| format!("the program uses no node `{name}`"))
        .chain(of_files)
        .collect()
}

fn unused_files<'a>(
    executable: &Executable,
    nodes: &Nodes,
    named: impl IntoIterator<Item = &'a String>,
) -> Vec<String> {
    let used = file_prefixes(executable, nodes);
    named
        .into_iter()
        .filter(|prefix| !used.contains(prefix.as_str()))
        .map(|prefix| unused_node(prefix))
        .collect()
}

fn check_case(executable: &Executable, nodes: &Nodes, case: &Case) -> Vec<String> {
    let details = details(executable);
    let steps: Vec<StepRef> = details.iter().map(|detail| detail.step.clone()).collect();
    let mut problems = Vec::new();
    problems.extend(executable.read_arguments(&case.inputs).err());
    problems.extend(
        case.confidential
            .iter()
            .filter(|name| !executable.inputs.iter().any(|input| input.name == **name))
            .map(|name| format!("confidential name `{name}` is not an input")),
    );
    problems.extend(check_files(executable, nodes, &case.files));
    problems.extend(check_files(executable, nodes, &case.images));
    problems.extend(check_images(case));
    problems.extend(check_answers(&case.http));
    problems.extend(
        case.answers
            .iter()
            .filter(|answer| !simulates(nodes, &answer.op))
            .map(|answer| {
                format!(
                    "no [[nodes.<name>.ops]] declares `{}`, so it needs no answer",
                    answer.op
                )
            }),
    );
    problems.extend(
        case.commands
            .iter()
            .filter(|answer| !declares(executable, &operation(&answer.name)))
            .map(|answer| format!("the program never runs the command `{}`", answer.name)),
    );
    if !case.operator.is_empty() && !declares(executable, SYS_REQUEST_HUMAN) {
        problems.push("the program never asks the operator".to_owned());
    }
    problems.extend(check_replies(executable, nodes, case, &details, &steps));
    let selected = case.expect.ran.iter().chain(&case.expect.skipped);
    problems.extend(selected.filter_map(|step| find_step(&steps, step).err()));
    problems.extend(check_files(executable, nodes, &case.expect.files));
    problems
}

fn check_replies(
    executable: &Executable,
    nodes: &Nodes,
    case: &Case,
    details: &[Detail],
    steps: &[StepRef],
) -> Vec<String> {
    let mut problems = Vec::new();
    let mut last: BTreeMap<u32, &Reply> = BTreeMap::new();
    let mut results: BTreeMap<u32, usize> = BTreeMap::new();
    for reply in &case.replies {
        match find_step(steps, &reply.step) {
            Ok(step) => {
                last.insert(step.line, reply);
                if matches!(reply.turn, Turn::Done { .. }) {
                    *results.entry(step.line).or_default() += 1;
                }
            }
            Err(problem) => problems.push(problem),
        }
        if let Turn::Calls(calls) = &reply.turn {
            problems.extend(
                calls
                    .iter()
                    .filter_map(|call| check_operation(executable, nodes, &call.op)),
            );
        }
    }
    problems.extend(details.iter().filter_map(|detail| {
        let Turn::Done { result, .. } = &last.get(&detail.step.line)?.turn else {
            return None;
        };
        let exhausts_repairs = results[&detail.step.line] > usize::from(MAX_REPAIRS);
        if exhausts_repairs && case.expect.status == ExpectedStatus::Failed {
            return None;
        }
        let exit = Exit {
            has_outcome: true,
            failed: false,
            result: result.clone(),
            reason: String::new(),
            despite: Vec::new(),
        };
        match judge(&detail.expects, &[], &exit) {
            Ending::Repair(problem) => Some(format!("{}: {problem}", detail.step)),
            Ending::Done(_) | Ending::Failed(_) => None,
        }
    }));
    problems
}

pub(crate) fn is_inside(path: &str) -> bool {
    path.split('/')
        .all(|segment| !matches!(segment, "" | "." | "..") && !segment.contains('\0'))
}

fn check_files(executable: &Executable, nodes: &Nodes, files: &Files) -> Vec<String> {
    let mut problems = unused_files(executable, nodes, files.keys());
    problems.extend(
        files
            .values()
            .flat_map(|files| files.keys())
            .filter(|path| !is_inside(path))
            .map(|path| format!("\"{path}\" must be a relative path without `.` or `..`")),
    );
    problems.extend(files.values().flat_map(|files| {
        files.keys().flat_map(move |file| {
            files
                .keys()
                .filter(move |inside| Path::new(inside).starts_with(file) && *inside != file)
                .map(move |inside| {
                    format!("\"{file}\" cannot be a file and the folder of \"{inside}\"")
                })
        })
    }));
    problems
}

pub(crate) fn web_url(text: &str) -> Result<Url, String> {
    Url::parse(text)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .ok_or_else(|| format!("\"{text}\" is not an http or https url"))
}

fn check_answers(answers: &[HttpAnswer]) -> Vec<String> {
    let mut problems = Vec::new();
    let mut seen = BTreeSet::new();
    for answer in answers {
        match web_url(&answer.url) {
            Ok(url) if !seen.insert(url.clone()) => {
                problems.push(format!("two answers are written for \"{url}\""));
            }
            Ok(_) => {}
            Err(problem) => problems.push(problem),
        }
        if !(100..=999).contains(&answer.status) {
            problems.push(format!("{} is not an http status", answer.status));
        }
    }
    problems
}
