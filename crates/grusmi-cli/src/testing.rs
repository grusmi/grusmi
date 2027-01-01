use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use grusmi_lang::is_part;
use grusmi_testing::{CaseReport, Finding, Problem, ProgramReport, test_folder, test_part};
use serde_json::{Value, json};

use crate::error::Failure;
use crate::folder::{Sources, read_program};
use crate::live::{printable, shown};
use crate::output::{print_text, print_value};
use crate::reading::{read_data, read_source};
use crate::source::{EXTENSIONS, is_source};

const CASES: &str = "test.toml";
const BUILD_FOLDER: &str = "target";

pub(crate) const FORMAT: &str = "\
The cases of customers.grus live next to it, in customers.test.toml:

  [[case]]
  name = \"a complaint reaches the operator\"
  inputs = { file = \"ana.txt\" }
  confidential = []                        # public inputs that this case keeps secret

  [case.files.fs]                          # files of the node `fs`
  \"inbox/ana.txt\" = \"The flour was wet\"

  [[case.reply]]                           # one turn of a model; an action needs none
  step = \"Decide what\"                     # start of the text of a step, or its line
  result = \"complaint\"

  [[case.reply]]
  step = \"Write a short\"
  result = \"Sorry, Ana\"                    # or: failed = \"why\"
  despite = []                             # blocked operations it did without

  [case.expect]                            # not written: `done`, and nothing blocked
  status = \"done\"                          # or \"failed\"
  output = \"Sorry, Ana\"                    # also: output_contains, failure_contains
  calls = [\"fs.read inbox/ana.txt\", \"fs.write replies/ana.txt\"]
                                           # everything that reached a device, in order
  told = [\"The flour was wet\"]             # everything the operator was told, in order
  blocked = []                             # every operation the kernel blocked
  ran = [\"Read inbox\"]                     # also: skipped

  [case.expect.files.fs]                   # what a file holds at the end
  \"replies/ana.txt\" = \"Sorry, Ana\"

A part of a program has its own cases too: those of classify.grus live in
classify.test.toml, and `inputs` gives the values that the line would give it.

A case also says what a site, a command and a person answer, only if its program uses them:

  [[case.http]]                            # what a url answers
  url = \"https://api.example.com/\"
  body = \"hello\"

  [nodes.metrics]                          # once, if the node of the site is not `http`
  driver = \"http\"
  settings = { hosts = \"api.example.com\" } # where it goes; without it, anywhere

  [[case.command]]                         # what a command answers, in order
  name = \"compare\"                         # declared once with [commands.compare]
  output = \"orders fell\"                   # also: errors, and code when it is not 0

  [[case.operator]]                        # what a person answers to Ask the operator
  reply = \"the 3rd of May\"
  public = false                           # it is confidential unless this says true

A reply can also be `calls = [{ op = \"fs.write\", path = \"a.txt\", content = \"x\" }]`: a
turn that uses tools. Only an agent has them, and each call spends one of its actions;
what a step does not have is blocked, and `blocked` names it.

The images of a node go in `[case.images.fs]`, each one in base64.

A driver of your own is simulated: the file says its operations and each case, what they
answer. The answers of an operation are used in order, one per call. When a line writes
where it goes, `settings = { site = \"docs.example\" }` in its node says which places it
has, with the key of the real node, and the line finds its node by them as in the daemon.

  [nodes.game]                             # confidential = false makes it public
  [[nodes.game.ops]]
  name = \"place\"                           # game.place
  class = \"change\"                         # observe, change, execute, emit or commit
  mode = \"play\"                            # what `Agent using game to play` needs
  phrases = [\"Place a mark in {cell}\"]     # also: destinations, parameters, exports

  [[case.answer]]
  op = \"game.place\"
  text = \"You placed X in 5\"               # or: error = \"cell 5 is taken\"

Actions run on the files, the urls and the operator of the case.
A file node is confidential unless [nodes.fs] says `confidential = false`.
[commands.compare] takes phrase, result and confidential, as in daemon.toml.
It exits with 0 if every case passes, 1 if one fails or a program does not compile,
and 2 if a case file is wrong or there is nothing to test.";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    program: PathBuf,
    cases: Option<PathBuf>,
}

#[derive(Default)]
struct Totals {
    passed: usize,
    failed: usize,
    without_cases: usize,
    has_parts: bool,
    wrong_files: usize,
}

fn unreadable(path: &Path, error: &std::io::Error) -> Failure {
    Failure::usage(format!("cannot read `{}`: {error}", shown(path)))
}

fn not_plain(path: &Path) -> Failure {
    Failure::usage(format!("`{}` is not a plain file", shown(path)))
}

fn target(program: PathBuf) -> Result<Target, Failure> {
    let cases = program.with_extension(CASES);
    let cases = match cases.symlink_metadata() {
        Ok(metadata) if metadata.is_file() => Some(cases),
        Ok(_) => return Err(not_plain(&cases)),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(unreadable(&cases, &error)),
    };
    Ok(Target { program, cases })
}

fn is_case_file(name: &OsStr) -> bool {
    name.to_string_lossy().ends_with(&format!(".{CASES}"))
}

fn check_owner(cases: &Path) -> Result<(), Failure> {
    let name = cases.to_string_lossy();
    let stem = name.strip_suffix(CASES).unwrap_or(&name);
    let owners = EXTENSIONS.map(|extension| PathBuf::from(format!("{stem}{extension}")));
    let kinds = owners.each_ref().map(|owner| {
        owner
            .symlink_metadata()
            .map(|metadata| metadata.file_type())
    });
    let link = owners
        .iter()
        .zip(&kinds)
        .find(|(_, kind)| kind.as_ref().is_ok_and(fs::FileType::is_symlink));
    let files = kinds.iter().flatten().filter(|kind| kind.is_file()).count();
    let problem = match (files, link) {
        (1, _) => return Ok(()),
        (0, Some((program, _))) => format!(
            "`{}` has cases but `{}` is a link, which a folder search does not follow; name the program itself",
            shown(cases),
            shown(program)
        ),
        (0, None) => format!(
            "`{}` has cases but there is no `{}`",
            shown(cases),
            shown(&owners[0])
        ),
        _ => format!(
            "`{}` has cases for both `{}` and `{}`; keep one of them, or name the program itself",
            shown(cases),
            shown(&owners[0]),
            shown(&owners[1])
        ),
    };
    Err(Failure::usage(problem))
}

fn walk(folder: &Path, found: &mut Vec<Target>) -> Result<(), Failure> {
    let mut entries = fs::read_dir(folder)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|error| unreadable(folder, &error))?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name();
        let path = folder
            .strip_prefix(".")
            .map_or_else(|_| entry.path(), |inside| inside.join(&name));
        let kind = entry
            .file_type()
            .map_err(|error| unreadable(&path, &error))?;
        let hidden = name.as_encoded_bytes().starts_with(b".");
        if hidden {
            continue;
        }
        if is_case_file(&name) {
            if !kind.is_file() {
                return Err(not_plain(&path));
            }
            check_owner(&path)?;
        } else if kind.is_dir() && name != BUILD_FOLDER {
            walk(&path, found)?;
        } else if kind.is_file() && is_source(&path) {
            found.push(target(path)?);
        }
    }
    Ok(())
}

fn place(program: &Path) -> Result<PathBuf, Failure> {
    let folder = program
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let folder = folder
        .canonicalize()
        .map_err(|error| unreadable(folder, &error))?;
    Ok(folder.join(program.file_name().unwrap_or_default()))
}

fn discover(paths: &[PathBuf]) -> Result<Vec<Target>, Failure> {
    let mut found = Vec::new();
    for path in paths {
        let metadata = fs::metadata(path).map_err(|error| unreadable(path, &error))?;
        if metadata.is_dir() {
            walk(path, &mut found)?;
        } else if is_source(path) {
            found.push(target(path.clone())?);
        } else {
            return Err(Failure::usage(format!(
                "`{}` is not a program (.grus or .g) or a folder",
                shown(path)
            )));
        }
    }
    let mut unique: Vec<Target> = Vec::new();
    let mut seen = BTreeSet::new();
    for target in found {
        if seen.insert(place(&target.program)?) {
            unique.push(target);
        }
    }
    if unique.is_empty() {
        let places: Vec<String> = paths
            .iter()
            .map(|path| format!("`{}`", shown(path)))
            .collect();
        return Err(Failure::usage(format!(
            "there is no program (.grus or .g) in {}",
            places.join(", ")
        )));
    }
    Ok(unique)
}

fn placed(problem: &Problem) -> String {
    match (&problem.file, problem.line) {
        (Some(file), Some(line)) => format!("{file}:{line}: {}", problem.message),
        (None, Some(line)) => format!("line {line}: {}", problem.message),
        (_, None) => problem.message.clone(),
    }
}

fn finding_lines(finding: &Finding) -> Vec<String> {
    match finding {
        Finding::Problem(problem) => vec![placed(problem)],
        Finding::Mismatch(mismatch) => vec![
            mismatch.field.clone(),
            format!("  expected {}", mismatch.expected),
            format!("  actual   {}", mismatch.actual),
        ],
    }
}

fn case_lines(target: &Target, report: &CaseReport) -> Vec<String> {
    let mark = if report.passed() { '✓' } else { '✗' };
    let program = target.program.display();
    let mut details: Vec<String> = report.findings.iter().flat_map(finding_lines).collect();
    if report.passed() {
        details.clear();
    } else if !report.ran.is_empty() {
        let ran: Vec<String> = report.ran.iter().map(ToString::to_string).collect();
        details.push(format!("ran {}", ran.join(", ")));
        details.extend(report.blocks.iter().map(|blocked| {
            let place = blocked.place.clone();
            let place = place.unwrap_or_else(|| format!("L{}", blocked.line));
            format!("blocked at {place}: {}", blocked.block.describe())
        }));
    }
    let title = match (&report.case, details.as_slice()) {
        (Some(case), _) => format!("{mark} {program}: {case}"),
        (None, [_]) => {
            let problem = details.remove(0);
            format!("{mark} {program}: {problem}")
        }
        (None, _) => format!("{mark} {program}"),
    };
    std::iter::once(title)
        .chain(details.into_iter().map(|line| format!("  {line}")))
        .collect()
}

fn problem_json(problem: &Problem) -> Value {
    let mut told = json!({ "line": problem.line, "message": problem.message });
    if let Some(file) = &problem.file {
        told["file"] = json!(file);
    }
    told
}

fn warning_json(target: &Target, warning: &Problem) -> Value {
    let mut told = problem_json(warning);
    told["event"] = json!("warning");
    told["program"] = json!(target.program.display().to_string());
    told
}

fn finding_json(finding: &Finding) -> Value {
    match finding {
        Finding::Problem(problem) => problem_json(problem),
        Finding::Mismatch(mismatch) => json!({
            "field": mismatch.field,
            "expected": mismatch.expected,
            "actual": mismatch.actual,
        }),
    }
}

fn case_json(target: &Target, report: &CaseReport) -> Value {
    json!({
        "event": "case",
        "program": target.program.display().to_string(),
        "case": report.case,
        "ok": report.passed(),
        "problems": report.findings.iter().map(finding_json).collect::<Vec<_>>(),
    })
}

fn print_report(
    target: &Target,
    report: &ProgramReport,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    for case in &report.cases {
        if json {
            print_value(out, case_json(target, case))?;
            continue;
        }
        for line in case_lines(target, case) {
            print_text(out, &printable(&line))?;
        }
    }
    for warning in &report.warnings {
        if json {
            print_value(out, warning_json(target, warning))?;
            continue;
        }
        let line = format!("! {}: {}", target.program.display(), placed(warning));
        print_text(out, &printable(&line))?;
    }
    Ok(())
}

fn print_totals(totals: &Totals, json: bool, out: &mut impl Write) -> Result<(), Failure> {
    if json {
        return print_value(
            out,
            json!({
                "event": "summary",
                "passed": totals.passed,
                "failed": totals.failed,
                "without_cases": totals.without_cases,
            }),
        );
    }
    let kind = if totals.has_parts { "file" } else { "program" };
    let rest = match totals.without_cases {
        0 => String::new(),
        1 => format!(", 1 {kind} without cases"),
        count => format!(", {count} {kind}s without cases"),
    };
    print_text(
        out,
        &format!("{} passed, {} failed{rest}", totals.passed, totals.failed),
    )
}

pub(crate) fn run(
    paths: &[PathBuf],
    filter: Option<&str>,
    json: bool,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let targets = discover(paths)?;
    let mut totals = Totals::default();
    for target in &targets {
        if filter.is_some() && target.cases.is_none() {
            continue;
        }
        let source = read_source(&target.program)?;
        let cases = target.cases.as_deref().map(read_data).transpose()?;
        let is_part = is_part(&source);
        let report = if is_part {
            let name = target.program.file_stem().unwrap_or_default();
            test_part(&name.to_string_lossy(), &source, cases.as_deref(), filter)
        } else {
            let Sources { text, parts } = read_program(&target.program)?;
            test_folder(&text, &parts, cases.as_deref(), filter)
        };
        if report.cases.is_empty() && target.cases.is_none() {
            totals.without_cases += 1;
            totals.has_parts |= is_part;
            print_unproven(target, json, out)?;
        }
        totals.wrong_files += usize::from(report.wrong_file);
        totals.passed += report.cases.iter().filter(|case| case.passed()).count();
        totals.failed += report.cases.iter().filter(|case| !case.passed()).count();
        print_report(target, &report, json, out)?;
    }
    if let Some(text) = filter
        && totals.passed + totals.failed == 0
    {
        return Err(Failure::usage(format!(
            "no case has \"{text}\" in its name"
        )));
    }
    print_totals(&totals, json, out)?;
    match totals.wrong_files {
        0 => Ok(u8::from(totals.failed > 0)),
        1 => Err(Failure::usage("1 case file is wrong")),
        count => Err(Failure::usage(format!("{count} case files are wrong"))),
    }
}

fn print_unproven(target: &Target, json: bool, out: &mut impl Write) -> Result<(), Failure> {
    if json {
        return print_value(out, case_json(target, &CaseReport::default()));
    }
    let line = format!(
        "- {}: it compiles and has no cases",
        target.program.display()
    );
    print_text(out, &printable(&line))
}
