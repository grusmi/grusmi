mod support;

use grusmi_abi::{
    Action, BlockReason, Dur, ExternalEvent, Input, JobSpec, Mode, Operation, Output, Pid, Policy,
    ProcessState, Rule, TimerId, TraceEvent,
};
use grusmi_core::{Step, data_frame};
use serde_json::{Value, json};
use support::{Run, Setup, invocations, submitted, task, tool_done, tool_runs};

const NOT_REPEATED: &str = "error: EINTR: the call was interrupted by a restart and repeating it was not approved; it may already have taken effect";

fn started() -> Run {
    started_with(Setup::default(), Vec::new())
}

fn started_with(setup: Setup, rules: Vec<Rule>) -> Run {
    let mut run = Run::new(setup.build());
    run.step(submitted(
        0,
        JobSpec {
            policy: Some(Policy {
                profile: "p".to_owned(),
                mode: Mode::Enforce,
                rules,
                ..Policy::default()
            }),
            ..task(&support::everything())
        },
    ));
    run
}

fn write(path: &str) -> (&'static str, Value) {
    ("fs.write", json!({ "path": path }))
}

fn read(path: &str) -> (&'static str, Value) {
    ("fs.read", json!({ "path": path }))
}

fn interrupt(run: &mut Run, call_id: &str, call_seq: u64) -> Step {
    run.step(Input::ToolInterrupted {
        pid: Pid(0),
        call_id: call_id.to_owned(),
        call_seq,
        resolved: None,
    })
}

fn approve(run: &mut Run, call_id: &str, allow: bool) -> Step {
    run.step(Input::Approval {
        pid: Pid(0),
        call_id: call_id.to_owned(),
        allow,
    })
}

fn asked(step: &Step) -> Vec<(String, String, bool)> {
    step.outputs
        .iter()
        .filter_map(|output| match output {
            Output::AskApproval {
                call_id,
                operation,
                interrupted,
                ..
            } => Some((call_id.clone(), operation.describe(), *interrupted)),
            _ => None,
        })
        .collect()
}

fn repeat(call_id: &str, request: &str) -> Vec<(String, String, bool)> {
    vec![(call_id.to_owned(), request.to_owned(), true)]
}

fn blocked_on(reason: BlockReason) -> ProcessState {
    ProcessState::Blocked(reason)
}

#[test]
fn an_interrupted_call_with_effects_asks_before_it_runs_again() {
    let mut run = started();
    let first = run.calls(0, vec![write("a.txt")], 10);
    assert_eq!(tool_runs(&first).len(), 1);
    let step = interrupt(&mut run, "0-0-0", 0);
    assert!(step.outputs.contains(&Output::AskApproval {
        pid: Pid(0),
        call_id: "0-0-0".to_owned(),
        operation: Operation::tool("fs.write", Some("a.txt")),
        rule: None,
        interrupted: true,
        confidentiality: grusmi_abi::Confidentiality::Public,
    }));
    assert!(tool_runs(&step).is_empty());
    assert_eq!(run.state(0), blocked_on(BlockReason::Approval));
    assert!(run.kernel.awaits_approval(Pid(0), "0-0-0"));
}

#[test]
fn an_interrupted_call_never_shows_a_url() {
    let mut run = started();
    let url = "https://example.com/hook?token=hunter2";
    run.calls(0, vec![("http.get", json!({ "url": url }))], 10);
    let step = interrupt(&mut run, "0-0-0", 0);
    assert_eq!(asked(&step), repeat("0-0-0", "http.get example.com"));
}

#[test]
fn an_approved_repetition_is_the_same_call() {
    let mut run = started();
    run.calls(0, vec![read("x")], 10);
    run.step(tool_done(0, "0-0-0"));
    run.calls(0, vec![write("link.txt")], 10);
    run.step(Input::ToolInterrupted {
        pid: Pid(0),
        call_id: "0-1-0".to_owned(),
        call_seq: 1,
        resolved: Some("real.txt".to_owned()),
    });
    let step = approve(&mut run, "0-1-0", true);
    let repeated = step.outputs.iter().find_map(|output| match output {
        Output::RunTool {
            call_seq,
            tool,
            arguments,
            resolved,
            ..
        } => Some((*call_seq, tool.clone(), arguments.clone(), resolved.clone())),
        _ => None,
    });
    assert_eq!(
        repeated,
        Some((
            1,
            "fs.write".to_owned(),
            json!({ "path": "link.txt" }),
            Some("real.txt".to_owned())
        ))
    );
    assert_eq!(run.state(0), blocked_on(BlockReason::Tool));
    let step = run.step(tool_done(0, "0-1-0"));
    assert_eq!(run.answer(0), data_frame("fs.write", "tool output"));
    assert_eq!(invocations(&step).len(), 1);
    let next = run.calls(0, vec![write("b.txt")], 10);
    assert!(
        next.outputs
            .iter()
            .any(|output| matches!(output, Output::RunTool { call_seq: 2, .. }))
    );
}

#[test]
fn a_denied_repetition_is_an_error_for_the_model() {
    let mut run = started();
    run.calls(0, vec![write("a.txt")], 10);
    interrupt(&mut run, "0-0-0", 0);
    let step = approve(&mut run, "0-0-0", false);
    assert!(tool_runs(&step).is_empty());
    assert_eq!(run.answer(0), NOT_REPEATED);
    assert_eq!(invocations(&step).len(), 1);
}

#[test]
fn interrupted_calls_of_one_turn_are_asked_one_at_a_time() {
    let mut run = started();
    run.calls(0, vec![write("a.txt"), read("b.txt"), write("c.txt")], 10);
    assert!(asked(&interrupt(&mut run, "0-0-0", 0)).is_empty());
    assert!(asked(&interrupt(&mut run, "0-0-2", 2)).is_empty());
    let step = run.step(tool_done(0, "0-0-1"));
    assert_eq!(asked(&step), repeat("0-0-0", "fs.write a.txt"));
    let step = approve(&mut run, "0-0-0", false);
    assert_eq!(asked(&step), repeat("0-0-2", "fs.write c.txt"));
    assert_eq!(run.state(0), blocked_on(BlockReason::Approval));
    let step = approve(&mut run, "0-0-2", true);
    assert_eq!(tool_runs(&step).len(), 1);
    let step = run.step(tool_done(0, "0-0-2"));
    assert_eq!(invocations(&step).len(), 1);
}

#[test]
fn a_call_the_operator_had_approved_is_asked_again() {
    let rule = Rule {
        name: "guard".to_owned(),
        op: "fs.write".to_owned(),
        path: None,
        kind: None,
        resource: None,
        action: Action::Ask,
        timeout: Some(Dur::from_secs(60)),
        otherwise: None,
    };
    let mut run = started_with(Setup::default(), vec![rule]);
    run.calls(0, vec![write("a.txt")], 10);
    approve(&mut run, "0-0-0", true);
    assert_eq!(run.state(0), blocked_on(BlockReason::Tool));
    let step = interrupt(&mut run, "0-0-0", 0);
    assert_eq!(asked(&step), repeat("0-0-0", "fs.write a.txt"));
    assert_eq!(run.state(0), blocked_on(BlockReason::Approval));
    approve(&mut run, "0-0-0", false);
    assert_eq!(run.answer(0), NOT_REPEATED);
}

#[test]
fn an_interrupted_call_waits_for_the_block_of_its_turn() {
    let mut run = started();
    run.calls(
        0,
        vec![
            write("a.txt"),
            ("sys_request_human", json!({ "question": "which one?" })),
        ],
        10,
    );
    let step = interrupt(&mut run, "0-0-0", 0);
    assert!(asked(&step).is_empty());
    assert_eq!(run.state(0), blocked_on(BlockReason::Operator));
    let step = run.step(Input::External {
        pid: Pid(0),
        event: ExternalEvent::OperatorReply {
            text: "the first".to_owned(),
            confidentiality: grusmi_abi::Confidentiality::Public,
        },
    });
    assert_eq!(asked(&step), repeat("0-0-0", "fs.write a.txt"));
    assert!(invocations(&step).is_empty());
    let step = approve(&mut run, "0-0-0", false);
    assert_eq!(invocations(&step).len(), 1);
}

#[test]
fn an_interrupted_call_of_a_suspended_process_still_asks() {
    let mut run = started_with(
        Setup {
            swapper: Box::new(support::SwapAfter(Dur::from_secs(1))),
            ..Setup::default()
        },
        Vec::new(),
    );
    run.calls(
        0,
        vec![
            write("a.txt"),
            ("sys_request_human", json!({ "question": "which one?" })),
        ],
        10,
    );
    let step = interrupt(&mut run, "0-0-0", 0);
    run.step(Input::TimerFired {
        timer: timer(&step).unwrap(),
    });
    assert_eq!(run.state(0), ProcessState::Suspended(BlockReason::Operator));
    let step = run.step(Input::External {
        pid: Pid(0),
        event: ExternalEvent::OperatorReply {
            text: "the first".to_owned(),
            confidentiality: grusmi_abi::Confidentiality::Public,
        },
    });
    assert_eq!(asked(&step), repeat("0-0-0", "fs.write a.txt"));
    let step = approve(&mut run, "0-0-0", true);
    assert_eq!(tool_runs(&step).len(), 1);
    let step = run.step(tool_done(0, "0-0-0"));
    assert_eq!(invocations(&step).len(), 1);
}

fn timer(step: &Step) -> Option<TimerId> {
    step.outputs.iter().find_map(|output| match output {
        Output::SetTimer { timer, .. } => Some(*timer),
        _ => None,
    })
}

#[test]
fn an_unanswered_repetition_is_denied_when_the_operator_has_a_timeout() {
    let mut run = started();
    run.calls(0, vec![write("a.txt")], 10);
    assert_eq!(timer(&interrupt(&mut run, "0-0-0", 0)), None);
    let mut run = started_with(
        Setup {
            operator_timeout: Some(Dur::from_secs(60)),
            ..Setup::default()
        },
        Vec::new(),
    );
    run.calls(0, vec![write("a.txt")], 10);
    let step = interrupt(&mut run, "0-0-0", 0);
    let step = run.step(Input::TimerFired {
        timer: timer(&step).unwrap(),
    });
    assert!(step.trace.contains(&TraceEvent::ApprovalExpired {
        pid: Pid(0),
        call_id: "0-0-0".to_owned(),
        allow: false,
    }));
    assert_eq!(run.answer(0), NOT_REPEATED);
}

#[test]
fn a_process_that_waits_to_repeat_a_call_frees_its_slot() {
    let mut run = started_with(
        Setup {
            multiprogramming: 1,
            ..Setup::default()
        },
        Vec::new(),
    );
    run.calls(0, vec![write("a.txt")], 10);
    let step = run.step(support::job_spec(1));
    interrupt(&mut run, "0-0-0", 0);
    assert_eq!(run.state(0), blocked_on(BlockReason::Approval));
    assert_eq!(
        invocations(&step)
            .iter()
            .map(|(pid, _, _)| *pid)
            .collect::<Vec<_>>(),
        [Pid(1)]
    );
}

#[test]
fn an_interruption_of_a_call_nobody_waits_for_is_ignored() {
    let mut run = started();
    run.calls(0, vec![write("a.txt")], 10);
    run.step(tool_done(0, "0-0-0"));
    let step = interrupt(&mut run, "0-0-0", 0);
    assert_eq!(step.trace, [TraceEvent::StaleIgnored { pid: Pid(0) }]);
    assert!(step.outputs.is_empty());
}

#[test]
fn only_calls_without_effects_may_repeat_on_their_own() {
    let run = started();
    assert!(run.kernel.repeats("fs.read"));
    assert!(!run.kernel.repeats("fs.write"));
    assert!(!run.kernel.repeats("gone.op"));
}
