mod support;

use grusmi_abi::{
    BlockReason, CoreId, Dur, ExternalEvent, Input, Output, Pid, ProcessState, SYS_REQUEST_HUMAN,
    TimerId, ToolCall, TraceEvent, Ts, TurnId,
};
use serde_json::json;
use support::{
    Setup, SwapAfter, T0, call, completed, finished, invocations, job_spec, tool_done, tool_runs,
};

fn question(id: &str) -> ToolCall {
    call(id, SYS_REQUEST_HUMAN, json!({ "question": "merge?" }))
}

#[test]
fn a_question_blocks_after_quick_tools_and_releases_the_slot() {
    let mut kernel = Setup {
        multiprogramming: 1,
        ..Setup::default()
    }
    .build();
    kernel.handle(T0, job_spec(0));
    kernel.handle(T0, job_spec(1));
    let calls = vec![call("r1", "fs.read", json!({})), question("t1")];
    let step = kernel.handle(Ts(10), completed(0, 0, None, calls, 100));
    assert_eq!(tool_runs(&step).len(), 1);
    assert_eq!(
        invocations(&step),
        vec![(Pid(1), TurnId(1), CoreId::new("c1"))]
    );
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Blocked(BlockReason::Tool))
    );
    kernel.handle(Ts(20), tool_done(0, "r1"));
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Blocked(BlockReason::Operator))
    );
    assert_eq!(kernel.queued_jobs(), 0);
}

#[test]
fn blocked_processes_keep_their_slot_when_they_count() {
    let mut kernel = Setup {
        multiprogramming: 1,
        counts_blocked: true,
        ..Setup::default()
    }
    .build();
    kernel.handle(T0, job_spec(0));
    kernel.handle(T0, job_spec(1));
    let step = kernel.handle(Ts(10), completed(0, 0, None, vec![question("t1")], 100));
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Blocked(BlockReason::Operator))
    );
    assert_eq!(kernel.queued_jobs(), 1);
    assert!(invocations(&step).is_empty());
    let step = kernel.handle(Ts(20), operator_reply("yes"));
    assert_eq!(
        invocations(&step),
        vec![(Pid(0), TurnId(1), CoreId::new("c1"))]
    );
}

#[test]
fn woken_processes_wait_for_a_slot_and_go_before_new_jobs() {
    let mut kernel = Setup {
        multiprogramming: 1,
        ..Setup::default()
    }
    .build();
    kernel.handle(T0, job_spec(0));
    kernel.handle(Ts(10), completed(0, 0, None, vec![question("t1")], 100));
    kernel.handle(Ts(20), job_spec(1));
    kernel.handle(Ts(30), job_spec(2));
    kernel.handle(Ts(40), operator_reply("yes"));
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Blocked(BlockReason::Operator))
    );
    let step = kernel.handle(Ts(50), finished(1, 1, 10));
    assert_eq!(
        invocations(&step),
        vec![(Pid(0), TurnId(2), CoreId::new("c1"))]
    );
    assert_eq!(kernel.queued_jobs(), 1);
}

#[test]
fn operator_requests_ask_and_resume_with_the_reply() {
    let mut kernel = Setup::default().build();
    kernel.handle(T0, job_spec(0));
    let ask = call("h1", SYS_REQUEST_HUMAN, json!({ "question": "merge?" }));
    let step = kernel.handle(Ts(10), completed(0, 0, None, vec![ask], 100));
    assert!(step.outputs.contains(&Output::AskOperator {
        pid: Pid(0),
        question: "merge?".to_owned()
    }));
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Blocked(BlockReason::Operator))
    );
    let reply = Input::External {
        pid: Pid(0),
        event: ExternalEvent::OperatorReply {
            text: "yes".to_owned(),
            confidentiality: grusmi_abi::Confidentiality::Public,
        },
    };
    let step = kernel.handle(Ts(20), reply);
    assert_eq!(
        invocations(&step),
        vec![(Pid(0), TurnId(1), CoreId::new("c1"))]
    );
    let last = kernel
        .process_messages(Pid(0))
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(last.tool_call_id.as_deref(), Some("h1"));
    assert_eq!(last.text.as_deref(), Some("yes"));
}

fn operator_reply(text: &str) -> Input {
    Input::External {
        pid: Pid(0),
        event: ExternalEvent::OperatorReply {
            text: text.to_owned(),
            confidentiality: grusmi_abi::Confidentiality::Public,
        },
    }
}

#[test]
fn the_swapper_suspends_long_blocks_and_swaps_them_back_in() {
    let mut kernel = Setup {
        swapper: Box::new(SwapAfter(Dur::from_mins(10))),
        ..Setup::default()
    }
    .build();
    kernel.handle(T0, job_spec(0));
    let ask = call("h1", SYS_REQUEST_HUMAN, json!({ "question": "merge?" }));
    let step = kernel.handle(Ts(10), completed(0, 0, None, vec![ask], 100));
    assert!(step.outputs.contains(&Output::SetTimer {
        timer: TimerId(0),
        at: Ts(600_010)
    }));
    let step = kernel.handle(Ts(600_010), Input::TimerFired { timer: TimerId(0) });
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Suspended(BlockReason::Operator))
    );
    assert!(step.trace.contains(&TraceEvent::SwappedOut { pid: Pid(0) }));
    let step = kernel.handle(Ts(700_000), operator_reply("yes"));
    assert!(step.trace.contains(&TraceEvent::SwappedIn { pid: Pid(0) }));
    assert_eq!(
        invocations(&step),
        vec![(Pid(0), TurnId(1), CoreId::new("c1"))]
    );
}

#[test]
fn unblocking_before_the_threshold_cancels_the_timer() {
    let mut kernel = Setup {
        swapper: Box::new(SwapAfter(Dur::from_mins(10))),
        ..Setup::default()
    }
    .build();
    kernel.handle(T0, job_spec(0));
    let ask = call("h1", SYS_REQUEST_HUMAN, json!({ "question": "merge?" }));
    kernel.handle(Ts(10), completed(0, 0, None, vec![ask], 100));
    let step = kernel.handle(Ts(20), operator_reply("yes"));
    assert!(
        step.outputs
            .contains(&Output::CancelTimer { timer: TimerId(0) })
    );
    let step = kernel.handle(Ts(600_010), Input::TimerFired { timer: TimerId(0) });
    assert!(step.trace.is_empty());
}

#[test]
fn only_one_blocking_call_is_allowed_per_turn() {
    let mut kernel = Setup::default().build();
    kernel.handle(T0, job_spec(0));
    let calls = vec![question("t1"), question("h1")];
    kernel.handle(Ts(10), completed(0, 0, None, calls, 100));
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Blocked(BlockReason::Operator))
    );
    let history = kernel.process_messages(Pid(0)).unwrap();
    let rejected = history
        .iter()
        .find(|message| message.tool_call_id.as_deref() == Some("h1"))
        .unwrap();
    assert!(rejected.text.as_deref().unwrap().starts_with("rejected"));
}

fn reads(pid: u64, turn: u64) -> Input {
    completed(pid, turn, None, vec![call("r1", "fs.read", json!({}))], 100)
}

fn one_place() -> Setup {
    Setup {
        multiprogramming: 1,
        ..Setup::default()
    }
}

#[test]
fn a_tool_blocks_its_process_and_the_next_job_takes_the_model() {
    let mut kernel = one_place().build();
    kernel.handle(T0, job_spec(0));
    kernel.handle(T0, job_spec(1));
    let step = kernel.handle(Ts(10), reads(0, 0));
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Blocked(BlockReason::Tool))
    );
    assert_eq!(
        invocations(&step),
        vec![(Pid(1), TurnId(1), CoreId::new("c1"))]
    );
    kernel.check_invariants().unwrap();
}

#[test]
fn a_process_back_from_a_tool_queues_before_the_new_jobs() {
    let mut kernel = one_place().build();
    for job in 0..3 {
        kernel.handle(T0, job_spec(job));
    }
    kernel.handle(Ts(10), reads(0, 0));
    let step = kernel.handle(Ts(20), tool_done(0, "r1"));
    assert!(invocations(&step).is_empty());
    kernel.check_invariants().unwrap();
    let step = kernel.handle(Ts(30), finished(1, 1, 10));
    assert_eq!(
        invocations(&step),
        vec![(Pid(0), TurnId(2), CoreId::new("c1"))]
    );
    assert_eq!(kernel.queued_jobs(), 1);
}

#[test]
fn too_many_processes_waiting_for_tools_hold_back_the_new_jobs() {
    let mut kernel = Setup {
        max_waiting: 2,
        ..one_place()
    }
    .build();
    for job in 0..3 {
        kernel.handle(T0, job_spec(job));
    }
    kernel.handle(Ts(10), reads(0, 0));
    let step = kernel.handle(Ts(20), reads(1, 1));
    assert!(invocations(&step).is_empty());
    assert_eq!(kernel.queued_jobs(), 1);
    kernel.handle(Ts(30), tool_done(0, "r1"));
    let step = kernel.handle(Ts(40), finished(0, 2, 10));
    assert_eq!(kernel.queued_jobs(), 0);
    assert_eq!(invocations(&step).len(), 1);
}

#[test]
fn a_lock_taken_beside_a_tool_does_not_hold_the_turn_back() {
    let mut kernel = one_place().build();
    kernel.handle(T0, job_spec(0));
    let lock = call("l1", "sys_acquire", json!({ "name": "job/x" }));
    let calls = vec![call("r1", "fs.read", json!({})), lock];
    kernel.handle(Ts(10), completed(0, 0, None, calls, 100));
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Blocked(BlockReason::Tool))
    );
    let step = kernel.handle(Ts(20), tool_done(0, "r1"));
    assert_eq!(invocations(&step).len(), 1);
}
