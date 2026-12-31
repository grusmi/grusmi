mod support;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::num::NonZeroU64;

use grusmi_abi::command::{Command, CommandOn, CommandResult, command_op};
use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::exe::Share;
use grusmi_abi::flows::{OpFacts, Source, flows, refusal};
use grusmi_abi::{
    Confidentiality, Executable, ExternalEvent, Input, JobId, JobSpec, Output, Schema, TraceEvent,
    Trust,
};
use grusmi_core::{Kernel, Step, ToolInfo};
use grusmi_lang::Phrases;
use grusmi_testkit::mail_manifest;
use serde_json::json;
use support::{Run, call, completed, core, spoken, submitted};

use Confidentiality::{Confidential, Public};

const PATHS: u32 = 8;

struct Row {
    header: &'static str,
    body: &'static str,
    inputs: &'static [&'static [(&'static str, &'static str)]],
}

const NOTHING: &[&[(&str, &str)]] = &[&[]];
const GRADES: &[&[(&str, &str)]] = &[
    &[("report", r#"{"notes":"x","grade":4}"#)],
    &[("report", r#"{"notes":"x","grade":1}"#)],
];
const RAW: &[&[(&str, &str)]] = &[&[("raw", "urgent")], &[("raw", "calm")]];

const ROWS: &[Row] = &[
    Row {
        header: "",
        body: "Read news/a.txt, into text\nSend {text} to team@example.com\nSend \"bye\" to team@example.com",
        inputs: NOTHING,
    },
    Row {
        header: "Input report (public): a report with notes and grade from 1 to 5",
        body: "If report grade is 3 or more:\n  Send \"ok\" to team@example.com\nSend \"bye\" to team@example.com",
        inputs: GRADES,
    },
    Row {
        header: "Input report (public): a report with notes and grade from 1 to 5",
        body: "If report notes is x:\n  Send \"ok\" to team@example.com",
        inputs: GRADES,
    },
    Row {
        header: "Input raw (public): text",
        body: "Decide whether {raw} is bad: yes or no, into flag\nIf raw is urgent:\n  Decide whether \"a\" is \"a\": yes or no, into flag\nSend {flag} to team@example.com",
        inputs: RAW,
    },
    Row {
        header: "Input raw (public): text",
        body: "Say hello, into greeting\nIf raw is urgent:\n  Say goodbye, into greeting\nSend {greeting} to team@example.com",
        inputs: RAW,
    },
    Row {
        header: "",
        body: "Read news/a.txt, into text\nDecide whether {text} is bad: yes or no, into bad\nDecide whether \"a\" is \"a\": yes or no, into calm\nIf bad is yes:\n  If calm is yes:\n    Send \"one\" to team@example.com\n  Otherwise:\n    Send \"two\" to team@example.com\nSend \"bye\" to team@example.com",
        inputs: NOTHING,
    },
    Row {
        header: "",
        body: "Read news/a.txt, into text\nDecide whether {text} is bad: yes or no, into bad\nIf bad is yes:\n  Return \"early\"\nSend \"bye\" to team@example.com",
        inputs: NOTHING,
    },
    Row {
        header: "",
        body: "Read news/a.txt, into text\nSave {text} to out/a.txt\nRead out/a.txt, into copy\nRead out/b.txt, into other\nSend {other} to team@example.com\nSend {copy} to team@example.com",
        inputs: NOTHING,
    },
    Row {
        header: "",
        body: "Read news/a.txt, into text\nAsk the operator {text}, as yes or no, into go\nIf go is yes:\n  Send \"ok\" to team@example.com",
        inputs: NOTHING,
    },
    Row {
        header: "Input notes (public): a list of text",
        body: "For each note in {notes}, collecting found into all:\n  Sum up {note}, into found\nSend {all} to team@example.com",
        inputs: &[&[("notes", r#"["a","b"]"#)]],
    },
    TWO_NODES,
    Row {
        header: "",
        body: "Copy src/, into work\nCompare {work} with src/, into patch\nSend {patch} to team@example.com",
        inputs: NOTHING,
    },
    Row {
        header: "",
        body: "Read keys/a.txt, into key\nSave {key} to src/b.txt\nCopy src/, into work\nRun tests on {work}, into check\nSend \"bye\" to team@example.com\nIf check passed is yes:\n  Send \"ok\" to team@example.com",
        inputs: NOTHING,
    },
    Row {
        header: "",
        body: "Read keys/a.txt, into key\nSave {key} to src/b.txt\nCopy src/, into work\nAgent using work, tests to run, up to 5 actions, into words:\n  Look.\nSend {words} to team@example.com",
        inputs: NOTHING,
    },
    Row {
        header: "",
        body: "Copy src/, into work\nRead keys/a.txt, into key\nSave {key} to src/b.txt\nCompare {work} with src/, into patch\nSend {patch} to team@example.com",
        inputs: NOTHING,
    },
    Row {
        header: "",
        body: "Copy src/, into work\nCopy src/, into other\nRead keys/a.txt, into key\nAgent using work to change, shell to run, up to 5 actions:\n  Use {key}.\nRun build on {work}, into built\nSend {built} to team@example.com\nCompare {other} with src/, into same\nSend {same} to team@example.com",
        inputs: NOTHING,
    },
    Row {
        header: "Input hidden: yes or no",
        body: "Copy src/, into work\nIf hidden is yes:\n  Agent using work to change, up to 5 actions:\n    Change it.\nCompare {work} with src/, into patch\nSend {patch} to team@example.com",
        inputs: &[&[("hidden", "yes")], &[("hidden", "no")]],
    },
];

const TWO_NODES: Row = Row {
    header: "",
    body: "Read news/a.txt, using fs, into one\nRead news/a.txt, using vault, into two\nSend {one} to team@example.com\nSend {two} to team@example.com",
    inputs: NOTHING,
};

fn file_ops(node: &str) -> [OpSpec; 2] {
    let (read, write) = (format!("{node}.read"), format!("{node}.write"));
    let holes = ["content", "path"];
    [
        spoken(&read, OpClass::Observe, "Read {path}", &["path"]),
        spoken(&write, OpClass::Change, "Save {content} to {path}", &holes),
    ]
}

fn on_a_copy(name: &str, free: bool) -> OpSpec {
    let command = Command {
        image: String::new(),
        run: Vec::new(),
        phrase: CommandOn::Copy.phrase(name, free),
        result: CommandResult::by_default(free || name == "tests"),
        confidential: false,
        memory_mb: NonZeroU64::MIN,
        seconds: NonZeroU64::MIN,
        on: CommandOn::Copy,
        protected: Vec::new(),
        free,
    };
    command_op(name, &command)
}

fn copy_ops() -> Vec<OpSpec> {
    let mut copy = spoken("fs.copy", OpClass::Observe, "Copy {path}", &["path"]);
    copy.returns = Some(Schema::Resource);
    let holes = ["copy", "path"];
    let mut compare = spoken(
        "fs.compare",
        OpClass::Observe,
        "Compare {copy} with {path}",
        &holes,
    );
    compare.parameters["properties"]["copy"] = Schema::Resource.into();
    let inside = file_ops("copy").map(|op| OpSpec {
        phrases: Vec::new(),
        ..op
    });
    let commands = [
        on_a_copy("tests", false),
        on_a_copy("build", false),
        on_a_copy("shell", true),
    ];
    [copy, compare]
        .into_iter()
        .chain(inside)
        .chain(commands)
        .collect()
}

fn offered(op: OpSpec) -> ToolInfo {
    ToolInfo {
        ceiling: Confidential,
        name: op.name,
        description: op.description,
        parameters: op.parameters,
        confidentiality: op.confidentiality,
        exports: op.exports,
        effects: op.effects,
        class: op.class,
        destinations: op.destinations,
        lists_a_folder: false,
    }
}

impl Row {
    fn executable(&self) -> Executable {
        let source = format!(
            "Program p\n{}\n\n{}\nReturn \"done\"\n",
            self.header, self.body
        );
        let mut ops = file_ops("fs").to_vec();
        if self.body.contains("using vault") {
            ops.extend(file_ops("vault"));
        }
        ops.extend(copy_ops());
        ops.extend(mail_manifest().ops);
        grusmi_lang::compile(&source, &Phrases::new(&ops).unwrap())
            .unwrap_or_else(|error| panic!("{source}\n{error}"))
    }
}

fn tools(files: Confidentiality) -> Vec<ToolInfo> {
    let mut tools = support::tools();
    tools.retain(|tool| tool.name.starts_with("fs."));
    tools[0].confidentiality = files;
    let vault = tools.clone().into_iter().map(|tool| ToolInfo {
        name: tool.name.replace("fs.", "vault."),
        ..tool
    });
    tools.extend(vault.collect::<Vec<_>>());
    tools.extend(mail_manifest().ops.into_iter().map(offered));
    tools.extend(copy_ops().into_iter().map(|op| ToolInfo {
        confidentiality: if op.name.starts_with("fs.") {
            files
        } else {
            op.confidentiality
        },
        ..offered(op)
    }));
    tools
}

fn facts(files: Confidentiality) -> impl Fn(&str) -> Option<OpFacts> {
    let tools = tools(files);
    move |op| {
        let known = tools.iter().find(|tool| tool.name == op);
        known.map(ToolInfo::facts)
    }
}

fn kernel(files: Confidentiality) -> Kernel {
    let cores = vec![core("c1", 8)];
    let ids = cores.iter().map(|core| core.id.clone()).collect();
    let mut config = support::config(8, false, cores);
    config.tools = tools(files);
    let policies = support::policies(
        ids,
        Box::new(support::NeverSwap),
        Box::new(support::Oldest(100)),
    );
    Kernel::new(config, policies).unwrap()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Seen {
    is_untrusted: bool,
    secrets: BTreeSet<Source>,
}

#[derive(Default)]
struct Observed {
    lines: BTreeMap<u32, Seen>,
    is_blocked: bool,
}

struct Walk<'o> {
    run: Run,
    path: u32,
    turns: u32,
    lines: BTreeMap<u64, u32>,
    observed: &'o mut Observed,
}

impl Walk<'_> {
    fn checked(&mut self) -> String {
        let passed = (self.path >> self.turns) & 1 == 0;
        self.turns += 1;
        json!({ "passed": passed, "output": "x" }).to_string()
    }

    fn answer(&mut self, output: &Output) -> Option<Step> {
        Some(match output {
            Output::InvokeCpu { pid, turn, .. } => {
                let word = if (self.path >> self.turns) & 1 == 0 {
                    "yes"
                } else {
                    "no"
                };
                self.turns += 1;
                let exit = json!({ "outcome": "done", "result": word });
                let calls = vec![call("exit", "sys_exit", exit)];
                self.run.step(completed(pid.0, turn.0, None, calls, 10))
            }
            Output::ResolveAction { pid, call_id, .. } => self.run.step(Input::ActionResolved {
                pid: *pid,
                call_id: call_id.clone(),
                resolved: None,
                unresolved: None,
            }),
            Output::RunTool {
                pid, call_id, tool, ..
            } => {
                if tool == "mail.send" {
                    let origins = self.run.kernel.process_origins(*pid).unwrap();
                    let line = self.lines[&pid.0];
                    let seen = self.observed.lines.entry(line).or_default();
                    seen.is_untrusted |= origins.trust() == Trust::Untrusted;
                    seen.secrets.extend(origins.secrets().cloned());
                }
                let answer = match tool.as_str() {
                    "run.tests" => self.checked(),
                    _ => "x".to_owned(),
                };
                self.run.step(Input::ToolCompleted {
                    pid: *pid,
                    call_id: call_id.clone(),
                    output: answer,
                    failed: false,
                })
            }
            Output::AskOperator { pid, .. } => self.run.step(Input::External {
                pid: *pid,
                event: ExternalEvent::OperatorReply {
                    text: "yes".to_owned(),
                    confidentiality: Confidential,
                },
            }),
            _ => return None,
        })
    }

    fn follow(mut self, first: Step) {
        let mut waiting = VecDeque::from([first]);
        while let Some(step) = waiting.pop_front() {
            for event in &step.trace {
                match event {
                    TraceEvent::InstructionStarted { pid, line, .. } => {
                        self.lines.insert(pid.0, *line);
                    }
                    TraceEvent::LeakBlocked { .. } => self.observed.is_blocked = true,
                    _ => {}
                }
            }
            for output in &step.outputs {
                waiting.extend(self.answer(output));
            }
        }
        assert!(self.run.kernel.job_end(JobId(0)).is_some());
    }
}

fn observe(row: &Row, executable: &Executable, files: Confidentiality, sealed: bool) -> Observed {
    let mut observed = Observed::default();
    for inputs in row.inputs {
        for path in 0..PATHS {
            let mut run = Run::new(kernel(files));
            let job_spec = JobSpec {
                arguments: inputs
                    .iter()
                    .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                    .collect(),
                ..JobSpec::new(executable.clone())
            };
            let first = run.step(submitted(0, job_spec));
            for node in ["fs", "vault"].into_iter().filter(|_| sealed) {
                run.step(Input::NodeSealed {
                    node: node.to_owned(),
                });
            }
            let walk = Walk {
                run,
                path,
                turns: 0,
                lines: BTreeMap::new(),
                observed: &mut observed,
            };
            walk.follow(first);
        }
    }
    observed
}

fn analysed(executable: &Executable, files: Confidentiality) -> BTreeMap<u32, Seen> {
    let mut lines: BTreeMap<u32, Seen> = BTreeMap::new();
    for flow in flows(executable, &facts(files)) {
        let seen = lines.entry(flow.line).or_default();
        seen.is_untrusted |= flow.untrusted;
        if flow.confidential {
            seen.secrets.insert(flow.source.clone());
        }
    }
    lines
}

fn sharing_everything(mut executable: Executable, files: Confidentiality) -> Executable {
    for flow in flows(&executable, &facts(files)) {
        executable
            .shares
            .push(Share::of(0, &flow.source, &flow.sink));
    }
    executable
}

#[test]
fn the_analysis_and_the_run_give_every_way_out_the_same_labels() {
    for row in ROWS {
        for files in [Public, Confidential] {
            let executable = sharing_everything(row.executable(), files);
            let mut observed = observe(row, &executable, files, false);
            assert!(!observed.is_blocked, "{}", row.body);
            observed.lines.retain(|_, seen| *seen != Seen::default());
            let mut analysed = analysed(&executable, files);
            analysed.retain(|_, seen| *seen != Seen::default());
            assert_eq!(observed.lines, analysed, "{files:?}\n{}", row.body);
        }
    }
}

#[test]
fn what_stops_in_a_run_is_what_the_analysis_refuses() {
    for row in ROWS {
        let mut executable = row.executable();
        for flow in flows(&executable, &facts(Public)) {
            if flow.confidential {
                executable
                    .shares
                    .push(Share::of(0, &flow.source, &flow.sink));
            }
        }
        let is_refused = refusal(&executable, &facts(Confidential)).is_some();
        let observed = observe(row, &executable, Public, true);
        assert_eq!(observed.is_blocked, is_refused, "{}", row.body);
    }
}

#[test]
fn a_share_with_its_node_covers_the_same_in_the_analysis_and_in_a_run() {
    let share = |node: &str, sender: &str| Share {
        line: 0,
        source: "news/".to_owned(),
        source_node: Some(node.to_owned()),
        destination: "team@example.com".to_owned(),
        destination_node: Some(sender.to_owned()),
    };
    let (fs, vault) = (share("fs", "mail"), share("vault", "mail"));
    for (shares, leaves) in [
        (vec![], false),
        (vec![fs.clone()], false),
        (vec![vault.clone()], false),
        (vec![fs.clone(), share("vault", "social")], false),
        (vec![fs, vault], true),
    ] {
        let mut executable = TWO_NODES.executable();
        executable.shares = shares;
        let is_refused = refusal(&executable, &facts(Confidential)).is_some();
        assert_eq!(is_refused, !leaves, "{:?}", executable.shares);
        let observed = observe(&TWO_NODES, &executable, Public, true);
        assert_eq!(observed.is_blocked, !leaves, "{:?}", executable.shares);
    }
}
