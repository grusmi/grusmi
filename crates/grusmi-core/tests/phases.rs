mod support;

use grusmi_abi::{
    BlockReason, CoreSize, Dur, ExternalEvent, Input, Output, Pid, ProcessState, ReclaimCause,
    SYS_REQUEST_HUMAN, TraceEvent,
};
use grusmi_core::{Step, data_frame};
use serde_json::json;
use support::{Run, Setup, SwapAfter, core, submitted, task};

fn started(size: CoreSize) -> Run {
    let mut spec = core("c1", 8);
    spec.size = size;
    let kernel = Setup {
        cores: vec![spec],
        multiprogramming: 8,
        swapper: Box::new(SwapAfter(Dur::from_mins(10))),
        ..Setup::default()
    }
    .build();
    let mut run = Run::new(kernel);
    run.step(submitted(0, task("fs.read, sys_clone, sys_request_human")));
    run
}

fn read(run: &mut Run, output: String) -> Step {
    let turn = run.turns[&0];
    run.call(0, "fs.read", json!({ "path": "x" }));
    run.step(Input::ToolCompleted {
        pid: Pid(0),
        call_id: format!("0-{turn}-0"),
        output,
        failed: false,
    })
}

fn phase_evictions(step: &Step) -> Vec<String> {
    step.trace
        .iter()
        .filter_map(|event| match event {
            TraceEvent::Reclaimed {
                cause: ReclaimCause::Phase,
                evicted,
                ..
            } => Some(evicted.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

fn wait_for_a_child(run: &mut Run) -> Step {
    run.call(0, "sys_clone", json!({ "mode": "fork" }));
    run.call(0, "sys_wait", json!({}));
    assert_eq!(run.state(0), ProcessState::Blocked(BlockReason::Child));
    run.call(1, "sys_exit", json!({ "result": "done" }))
}

#[test]
fn the_results_before_a_wait_leave_the_context_when_the_child_returns() {
    let mut run = started(CoreSize::Large);
    read(&mut run, "a".repeat(4_000));
    let step = wait_for_a_child(&mut run);
    assert!(run.answer(0).ends_with(&data_frame("agent 1", "done")));
    assert_eq!(phase_evictions(&step), ["result:0:3"]);
}

#[test]
fn a_phase_change_evicts_nothing_when_only_small_cores_serve() {
    let mut run = started(CoreSize::Small);
    read(&mut run, "a".repeat(4_000));
    let step = wait_for_a_child(&mut run);
    assert!(phase_evictions(&step).is_empty());
}

#[test]
fn a_resumed_process_drops_the_results_of_its_previous_phase() {
    let mut run = started(CoreSize::Large);
    read(&mut run, "a".repeat(4_000));
    let step = run.call(0, SYS_REQUEST_HUMAN, json!({ "question": "merge?" }));
    let timer = step
        .outputs
        .iter()
        .find_map(|output| match output {
            Output::SetTimer { timer, .. } => Some(*timer),
            _ => None,
        })
        .expect("a wait for a person arms the suspend timer");
    run.step(Input::TimerFired { timer });
    assert_eq!(run.state(0), ProcessState::Suspended(BlockReason::Operator));
    let step = run.step(Input::External {
        pid: Pid(0),
        event: ExternalEvent::OperatorReply {
            text: "yes".to_owned(),
            confidentiality: grusmi_abi::Confidentiality::Public,
        },
    });
    assert_eq!(phase_evictions(&step), ["result:0:3"]);
}

#[test]
fn a_turn_without_a_phase_change_keeps_old_results() {
    let mut run = started(CoreSize::Large);
    read(&mut run, "a".repeat(4_000));
    let step = read(&mut run, "b".repeat(4_000));
    assert!(phase_evictions(&step).is_empty());
}
