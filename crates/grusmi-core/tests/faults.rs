mod support;

use grusmi_abi::{
    CoreId, CpuError, Dur, ExternalEvent, FailReason, Input, JobId, Output, Pid, ProcessState,
    TimerId, TraceEvent, Ts, TurnId,
};
use grusmi_core::Kernel;
use serde_json::json;
use support::{Run, Setup, T0, call, completed, invocations, job_spec, submitted, task, tool_done};

fn failed(turn: u64, error: CpuError) -> Input {
    Input::TurnFailed {
        pid: Pid(0),
        turn: TurnId(turn),
        error,
    }
}

fn transient() -> CpuError {
    CpuError::Transient { retry_after: None }
}

fn started() -> Kernel {
    let mut kernel = Setup::default().build();
    kernel.handle(T0, job_spec(0));
    kernel
}

#[test]
fn transient_failures_back_off_before_retrying() {
    let mut kernel = started();
    let step = kernel.handle(Ts(100), failed(0, transient()));
    assert!(step.outputs.contains(&Output::SetTimer {
        timer: TimerId(0),
        at: Ts(1_100)
    }));
    assert!(invocations(&step).is_empty());
    assert_eq!(kernel.process_state(Pid(0)), Some(ProcessState::Ready));
    let step = kernel.handle(Ts(1_100), Input::TimerFired { timer: TimerId(0) });
    assert_eq!(
        invocations(&step),
        vec![(Pid(0), TurnId(1), CoreId::new("c1"))]
    );
}

#[test]
fn retry_after_hints_override_the_backoff() {
    let mut kernel = started();
    let hinted = CpuError::Transient {
        retry_after: Some(Dur::from_secs(30)),
    };
    let step = kernel.handle(Ts(100), failed(0, hinted));
    assert!(step.outputs.contains(&Output::SetTimer {
        timer: TimerId(0),
        at: Ts(30_100)
    }));
}

#[test]
fn permanent_errors_fail_the_process() {
    let mut kernel = started();
    kernel.handle(
        Ts(100),
        failed(
            0,
            CpuError::Permanent {
                reason: "bad request".to_owned(),
            },
        ),
    );
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Failed(FailReason::Permanent))
    );
    assert_eq!(kernel.core_in_flight(&CoreId::new("c1")), Some(0));
}

#[test]
fn retries_are_bounded() {
    let mut kernel = started();
    for attempt in 0..6 {
        kernel.handle(Ts(attempt * 100_000), failed(attempt, transient()));
        if attempt < 5 {
            kernel.handle(
                Ts(attempt * 100_000 + 90_000),
                Input::TimerFired {
                    timer: TimerId(attempt),
                },
            );
        }
    }
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Failed(FailReason::RetriesExhausted))
    );
}

#[test]
fn going_offline_fails_calls_in_flight_and_stops_dispatch() {
    let mut kernel = started();
    let c1 = CoreId::new("c1");
    let step = kernel.handle(
        Ts(50),
        Input::CoreStatus {
            core: c1.clone(),
            online: false,
        },
    );
    assert!(step.trace.contains(&TraceEvent::CoreChanged {
        core: c1.clone(),
        online: false
    }));
    assert!(step.trace.contains(&TraceEvent::Retried {
        pid: Pid(0),
        attempt: 1
    }));
    assert_eq!(kernel.process_state(Pid(0)), Some(ProcessState::Ready));
    assert!(invocations(&step).is_empty());
    let late = kernel.handle(Ts(60), completed(0, 0, Some("late"), vec![], 10));
    assert!(
        late.trace
            .contains(&TraceEvent::StaleIgnored { pid: Pid(0) })
    );
    assert_eq!(kernel.process_state(Pid(0)), Some(ProcessState::Ready));
    let back = kernel.handle(
        Ts(2_000),
        Input::CoreStatus {
            core: c1.clone(),
            online: true,
        },
    );
    assert_eq!(invocations(&back), vec![(Pid(0), TurnId(1), c1)]);
}

#[test]
fn unavailable_errors_take_the_core_offline() {
    let mut kernel = started();
    kernel.handle(Ts(100), failed(0, CpuError::Unavailable));
    assert_eq!(kernel.core_online(&CoreId::new("c1")), Some(false));
    assert_eq!(kernel.process_state(Pid(0)), Some(ProcessState::Ready));
}

#[test]
fn invariants_hold_through_a_mixed_scenario() {
    let mut kernel = Setup {
        multiprogramming: 2,
        ..Setup::default()
    }
    .build();
    let inputs = vec![
        (Ts(0), job_spec(0)),
        (Ts(0), job_spec(1)),
        (Ts(0), job_spec(2)),
        (
            Ts(10),
            completed(
                0,
                0,
                None,
                vec![
                    call("r1", "fs.read", json!({})),
                    call("t1", "sys_request_human", json!({ "question": "which?" })),
                ],
                100,
            ),
        ),
        (Ts(20), tool_done(0, "r1")),
        (
            Ts(30),
            completed(1, 1, None, vec![call("r2", "fs.read", json!({}))], 50),
        ),
        (
            Ts(40),
            Input::CoreStatus {
                core: CoreId::new("c1"),
                online: false,
            },
        ),
        (Ts(50), tool_done(1, "r2")),
        (
            Ts(60),
            Input::External {
                pid: Pid(0),
                event: ExternalEvent::OperatorReply {
                    text: "that one".to_owned(),
                    confidentiality: grusmi_abi::Confidentiality::Public,
                },
            },
        ),
        (
            Ts(2_000),
            Input::CoreStatus {
                core: CoreId::new("c1"),
                online: true,
            },
        ),
    ];
    for (now, input) in inputs {
        kernel.handle(now, input);
        assert_eq!(kernel.check_invariants(), Ok(()));
    }
}

#[test]
fn a_rejected_request_tells_what_the_provider_said() {
    let mut kernel = started();
    let error = CpuError::Permanent {
        reason: "http 400: a signature is missing".to_owned(),
    };
    let step = kernel.handle(Ts(100), failed(0, error));
    let told = step.trace.iter().find_map(|event| match event {
        TraceEvent::ProgramFinished { output, .. } => Some(output.as_str()),
        _ => None,
    });
    let told = told.unwrap();
    assert!(
        told.ends_with("the model rejected the request: http 400: a signature is missing"),
        "{told}"
    );
}

fn rejected_after(read: Option<&str>) -> Kernel {
    let mut run = Run::new(Setup::default().build());
    run.step(submitted(0, task("fs.read")));
    if let Some(path) = read {
        let turn = run.turns[&0];
        run.call(0, "fs.read", json!({ "path": path }));
        run.step(tool_done(0, &format!("0-{turn}-0")));
    }
    let error = CpuError::Permanent {
        reason: "http 400: the input was: hunter2".to_owned(),
    };
    run.step(failed(run.turns[&0], error));
    run.kernel
}

#[test]
fn a_rejection_is_as_confidential_as_the_request_it_may_quote() {
    let kernel = rejected_after(Some("notes.txt"));
    assert!(kernel.has_confidential_failure(JobId(0)));
    assert!(kernel.job_output(JobId(0)).unwrap().contains("hunter2"));
    assert!(!rejected_after(None).has_confidential_failure(JobId(0)));
}
