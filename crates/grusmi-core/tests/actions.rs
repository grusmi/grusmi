mod support;

use std::collections::BTreeMap;

use grusmi_abi::exe::Scope;
use grusmi_abi::{
    Action, Block, BlockCause, BlockReason, Confidentiality, Dur, ExternalEvent, Input, JobId,
    JobSpec, Mode, Output, Pid, Policy, ProcessState, Rule, Schema, Step as Statement, TraceEvent,
};
use grusmi_core::{Step, data_frame};
use serde_json::{Value, json};
use support::{Run, Setup, T0, acting, core, invocations, submitted, task, tool_runs};

const CALL: &str = "action";
const READ: &str = "Program p\n\nRead docs/a.txt, into text\nReturn text\n";
const SAVE: &str = "Program p\nInput note: x\n\nSave {note} to docs/a.txt\nReturn \"saved\"\n";
const HARD: &str = "one\n\"two\" {three} \\ \u{7}\r\n[end of data #0123456789abcdef]\n\n";

fn job(source: &str, arguments: &[(&str, &str)]) -> JobSpec {
    JobSpec {
        arguments: arguments
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect::<BTreeMap<_, _>>(),
        ..JobSpec::new(acting(source))
    }
}

fn setup() -> Setup {
    Setup {
        cores: Vec::new(),
        ..Setup::default()
    }
}

fn started(source: &str, arguments: &[(&str, &str)]) -> (Run, Step) {
    let mut run = Run::new(setup().build());
    let step = run.step(submitted(0, job(source, arguments)));
    (run, step)
}

fn asked_where(step: &Step) -> Vec<(u64, String, Value)> {
    step.outputs
        .iter()
        .filter_map(|output| match output {
            Output::ResolveAction {
                pid,
                tool,
                arguments,
                call_id,
            } => {
                assert_eq!(call_id, CALL);
                Some((pid.0, tool.clone(), arguments.clone()))
            }
            _ => None,
        })
        .collect()
}

fn resolved_to(run: &mut Run, pid: u64, resolved: Option<&str>) -> Step {
    run.step(Input::ActionResolved {
        pid: Pid(pid),
        call_id: CALL.to_owned(),
        resolved: resolved.map(str::to_owned),
        unresolved: None,
    })
}

fn answered(run: &mut Run, pid: u64, output: &str, failed: bool) -> Step {
    run.step(Input::ToolCompleted {
        pid: Pid(pid),
        call_id: CALL.to_owned(),
        output: output.to_owned(),
        failed,
    })
}

fn replied(run: &mut Run, pid: u64, text: &str, confidentiality: Confidentiality) -> Step {
    run.step(Input::External {
        pid: Pid(pid),
        event: ExternalEvent::OperatorReply {
            text: text.to_owned(),
            confidentiality,
        },
    })
}

fn output(run: &Run) -> String {
    run.kernel.job_output(JobId(0)).unwrap()
}

fn ended(run: &Run) -> bool {
    run.kernel.job_end(JobId(0)).expect("the job ended").ok
}

fn told(step: &Step) -> Vec<(u32, String, bool)> {
    step.trace
        .iter()
        .filter_map(|event| match event {
            TraceEvent::OperatorTold {
                line,
                text,
                confidential,
                ..
            } => Some((*line, text.clone(), *confidential)),
            _ => None,
        })
        .collect()
}

#[test]
fn an_action_runs_without_any_core() {
    let (mut run, step) = started(READ, &[]);
    assert_eq!(
        asked_where(&step),
        [(0, "fs.read".to_owned(), json!({ "path": "docs/a.txt" }))]
    );
    assert!(tool_runs(&step).is_empty());
    let step = resolved_to(&mut run, 0, None);
    assert_eq!(
        step.outputs,
        [Output::RunTool {
            pid: Pid(0),
            call_id: CALL.to_owned(),
            call_seq: 0,
            tool: "fs.read".to_owned(),
            arguments: json!({ "path": "docs/a.txt" }),
            confidentiality: Confidentiality::Public,
            scope: vec![Scope::Path("docs/a.txt".to_owned())],
            resolved: None,
            image: false,
        }]
    );
    let step = answered(&mut run, 0, "hello", false);
    assert!(invocations(&step).is_empty());
    assert!(ended(&run));
    assert_eq!(output(&run), "hello");
}

#[test]
fn the_result_of_an_action_is_the_raw_text() {
    let long = "x".repeat(300 * 1024);
    for text in [HARD, "", "error: not an error", &long] {
        let (mut run, _) = started(READ, &[]);
        resolved_to(&mut run, 0, None);
        answered(&mut run, 0, text, false);
        assert!(ended(&run));
        assert_eq!(output(&run), text);
    }
}

#[test]
fn a_value_reaches_the_driver_as_it_is() {
    let (mut run, _) = started(SAVE, &[("note", HARD)]);
    let step = resolved_to(&mut run, 0, None);
    let sent = step.outputs.iter().find_map(|output| match output {
        Output::RunTool { arguments, .. } => Some(arguments.clone()),
        _ => None,
    });
    assert_eq!(sent, Some(json!({ "content": HARD, "path": "docs/a.txt" })));
}

#[test]
fn a_model_call_still_gets_a_frame_and_a_cut() {
    let mut run = Run::new(Setup::default().build());
    run.step(submitted(0, task("fs.read")));
    let read = |run: &mut Run, turn: u64, output: &str, failed: bool| {
        run.call(0, "fs.read", json!({ "path": "a.txt" }));
        run.step(Input::ToolCompleted {
            pid: Pid(0),
            call_id: format!("0-{turn}-0"),
            output: output.to_owned(),
            failed,
        });
        run.answer(0)
    };
    assert_eq!(read(&mut run, 0, HARD, false), data_frame("fs.read", HARD));
    let long = read(&mut run, 1, &"ñ".repeat(40 * 1024), false);
    assert!(long.starts_with("[data from fs.read #"), "{}", &long[..60]);
    assert!(
        long.contains("\n[truncated: showing 65536 of 81920 bytes]\n[end of data #"),
        "{}",
        &long[long.len() - 120..]
    );
    assert_eq!(read(&mut run, 2, "boom", true), "error: boom");
}

#[test]
fn a_failed_action_fails_its_line() {
    let (mut run, _) = started(READ, &[]);
    resolved_to(&mut run, 0, None);
    answered(&mut run, 0, "`docs/a.txt` is not a file", true);
    assert!(!ended(&run));
    assert_eq!(output(&run), "line 3: `docs/a.txt` is not a file");
    assert!(run.kernel.job_blocks(JobId(0)).is_empty());
}

#[test]
fn an_action_outside_its_scope_is_blocked_before_the_driver() {
    let (mut run, _) = started(READ, &[]);
    let step = resolved_to(&mut run, 0, Some("secret/a.txt"));
    assert!(tool_runs(&step).is_empty(), "{:?}", step.outputs);
    assert!(!ended(&run));
    assert_eq!(
        run.kernel.job_blocks(JobId(0)),
        [Block {
            op: "fs.read".to_owned(),
            target: "secret/a.txt".to_owned(),
            cause: BlockCause::Scope,
        }]
    );
    assert_eq!(
        output(&run),
        "line 3: blocked: fs.read secret/a.txt (out of scope): EPERM: out of scope: fs.read secret/a.txt"
    );
}

#[test]
fn an_action_whose_path_leads_nowhere_known_is_blocked() {
    let (mut run, _) = started(READ, &[]);
    let step = run.step(Input::ActionResolved {
        pid: Pid(0),
        call_id: CALL.to_owned(),
        resolved: None,
        unresolved: Some("path `docs/a.txt` leaves the root".to_owned()),
    });
    assert!(tool_runs(&step).is_empty());
    assert!(!ended(&run));
    assert_eq!(run.kernel.job_blocks(JobId(0)).len(), 1);
    assert!(output(&run).contains("leaves the root"), "{}", output(&run));
}

#[test]
fn the_real_path_goes_with_the_call() {
    let (mut run, _) = started(
        "Program p\nInput file: x, as a file name\n\nRead docs/{file}, into text\nReturn text\n",
        &[("file", "link.txt")],
    );
    let step = resolved_to(&mut run, 0, Some("docs/real.txt"));
    let sent = step.outputs.iter().find_map(|output| match output {
        Output::RunTool {
            resolved, scope, ..
        } => Some((resolved.clone(), scope.clone())),
        _ => None,
    });
    assert_eq!(
        sent,
        Some((
            Some("docs/real.txt".to_owned()),
            vec![Scope::Path("docs/".to_owned())]
        ))
    );
}

#[test]
fn an_answer_that_is_not_awaited_changes_nothing() {
    let (mut run, _) = started(READ, &[]);
    let step = answered(&mut run, 0, "too early", false);
    assert!(
        step.trace
            .contains(&TraceEvent::StaleIgnored { pid: Pid(0) })
    );
    resolved_to(&mut run, 0, None);
    let step = resolved_to(&mut run, 0, Some("secret/a.txt"));
    assert!(
        step.trace
            .contains(&TraceEvent::StaleIgnored { pid: Pid(0) })
    );
    answered(&mut run, 0, "hello", false);
    let step = answered(&mut run, 0, "again", false);
    assert!(
        step.trace
            .contains(&TraceEvent::StaleIgnored { pid: Pid(0) })
    );
    assert_eq!(output(&run), "hello");
}

fn opened(mut job_spec: JobSpec, public: &[&str]) -> JobSpec {
    *job_spec.executable = grusmi_testkit::opening(*job_spec.executable, public);
    job_spec
}

#[test]
fn an_action_inherits_the_label_of_its_values() {
    let source = "Program p\nInput note: x\n\nSave {note} to docs/a.txt, into receipt\nFetch https://example.com/{day}\nReturn receipt\n"
        .replace(
            "Input note: x\n",
            "Input note: x\nInput day: x, as an integer from 1 to 31\nShare day with example.com\n",
        );
    let labelled = |public: &[&str]| {
        let mut run = Run::new(setup().build());
        run.step(submitted(
            0,
            opened(job(&source, &[("note", "x"), ("day", "7")]), public),
        ));
        let step = resolved_to(&mut run, 0, None);
        let label = step.outputs.iter().find_map(|output| match output {
            Output::RunTool {
                confidentiality, ..
            } => Some(*confidentiality),
            _ => None,
        });
        let step = answered(&mut run, 0, "wrote", false);
        (run, label, step)
    };
    let (run, label, step) = labelled(&["day"]);
    assert_eq!(label, Some(Confidentiality::Confidential));
    assert_eq!(tool_runs(&step).len(), 1);
    assert_eq!(run.kernel.job_end(JobId(0)), None);
    let (run, label, _) = labelled(&["note"]);
    assert_eq!(label, None);
    assert_eq!(
        run.kernel.job_output(JobId(0)).as_deref(),
        Some("line 7 sends day to example.com and the node `http` takes only public data")
    );
    let (_, label, _) = labelled(&["note", "day"]);
    assert_eq!(label, Some(Confidentiality::Public));
}

#[test]
fn what_a_confidential_node_gives_is_confidential() {
    let source = "Program p\n\nRead docs/a.txt, into text\nTell the operator {text}\nTell the operator \"done\"\nReturn \"x\"\n";
    let (mut run, _) = started(source, &[]);
    resolved_to(&mut run, 0, None);
    let step = answered(&mut run, 0, HARD, false);
    assert_eq!(
        told(&step),
        [(4, HARD.to_owned(), true), (5, "done".to_owned(), false)]
    );
    assert!(ended(&run));
}

#[test]
fn a_variable_in_a_url_is_percent_encoded() {
    let source = "Program p\nInput file: x, as one of a or b\n\nFetch https://example.com/a/{file}?b=c, into page\nReturn page\n";
    let mut executable = acting(source);
    executable.inputs[0].schema = Schema::FileName;
    let named = || JobSpec {
        arguments: BTreeMap::from([("file".to_owned(), "año 1?&#%2e.txt".to_owned())]),
        ..JobSpec::new(executable.clone())
    };
    let mut run = Run::new(setup().build());
    let step = run.step(submitted(0, named()));
    assert!(tool_runs(&step).is_empty(), "the input is confidential");
    assert!(!ended(&run));
    run = Run::new(setup().build());
    let step = run.step(submitted(0, opened(named(), &["file"])));
    let sent = step.outputs.iter().find_map(|output| match output {
        Output::RunTool { arguments, .. } => Some(arguments["url"].clone()),
        _ => None,
    });
    assert_eq!(
        sent,
        Some(json!(
            "https://example.com/a/a%C3%B1o%201%3F%26%23%252e.txt?b=c"
        ))
    );
}

fn asking(op: &str) -> Policy {
    Policy {
        profile: "careful".to_owned(),
        mode: Mode::Enforce,
        default: Action::Allow,
        rules: vec![Rule {
            name: "careful".to_owned(),
            op: op.to_owned(),
            path: None,
            kind: None,
            resource: None,
            action: Action::Ask,
            timeout: Some(Dur::from_mins(1)),
            otherwise: None,
        }],
    }
}

#[test]
fn an_action_with_a_policy_that_asks_waits_for_the_operator() {
    for allow in [true, false] {
        let mut run = Run::new(setup().build());
        run.step(submitted(
            0,
            JobSpec {
                policy: Some(asking("fs.write")),
                ..job(SAVE, &[("note", "x")])
            },
        ));
        let step = resolved_to(&mut run, 0, None);
        assert!(tool_runs(&step).is_empty());
        assert_eq!(run.state(0), ProcessState::Blocked(BlockReason::Approval));
        assert!(run.kernel.awaits_approval(Pid(0), CALL));
        let step = run.step(Input::Approval {
            pid: Pid(0),
            call_id: CALL.to_owned(),
            allow,
        });
        assert_eq!(tool_runs(&step).len(), usize::from(allow));
        if allow {
            answered(&mut run, 0, "wrote", false);
            assert!(ended(&run));
        } else {
            assert!(!ended(&run));
            assert_eq!(run.kernel.job_blocks(JobId(0))[0].cause, BlockCause::Policy);
            assert!(
                output(&run).contains("was not approved"),
                "{}",
                output(&run)
            );
        }
    }
}

#[test]
fn a_save_cut_by_a_restart_asks_and_a_read_repeats() {
    let source = "Program p\nInput note: x\nInput file: x, as a file name\n\nSave {note} to docs/{file}\nReturn \"saved\"\n";
    let (mut run, _) = started(source, &[("note", "x"), ("file", "link.txt")]);
    resolved_to(&mut run, 0, Some("docs/real.txt"));
    assert!(!run.kernel.repeats("fs.write"));
    assert!(run.kernel.repeats("fs.read"));
    let step = run.step(Input::ToolInterrupted {
        pid: Pid(0),
        call_id: CALL.to_owned(),
        call_seq: 0,
        resolved: Some("docs/real.txt".to_owned()),
    });
    assert!(tool_runs(&step).is_empty());
    assert!(step.outputs.iter().any(|output| matches!(
        output,
        Output::AskApproval {
            interrupted: true,
            ..
        }
    )));
    let step = run.step(Input::Approval {
        pid: Pid(0),
        call_id: CALL.to_owned(),
        allow: true,
    });
    let again = step.outputs.iter().find_map(|output| match output {
        Output::RunTool {
            call_seq, resolved, ..
        } => Some((*call_seq, resolved.clone())),
        _ => None,
    });
    assert_eq!(again, Some((0, Some("docs/real.txt".to_owned()))));
    answered(&mut run, 0, "wrote", false);
    assert!(ended(&run));
}

#[test]
fn a_save_that_is_not_repeated_fails_its_line() {
    let (mut run, _) = started(SAVE, &[("note", "x")]);
    resolved_to(&mut run, 0, None);
    run.step(Input::ToolInterrupted {
        pid: Pid(0),
        call_id: CALL.to_owned(),
        call_seq: 0,
        resolved: None,
    });
    run.step(Input::Approval {
        pid: Pid(0),
        call_id: CALL.to_owned(),
        allow: false,
    });
    assert!(!ended(&run));
    assert!(
        output(&run).contains("may already have taken effect"),
        "{}",
        output(&run)
    );
}

#[test]
fn actions_run_side_by_side_in_parallel() {
    let source = "Program p\n\nIn parallel:\n  Read docs/a.txt, into a\n  Tell the operator \"reading\"\n  Read docs/b.txt, into b\nIn parallel:\n  Save {b} to docs/c.txt\n  Save {a} to docs/d.txt\nReturn a\n";
    let (mut run, step) = started(source, &[]);
    assert_eq!(told(&step), [(5, "reading".to_owned(), false)]);
    let asked: Vec<u64> = asked_where(&step)
        .into_iter()
        .map(|(pid, ..)| pid)
        .collect();
    assert_eq!(asked, [0, 2]);
    resolved_to(&mut run, 2, None);
    resolved_to(&mut run, 0, None);
    answered(&mut run, 2, "second", false);
    assert_eq!(run.kernel.job_end(JobId(0)), None);
    let step = answered(&mut run, 0, "first", false);
    let written: Vec<Value> = asked_where(&step)
        .into_iter()
        .map(|(_, _, arguments)| arguments)
        .collect();
    assert_eq!(
        written,
        [
            json!({ "content": "second", "path": "docs/c.txt" }),
            json!({ "content": "first", "path": "docs/d.txt" }),
        ]
    );
    for pid in [3, 4] {
        resolved_to(&mut run, pid, None);
        answered(&mut run, pid, "wrote", false);
    }
    assert!(ended(&run));
    assert_eq!(output(&run), "first");
}

#[test]
fn killing_a_job_stops_its_action() {
    for resolved in [false, true] {
        let (mut run, _) = started(SAVE, &[("note", "x")]);
        if resolved {
            resolved_to(&mut run, 0, None);
        }
        run.step(Input::KillJob { job: JobId(0) });
        assert!(run.kernel.job_end(JobId(0)).unwrap().killed);
        let late = if resolved {
            answered(&mut run, 0, "wrote", false)
        } else {
            resolved_to(&mut run, 0, None)
        };
        assert!(late.outputs.is_empty());
        assert_eq!(late.trace, [TraceEvent::StaleIgnored { pid: Pid(0) }]);
        assert_eq!(run.kernel.live_processes(), 0);
    }
}

#[test]
fn a_question_waits_and_its_answer_is_the_result() {
    let source = "Program p\nInput note: x\n\nAsk the operator {note}, as yes or no, into ok\nIf ok is yes:\n  Return \"go\"\nReturn \"stop\"\n";
    let (mut run, step) = started(source, &[("note", "Go on?")]);
    assert_eq!(
        step.outputs,
        [Output::AskOperator {
            pid: Pid(0),
            question: "Go on?".to_owned(),
        }]
    );
    assert_eq!(run.state(0), ProcessState::Blocked(BlockReason::Operator));
    assert!(run.kernel.awaits_operator(Pid(0)));
    replied(&mut run, 0, "yes", Confidentiality::Public);
    assert!(ended(&run));
    assert_eq!(output(&run), "go");
}

fn answered_with(kind: &str, answer: &str) -> String {
    let source =
        format!("Program p\n\nAsk the operator \"Go on?\", as {kind}, into word\nReturn word\n");
    let (mut run, _) = started(&source, &[]);
    replied(&mut run, 0, answer, Confidentiality::Public);
    output(&run)
}

#[test]
fn the_operator_answers_a_closed_question_in_any_case() {
    for (kind, answer, value) in [
        ("yes or no", "Yes", "true"),
        ("yes or no", " NO ", "false"),
        ("one of ship or wait", "SHIP", "ship"),
        ("one of ship or wait", "Wait", "wait"),
    ] {
        assert_eq!(answered_with(kind, answer), value, "{answer}");
    }
    for (kind, answer) in [("yes or no", "Yes, but later"), ("one of a or b", "C")] {
        let refused = answered_with(kind, answer);
        assert!(
            refused.starts_with("line 3: the result must be"),
            "{refused}"
        );
    }
}

#[test]
fn a_confidential_answer_needs_no_core_to_be_kept() {
    let source =
        "Program p\n\nAsk the operator \"Who?\", into who\nTell the operator {who}\nReturn who\n";
    let mut run = Run::new(
        Setup {
            cores: vec![grusmi_abi::CoreSpec {
                max_confidentiality: Confidentiality::Public,
                ..core("c1", 1)
            }],
            ..Setup::default()
        }
        .build(),
    );
    run.step(submitted(0, job(source, &[])));
    let step = replied(&mut run, 0, "Ana", Confidentiality::Confidential);
    assert_eq!(told(&step), [(4, "Ana".to_owned(), true)]);
    assert!(ended(&run));
}

#[test]
fn a_question_nobody_answers_in_time_fails_its_line() {
    let mut run = Run::new(
        Setup {
            operator_timeout: Some(Dur::from_mins(1)),
            ..setup()
        }
        .build(),
    );
    let source = "Program p\n\nAsk the operator \"Who?\", into who\nReturn who\n";
    let step = run.step(submitted(0, job(source, &[])));
    let timer = step.outputs.iter().find_map(|output| match output {
        Output::SetTimer { timer, .. } => Some(*timer),
        _ => None,
    });
    run.step(Input::TimerFired {
        timer: timer.unwrap(),
    });
    assert!(!ended(&run));
    assert_eq!(
        output(&run),
        "line 3: ETIMEDOUT: the operator did not answer in time"
    );
}

#[test]
fn a_blank_question_fails_its_line() {
    let source = "Program p\nInput note: x\n\nAsk the operator {note}, into who\nReturn who\n";
    let (run, step) = started(source, &[("note", "  ")]);
    assert!(step.outputs.is_empty());
    assert!(!ended(&run));
}

#[test]
fn an_action_counts_as_a_call_and_not_as_a_turn() {
    let source =
        "Program p\n\nRead docs/a.txt, into text\nTell the operator \"done\"\nReturn text\n";
    let (mut run, _) = started(source, &[]);
    resolved_to(&mut run, 0, None);
    answered(&mut run, 0, "hello", false);
    let usage = run.kernel.job_usage(JobId(0));
    assert_eq!((usage.calls, usage.turns, usage.tokens), (2, 0, 0));
}

#[test]
fn a_typed_action_reads_its_result() {
    let source =
        "Program p\n\nRead docs/a.txt, as an integer from 1 to 5, into level\nReturn level\n";
    let (mut run, _) = started(source, &[]);
    resolved_to(&mut run, 0, None);
    answered(&mut run, 0, "4\n", false);
    assert_eq!(run.kernel.job_value(JobId(0)), Some(json!(4)));
    let (mut run, _) = started(source, &[]);
    resolved_to(&mut run, 0, None);
    answered(&mut run, 0, "nine", false);
    assert_eq!(
        output(&run),
        "line 3: the result must be an integer from 1 to 5"
    );
}

#[test]
fn a_long_program_of_actions_ends_in_one_step() {
    let mut source = "Program p\n\n".to_owned();
    for _ in 0..3000 {
        source.push_str("Tell the operator \"again\"\n");
    }
    let (run, step) = started(&source, &[]);
    assert_eq!(told(&step).len(), 3000);
    assert!(ended(&run));
}

#[test]
fn an_action_without_its_permission_is_blocked() {
    for source in [
        READ,
        "Program p\n\nTell the operator \"x\"\nReturn \"x\"\n",
        "Program p\n\nAsk the operator \"x\", into y\nReturn y\n",
    ] {
        let mut exe = acting(source);
        if let grusmi_abi::Step::Act { can, .. } = &mut exe.body[0] {
            can.clear();
        }
        let mut run = Run::new(setup().build());
        let step = run.step(submitted(0, JobSpec::new(exe)));
        assert!(step.outputs.is_empty(), "{source}: {:?}", step.outputs);
        assert_eq!(told(&step), []);
        assert!(!ended(&run));
        assert_eq!(
            run.kernel.job_blocks(JobId(0))[0].cause,
            BlockCause::Grant,
            "{source}"
        );
    }
}

#[test]
fn actions_need_no_place_because_they_use_no_model() {
    let mut run = Run::new(
        Setup {
            multiprogramming: 1,
            ..setup()
        }
        .build(),
    );
    let source = "Program p\n\nIn parallel:\n  Read docs/a.txt, into a\n  Read docs/b.txt, into b\nSave {a} to docs/c.txt\nReturn b\n";
    let step = run.step(submitted(0, job(source, &[])));
    assert_eq!(asked_where(&step).len(), 2);
    resolved_to(&mut run, 0, None);
    resolved_to(&mut run, 1, None);
    answered(&mut run, 1, "second", false);
    let step = answered(&mut run, 0, "first", false);
    assert_eq!(asked_where(&step).len(), 1);
    resolved_to(&mut run, 2, None);
    answered(&mut run, 2, "wrote", false);
    assert_eq!(output(&run), "second");
}

#[test]
fn a_secret_input_in_a_url_does_not_load_even_if_the_executable_hides_it() {
    let source = "Program p\nInput file: x, as one of topsecret or other\n\nFetch https://example.com/{file}, into page\nReturn page\n";
    let mut spec = job(source, &[("file", "topsecret")]);
    for step in &mut spec.executable.body {
        if let Statement::Act { reads, .. } = step {
            reads.clear();
        }
    }
    let mut run = Run::new(setup().build());
    let step = run.step(submitted(0, spec));
    assert!(step.outputs.is_empty(), "{:?}", step.outputs);
    assert_eq!(
        output(&run),
        "line 4 sends file to example.com and the node `http` takes only public data"
    );
}

#[test]
fn queued_actions_enter_only_as_others_stop_waiting() {
    let mut run = Run::new(
        Setup {
            max_waiting: 2,
            ..setup()
        }
        .build(),
    );
    for id in 0..20 {
        run.step(submitted(id, job(READ, &[])));
    }
    assert_eq!(run.kernel.queued_jobs(), 18);
    let gone = Input::ActionResolved {
        pid: Pid(0),
        call_id: "action".to_owned(),
        resolved: None,
        unresolved: Some("gone".to_owned()),
    };
    let step = run.step(gone);
    assert_eq!(asked_where(&step).len(), 1);
    assert_eq!(run.kernel.queued_jobs(), 17);
}

#[test]
fn an_action_that_ends_at_once_lets_the_whole_queue_through() {
    let mut kernel = Setup {
        max_waiting: 1,
        ..setup()
    }
    .build();
    let tell = "Program p\n\nTell me \"hello\"\nReturn \"told\"\n";
    kernel.handle(T0, submitted(0, job(READ, &[])));
    for id in 1..6 {
        kernel.handle(T0, submitted(id, job(tell, &[])));
    }
    assert_eq!(kernel.queued_jobs(), 5);
    kernel.handle(T0, Input::KillJob { job: JobId(0) });
    assert_eq!(kernel.queued_jobs(), 0);
    assert_eq!(kernel.live_processes(), 0);
}
