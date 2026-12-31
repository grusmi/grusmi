mod support;

use std::collections::BTreeMap;

use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::{
    Confidentiality, CoreSpec, FailReason, Finish, Input, JobId, JobSpec, Output, Pid,
    ProcessState, SYS_EXIT, TimerId, TraceEvent,
};
use grusmi_core::{Budget, Step, ToolInfo};
use serde_json::{Value, json};
use support::{
    Run, Setup, acting, acting_with, completed, core, invocations, submitted, tool_done, tool_runs,
};

const CHECKER: &str = "Program p\n\nAgent using inbox/, up to 1 action, as a check with outcome (one of done or failed) and summary, into it:\n  Check it.\nReturn it\n";
const READER: &str =
    "Program p\n\nAgent using inbox/, up to 1 action, into it:\n  Look.\nReturn it\n";

fn started_with(setup: Setup, job_spec: JobSpec) -> (Run, Step) {
    let setup = Setup {
        budget: Budget {
            soft_tokens: 1_000_000,
            hard_tokens: 1_000_000,
        },
        ..setup
    };
    let mut run = Run::new(setup.build());
    let step = run.step(submitted(0, job_spec));
    (run, step)
}

fn in_its_last_turn(source: &str) -> Run {
    let (mut run, _) = started_with(Setup::default(), JobSpec::new(acting(source)));
    let step = run.call(0, "fs.read", json!({ "path": "inbox/a.txt" }));
    let (_, call_id, _) = tool_runs(&step).remove(0);
    run.step(tool_done(0, &call_id));
    run
}

fn says(run: &mut Run, text: &str) -> Step {
    let turn = run.turns[&0];
    run.step(completed(0, turn, Some(text), Vec::new(), 10))
}

fn cut(run: &mut Run, text: &str) -> Step {
    let mut input = completed(0, run.turns[&0], Some(text), Vec::new(), 10);
    if let Input::TurnCompleted { response, .. } = &mut input {
        response.finish = Finish::Length;
        response.usage.output = 8_192;
    }
    run.step(input)
}

fn output(run: &Run) -> String {
    run.kernel.job_output(JobId(0)).unwrap_or_default()
}

fn checked() -> Value {
    json!({ "outcome": "failed", "summary": "two tests failed" })
}

#[test]
fn the_result_of_an_agent_is_not_the_closing_it_owes_in_its_last_turn() {
    let mut run = in_its_last_turn(CHECKER);
    says(&mut run, &checked().to_string());
    assert_eq!(output(&run), "line 3: the agent used its 1 action");

    let mut run = in_its_last_turn(CHECKER);
    let almost = json!({ "outcome": "done", "result": checked(), "note": "x" });
    says(&mut run, &almost.to_string());
    assert!(run.kernel.job_end(JobId(0)).is_none());
    let closing = json!({ "outcome": "done", "result": checked() });
    says(&mut run, &closing.to_string());
    assert!(run.kernel.job_end(JobId(0)).unwrap().ok);
}

#[test]
fn a_cut_answer_in_the_last_turn_of_an_agent_is_asked_for_again() {
    let mut run = in_its_last_turn(READER);
    let step = cut(&mut run, "I looked at everything and");
    assert_eq!(invocations(&step).len(), 1);
    run.call(
        0,
        SYS_EXIT,
        json!({ "outcome": "done", "result": "all good" }),
    );
    assert_eq!(output(&run), "all good");
}

#[test]
fn an_agent_always_cut_in_its_last_turn_fails_for_that_and_not_for_its_actions() {
    let mut run = in_its_last_turn(READER);
    for _ in 0..3 {
        cut(&mut run, "I looked at everything and");
    }
    assert_eq!(
        run.state(0),
        ProcessState::Failed(FailReason::ResultRejected)
    );
    assert_eq!(output(&run), "line 3: the answer was cut at 8192 tokens");
}

#[test]
fn a_repair_in_a_branch_that_a_secret_decided_changes_to_another_public_core() {
    let source = "Program p\nInput report (public): x\nInput quiet: x, as yes or no\n\nIf quiet is no:\n  Sum up {report}, into summary\n  Tell the operator {summary}\nReturn \"done\"\n";
    let public = |id: &str, window: u64| CoreSpec {
        context_window: window,
        max_confidentiality: Confidentiality::Public,
        ..core(id, 4)
    };
    let setup = Setup {
        cores: vec![public("narrow", 32_768), public("wide", 200_000)],
        ..Setup::default()
    };
    let job_spec = JobSpec {
        arguments: BTreeMap::from([
            ("report".to_owned(), "ñ".repeat(88_000)),
            ("quiet".to_owned(), "no".to_owned()),
        ]),
        ..JobSpec::new(acting(source))
    };
    let used = |step: &Step| -> Vec<String> {
        let used = invocations(step).into_iter();
        used.map(|(_, _, core)| core.0).collect()
    };
    let (mut run, step) = started_with(setup, job_spec);
    assert_eq!(used(&step), ["narrow"]);
    let prose = "x".repeat(1_500);
    let step = run.step(completed(0, 0, Some(&prose), Vec::new(), 20_000));
    assert_eq!(used(&step), ["wide"]);
    let moved_for_a_secret = |event: &TraceEvent| matches!(event, TraceEvent::Migrated { .. });
    assert!(!step.trace.iter().any(moved_for_a_secret));
    let step = run.call(0, SYS_EXIT, json!({ "outcome": "done", "result": "short" }));
    let told = step.trace.iter().find_map(|event| match event {
        TraceEvent::OperatorTold { confidential, .. } => Some(*confidential),
        _ => None,
    });
    assert_eq!(told, Some(true));
}

fn mail() -> OpSpec {
    OpSpec {
        name: "mail.send".to_owned(),
        description: "Send a message".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": { "text": { "type": "string" }, "to": { "type": "string" } },
            "required": ["text", "to"]
        }),
        confidentiality: Confidentiality::Public,
        exports: true,
        effects: true,
        class: OpClass::Emit,
        mode: Some("send".to_owned()),
        destinations: vec!["to".to_owned()],
        phrases: vec!["Send {text} to {to}".to_owned()],
        returns: None,
    }
}

fn deadline(step: &Step) -> TimerId {
    step.outputs
        .iter()
        .find_map(|output| match output {
            Output::SetTimer { timer, .. } => Some(*timer),
            _ => None,
        })
        .expect("the agent has a deadline")
}

#[test]
fn a_round_out_of_time_ends_a_loop_that_sends_and_nothing_else_goes_out() {
    let source = "Program p\nInput cities (public): x, as a list of text\n\nFor each city in {cities}, up to 6 messages:\n  Agent using mail to send to a@x.com, up to 5 minutes and 2 messages:\n    Tell them about {city}.\nReturn \"done\"\n";
    let op = mail();
    let tool = ToolInfo {
        name: op.name.clone(),
        description: op.description.clone(),
        parameters: op.parameters.clone(),
        confidentiality: op.confidentiality,
        exports: op.exports,
        effects: op.effects,
        ceiling: Confidentiality::Public,
        class: op.class,
        destinations: op.destinations.clone(),
        lists_a_folder: false,
    };
    let setup = Setup {
        cores: vec![core("c1", 4)],
        extra_tools: vec![tool],
        ..Setup::default()
    };
    let cities = json!(["lima", "quito", "bogota"]).to_string();
    let job_spec = JobSpec {
        arguments: BTreeMap::from([("cities".to_owned(), cities)]),
        ..JobSpec::new(acting_with(&[op], source))
    };
    let (mut run, step) = started_with(setup, job_spec);
    let first = deadline(&step);
    let step = run.call(0, "mail.send", json!({ "text": "hello", "to": "a@x.com" }));
    let (_, call_id, _) = tool_runs(&step).remove(0);
    run.step(tool_done(0, &call_id));
    let closing = json!({ "outcome": "done", "result": "told" });
    let step = run.call(0, SYS_EXIT, closing);
    assert!(step.outputs.contains(&Output::CancelTimer { timer: first }));
    let second = deadline(&step);
    let step = run.call(1, "mail.send", json!({ "text": "hello", "to": "a@x.com" }));
    let (_, call_id, _) = tool_runs(&step).remove(0);

    let step = run.step(Input::TimerFired { timer: second });
    assert!(tool_runs(&step).is_empty());
    assert!(invocations(&step).is_empty());
    assert_eq!(
        run.state(1),
        ProcessState::Failed(FailReason::MinutesSpent { minutes: 5 })
    );
    assert!(run.kernel.process_state(Pid(2)).is_none());
    assert_eq!(
        output(&run),
        "line 5, item 2 of 3: the agent used its 5 minutes"
    );

    let late = run.step(tool_done(1, &call_id));
    assert_eq!(late.outputs, []);
}
