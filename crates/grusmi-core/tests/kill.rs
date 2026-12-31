mod support;

use grusmi_abi::{
    BlockReason, CoreId, Dur, FailReason, Input, JobId, Output, Pid, ProcessState,
    SYS_REQUEST_HUMAN, TimerId, TraceEvent, Ts, TurnId,
};
use serde_json::json;
use support::{Setup, SwapAfter, T0, call, completed, finished, invocations, job_spec, tool_done};

fn kill(job: u64) -> Input {
    Input::KillJob { job: JobId(job) }
}

fn killed() -> Option<ProcessState> {
    Some(ProcessState::Failed(FailReason::Killed))
}

#[test]
fn killing_a_queued_job_cancels_it() {
    let mut kernel = Setup {
        multiprogramming: 1,
        ..Setup::default()
    }
    .build();
    kernel.handle(T0, job_spec(0));
    kernel.handle(T0, job_spec(1));
    let step = kernel.handle(Ts(5), kill(1));
    assert_eq!(step.trace, vec![TraceEvent::JobCancelled { job: JobId(1) }]);
    assert_eq!(kernel.queued_jobs(), 0);
    let step = kernel.handle(Ts(10), finished(0, 0, 100));
    assert!(invocations(&step).is_empty());
    assert_eq!(kernel.process_state(Pid(1)), None);
}

#[test]
fn killing_a_calling_process_frees_its_core_for_the_next_job() {
    let mut kernel = Setup {
        multiprogramming: 1,
        ..Setup::default()
    }
    .build();
    kernel.handle(T0, job_spec(0));
    kernel.handle(T0, job_spec(1));
    let step = kernel.handle(Ts(5), kill(0));
    assert_eq!(kernel.process_state(Pid(0)), killed());
    assert!(step.trace.contains(&TraceEvent::JobFinished {
        job: JobId(0),
        pid: Pid(0),
        ok: false
    }));
    assert_eq!(
        invocations(&step),
        vec![(Pid(1), TurnId(1), CoreId::new("c1"))]
    );
    assert_eq!(kernel.check_invariants(), Ok(()));
}

#[test]
fn late_replies_to_a_killed_process_are_stale() {
    let mut kernel = Setup::default().build();
    kernel.handle(T0, job_spec(0));
    kernel.handle(Ts(5), kill(0));
    let step = kernel.handle(Ts(10), completed(0, 0, Some("done"), Vec::new(), 100));
    assert_eq!(step.trace, vec![TraceEvent::StaleIgnored { pid: Pid(0) }]);
    assert_eq!(kernel.process_state(Pid(0)), killed());
    assert_eq!(kernel.core_in_flight(&CoreId::new("c1")), Some(0));
}

#[test]
fn killing_a_blocked_process_cancels_its_suspend_timer() {
    let mut kernel = Setup {
        swapper: Box::new(SwapAfter(Dur::from_mins(10))),
        ..Setup::default()
    }
    .build();
    kernel.handle(T0, job_spec(0));
    let ask = call("h1", SYS_REQUEST_HUMAN, json!({ "question": "merge?" }));
    kernel.handle(Ts(10), completed(0, 0, None, vec![ask], 100));
    let step = kernel.handle(Ts(20), kill(0));
    assert!(
        step.outputs
            .contains(&Output::CancelTimer { timer: TimerId(0) })
    );
    assert_eq!(kernel.process_state(Pid(0)), killed());
}

#[test]
fn killing_a_resolving_process_drops_its_pending_tools() {
    let mut kernel = Setup::default().build();
    kernel.handle(T0, job_spec(0));
    kernel.handle(
        Ts(10),
        completed(0, 0, None, vec![call("r1", "fs.read", json!({}))], 100),
    );
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Blocked(BlockReason::Tool))
    );
    kernel.handle(Ts(20), kill(0));
    let step = kernel.handle(Ts(30), tool_done(0, "r1"));
    assert_eq!(step.trace, vec![TraceEvent::StaleIgnored { pid: Pid(0) }]);
    assert_eq!(kernel.check_invariants(), Ok(()));
}

#[test]
fn killing_a_finished_or_unknown_job_changes_nothing() {
    let mut kernel = Setup::default().build();
    kernel.handle(T0, job_spec(0));
    kernel.handle(Ts(10), finished(0, 0, 100));
    let step = kernel.handle(Ts(20), kill(0));
    assert!(step.outputs.is_empty() && step.trace.is_empty(), "{step:?}");
    let step = kernel.handle(Ts(30), kill(9));
    assert!(step.outputs.is_empty() && step.trace.is_empty(), "{step:?}");
    assert_eq!(kernel.process_state(Pid(0)), Some(ProcessState::Done));
}
