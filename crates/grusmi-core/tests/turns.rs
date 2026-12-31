mod support;

use grusmi_abi::{
    BlockReason, CoreId, FailReason, Input, JobId, Output, Pid, ProcessState, RunPhase, SYS_EXIT,
    TraceEvent, Ts, TurnId,
};
use grusmi_core::{Budget, Step};
use serde_json::json;
use support::{
    Oldest, Setup, T0, call, completed, finished, invocations, job_spec, tool_done, tool_runs,
};

#[test]
fn a_text_only_reply_does_not_end_the_process() {
    let mut kernel = Setup::default().build();
    kernel.handle(T0, job_spec(0));
    kernel.handle(T0, job_spec(1));
    let step = kernel.handle(Ts(10), completed(0, 0, Some("all done"), vec![], 100));
    assert_ne!(kernel.process_state(Pid(0)), Some(ProcessState::Done));
    assert_eq!(kernel.process_result(Pid(0)), None);
    assert!(step.trace.contains(&TraceEvent::ResultRejected {
        pid: Pid(0),
        attempt: 1,
        problem: "the step ended without declaring a closing".to_owned(),
    }));
}

#[test]
fn a_written_closing_ends_the_process_like_sys_exit() {
    let mut kernel = Setup::default().build();
    kernel.handle(T0, job_spec(0));
    kernel.handle(T0, job_spec(1));
    let closing = r#"{"outcome":"done","result":"all done"}"#;
    let step = kernel.handle(Ts(10), completed(0, 0, Some(closing), vec![], 100));
    assert_eq!(kernel.process_state(Pid(0)), Some(ProcessState::Done));
    assert_eq!(kernel.job_output(JobId(0)).as_deref(), Some("all done"));
    assert_eq!(
        invocations(&step),
        vec![(Pid(1), TurnId(1), CoreId::new("c1"))]
    );
}

#[test]
fn sys_exit_returns_its_result() {
    let mut kernel = Setup::default().build();
    kernel.handle(T0, job_spec(0));
    kernel.handle(
        Ts(10),
        completed(
            0,
            0,
            None,
            vec![call("x", SYS_EXIT, json!({ "result": "patched" }))],
            100,
        ),
    );
    assert_eq!(kernel.process_state(Pid(0)), Some(ProcessState::Done));
    assert_eq!(kernel.job_output(JobId(0)).as_deref(), Some("patched"));
    assert_eq!(kernel.process_tokens(Pid(0)), Some(100));
}

#[test]
fn a_tool_blocks_its_process_and_frees_the_core() {
    let mut kernel = Setup::default().build();
    kernel.handle(T0, job_spec(0));
    kernel.handle(T0, job_spec(1));
    let step = kernel.handle(
        Ts(10),
        completed(0, 0, None, vec![call("r1", "fs.read", json!({}))], 100),
    );
    assert_eq!(
        tool_runs(&step),
        vec![(Pid(0), "r1".to_owned(), "fs.read".to_owned())]
    );
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Blocked(BlockReason::Tool))
    );
    assert_eq!(
        invocations(&step),
        vec![(Pid(1), TurnId(1), CoreId::new("c1"))]
    );
    kernel.handle(Ts(20), finished(1, 1, 50));
    let step = kernel.handle(Ts(30), tool_done(0, "r1"));
    assert_eq!(
        invocations(&step),
        vec![(Pid(0), TurnId(2), CoreId::new("c1"))]
    );
    let history = kernel.process_messages(Pid(0)).unwrap();
    assert_eq!(history.last().unwrap().tool_call_id.as_deref(), Some("r1"));
}

#[test]
fn quantum_decides_between_continuing_and_requeueing() {
    for (quantum, requeued) in [(1, true), (100, false)] {
        let mut kernel = Setup {
            dispatch: Box::new(Oldest(quantum)),
            ..Setup::default()
        }
        .build();
        kernel.handle(T0, job_spec(0));
        let step = kernel.handle(
            Ts(10),
            completed(0, 0, None, vec![call("r1", "sys_mem_read", json!({}))], 100),
        );
        let went_ready = step.trace.iter().any(|event| {
            matches!(
                event,
                TraceEvent::StateChanged {
                    to: ProcessState::Ready,
                    ..
                }
            )
        });
        assert_eq!(went_ready, requeued, "quantum {quantum}");
        assert_eq!(invocations(&step).len(), 1);
    }
}

#[test]
fn unknown_tools_answer_that_they_are_not_granted() {
    let mut kernel = Setup::default().build();
    kernel.handle(T0, job_spec(0));
    kernel.handle(
        Ts(10),
        completed(0, 0, None, vec![call("u1", "rm.rf", json!({}))], 100),
    );
    let history = kernel.process_messages(Pid(0)).unwrap();
    let answer = history
        .iter()
        .find(|message| message.tool_call_id.as_deref() == Some("u1"))
        .unwrap();
    assert_eq!(
        answer.text.as_deref(),
        Some("error: EPERM: tool `rm.rf` is not granted")
    );
}

#[test]
fn stale_completions_are_ignored() {
    let mut kernel = Setup::default().build();
    kernel.handle(T0, job_spec(0));
    let step = kernel.handle(Ts(10), completed(0, 7, Some("late"), vec![], 10));
    assert!(
        step.trace
            .contains(&TraceEvent::StaleIgnored { pid: Pid(0) })
    );
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Running(RunPhase::Calling {
            core: CoreId::new("c1")
        }))
    );
}

fn sigxcpu(step: &Step, pid: u64) -> usize {
    step.outputs
        .iter()
        .find_map(|output| match output {
            Output::InvokeCpu {
                pid: id, request, ..
            } if id.0 == pid => Some(
                request
                    .messages
                    .iter()
                    .filter(|message| {
                        message
                            .text
                            .as_deref()
                            .is_some_and(|text| text.starts_with("SIGXCPU"))
                    })
                    .count(),
            ),
            _ => None,
        })
        .expect("expected a model call")
}

fn budgeted(job: u64, soft_tokens: u64, hard_tokens: u64) -> Input {
    let Input::JobSubmitted { job, mut job_spec } = job_spec(job) else {
        unreachable!();
    };
    job_spec.budget = Some(Budget {
        soft_tokens,
        hard_tokens,
    });
    Input::JobSubmitted { job, job_spec }
}

#[test]
fn the_soft_budget_warns_once_and_the_process_keeps_working() {
    let budget = Budget {
        soft_tokens: 100,
        hard_tokens: 1_000,
    };
    let mut kernel = Setup {
        budget,
        ..Setup::default()
    }
    .build();
    kernel.handle(T0, job_spec(0));
    let step = kernel.handle(
        Ts(10),
        completed(0, 0, None, vec![call("r1", "fs.read", json!({}))], 150),
    );
    assert!(
        step.trace
            .contains(&TraceEvent::BudgetWarned { job: JobId(0) })
    );
    let step = kernel.handle(Ts(20), tool_done(0, "r1"));
    assert_eq!(sigxcpu(&step, 0), 1);
    kernel.handle(
        Ts(30),
        completed(0, 1, None, vec![call("r2", "fs.read", json!({}))], 10),
    );
    let step = kernel.handle(Ts(40), tool_done(0, "r2"));
    assert_eq!(sigxcpu(&step, 0), 1);
    assert!(
        !step
            .trace
            .iter()
            .any(|event| matches!(event, TraceEvent::BudgetWarned { .. }))
    );
    assert!(!kernel.process_state(Pid(0)).unwrap().is_final());
}

#[test]
fn a_job_budget_below_the_kernel_applies() {
    let mut kernel = Setup::default().build();
    kernel.handle(T0, budgeted(0, 100, 300));
    kernel.handle(
        Ts(10),
        completed(0, 0, None, vec![call("r1", "fs.read", json!({}))], 400),
    );
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Failed(FailReason::BudgetExceeded))
    );
}

#[test]
fn a_job_budget_above_the_kernel_stays_at_the_kernel_ceiling() {
    let mut kernel = Setup::default().build();
    kernel.handle(T0, budgeted(0, 50_000, 90_000));
    let step = kernel.handle(
        Ts(10),
        completed(0, 0, None, vec![call("r1", "fs.read", json!({}))], 10_500),
    );
    assert!(
        step.trace
            .contains(&TraceEvent::BudgetWarned { job: JobId(0) })
    );
    kernel.handle(Ts(20), tool_done(0, "r1"));
    kernel.handle(
        Ts(30),
        completed(0, 1, None, vec![call("r2", "fs.read", json!({}))], 10_000),
    );
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Failed(FailReason::BudgetExceeded))
    );
}

#[test]
fn a_job_budget_with_soft_over_hard_is_clamped() {
    let mut kernel = Setup::default().build();
    kernel.handle(T0, budgeted(0, 500, 100));
    let clamped = Budget {
        soft_tokens: 100,
        hard_tokens: 100,
    };
    assert_eq!(kernel.job_budget(JobId(0)), Some((clamped, false)));
}

#[test]
fn hard_budget_fails_at_the_safe_point() {
    let budget = Budget {
        soft_tokens: 500,
        hard_tokens: 1_000,
    };
    let mut kernel = Setup {
        budget,
        ..Setup::default()
    }
    .build();
    kernel.handle(T0, job_spec(0));
    kernel.handle(
        Ts(10),
        completed(0, 0, None, vec![call("r1", "fs.read", json!({}))], 2_000),
    );
    kernel.handle(Ts(20), tool_done(0, "r1"));
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Failed(FailReason::BudgetExceeded))
    );
}

#[test]
fn the_request_of_a_turn_in_flight_can_be_rebuilt() {
    let mut run = support::Run::new(support::Setup::default().build());
    let step = run.step(support::job_spec(0));
    let (pid, turn, sent) = step
        .outputs
        .iter()
        .find_map(|output| match output {
            grusmi_abi::Output::InvokeCpu {
                pid, turn, request, ..
            } => Some((*pid, *turn, request.clone())),
            _ => None,
        })
        .unwrap();
    assert_eq!(run.kernel.turn_request(pid, turn), Some(sent));
    assert_eq!(
        run.kernel.turn_request(pid, grusmi_abi::TurnId(turn.0 + 1)),
        None
    );
    run.call(0, "fs.read", serde_json::json!({ "path": "a" }));
    assert_eq!(run.kernel.turn_request(pid, turn), None);
}

#[test]
fn what_a_provider_leaves_with_its_answer_goes_back_in_the_next_request() {
    let mut kernel = Setup::default().build();
    kernel.handle(T0, job_spec(0));
    let mut answer = completed(0, 0, None, vec![call("r1", "fs.read", json!({}))], 100);
    if let Input::TurnCompleted { response, .. } = &mut answer {
        response.echo = Some("sealed".to_owned());
    }
    kernel.handle(Ts(10), answer);
    let step = kernel.handle(Ts(20), tool_done(0, "r1"));
    let echoes = step.outputs.iter().find_map(|output| match output {
        Output::InvokeCpu { request, .. } => Some(
            request
                .messages
                .iter()
                .filter_map(|message| message.echo.as_deref())
                .collect::<Vec<_>>(),
        ),
        _ => None,
    });
    assert_eq!(echoes, Some(vec!["sealed"]));
}
