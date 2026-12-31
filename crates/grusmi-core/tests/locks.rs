mod support;

use grusmi_abi::{
    BlockReason, ClassSpec, Grant, Input, JobId, JobSpec, LockClass, Message, Output, Pid,
    ProcessState, Role, TraceEvent, Ts,
};
use grusmi_core::{Kernel, Step};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use support::{Setup, T0, call, completed, invocations, submitted, task, tool_runs};

fn lock(name: &str, capacity: u32) -> ClassSpec {
    ClassSpec {
        name: name.to_owned(),
        lock: LockClass {
            capacity,
            rw: false,
        },
    }
}

fn kernel() -> Kernel {
    Setup {
        cores: vec![support::core("c1", 4)],
        classes: vec![lock("a", 1), lock("b", 1)],
        ..Setup::default()
    }
    .build()
}

fn grants(texts: &[&str]) -> Vec<Grant> {
    texts
        .iter()
        .map(|text| Grant::parse(text).unwrap())
        .collect()
}

const LOCKING: &str = "fs.read, sys_acquire on a, sys_acquire on b";

fn job_spec(job: u64) -> Input {
    submitted(job, task(LOCKING))
}

fn acquire(pid: u64, turn: u64, id: &str, arguments: Value) -> Input {
    completed(
        pid,
        turn,
        None,
        vec![call(id, "sys_acquire", arguments)],
        10,
    )
}

fn release(pid: u64, turn: u64, name: &str) -> Input {
    completed(
        pid,
        turn,
        None,
        vec![call("r", "sys_release", json!({ "name": name }))],
        10,
    )
}

fn exit(pid: u64, turn: u64) -> Input {
    completed(
        pid,
        turn,
        None,
        vec![call("x", "sys_exit", json!({ "result": "done" }))],
        10,
    )
}

fn answer(kernel: &Kernel, pid: u64, id: &str) -> Option<String> {
    kernel
        .process_messages(Pid(pid))
        .unwrap()
        .iter()
        .rev()
        .find(|message: &&Message| {
            message.role == Role::Tool && message.tool_call_id.as_deref() == Some(id)
        })
        .and_then(|message| message.text.clone())
}

fn offered(step: &Step) -> Vec<String> {
    step.outputs
        .iter()
        .find_map(|output| match output {
            Output::InvokeCpu { request, .. } => {
                Some(request.tools.iter().map(|tool| tool.name.clone()).collect())
            }
            _ => None,
        })
        .unwrap_or_default()
}

fn two_running(kernel: &mut Kernel) {
    kernel.handle(T0, job_spec(0));
    kernel.handle(T0, job_spec(1));
}

#[test]
fn a_free_lock_is_granted_within_the_turn() {
    let mut kernel = kernel();
    kernel.handle(T0, job_spec(0));
    let step = kernel.handle(Ts(10), acquire(0, 0, "q", json!({ "name": "a" })));
    assert_eq!(answer(&kernel, 0, "q").as_deref(), Some("acquired"));
    assert_eq!(invocations(&step).len(), 1);
    assert!(step.trace.contains(&TraceEvent::LockGranted {
        pid: Pid(0),
        lock: "a".to_owned()
    }));
    assert_eq!(kernel.check_invariants(), Ok(()));
}

#[test]
fn a_busy_lock_blocks_without_holding_a_slot_and_is_handed_over_on_release() {
    let mut kernel = kernel();
    two_running(&mut kernel);
    kernel.handle(Ts(10), acquire(0, 0, "q", json!({ "name": "a" })));
    let step = kernel.handle(Ts(20), acquire(1, 1, "w", json!({ "name": "a" })));
    assert_eq!(
        kernel.process_state(Pid(1)),
        Some(ProcessState::Blocked(BlockReason::Resource))
    );
    assert!(step.trace.contains(&TraceEvent::LockQueued {
        pid: Pid(1),
        lock: "a".to_owned()
    }));
    assert_eq!(kernel.check_invariants(), Ok(()));
    let step = kernel.handle(Ts(30), release(0, 2, "a"));
    assert_eq!(answer(&kernel, 0, "r").as_deref(), Some("released"));
    assert_eq!(answer(&kernel, 1, "w").as_deref(), Some("acquired"));
    assert!(step.outputs.contains(&Output::CancelTimer {
        timer: grusmi_abi::TimerId(0)
    }));
    assert!(matches!(
        kernel.process_state(Pid(1)),
        Some(ProcessState::Running(_))
    ));
    assert_eq!(kernel.check_invariants(), Ok(()));
}

#[test]
fn a_holder_that_exits_hands_the_lock_over_with_owner_died() {
    let mut kernel = kernel();
    two_running(&mut kernel);
    kernel.handle(Ts(10), acquire(0, 0, "q", json!({ "name": "a" })));
    kernel.handle(Ts(20), acquire(1, 1, "w", json!({ "name": "a" })));
    kernel.handle(Ts(30), exit(0, 2));
    assert!(
        answer(&kernel, 1, "w")
            .unwrap()
            .starts_with("acquired (owner_died")
    );
}

#[test]
fn killing_the_job_that_holds_a_lock_hands_it_to_the_job_that_waits() {
    let mut kernel = kernel();
    two_running(&mut kernel);
    kernel.handle(Ts(10), acquire(0, 0, "q", json!({ "name": "a" })));
    kernel.handle(Ts(20), acquire(1, 1, "w", json!({ "name": "a" })));
    kernel.handle(Ts(30), Input::KillJob { job: JobId(0) });
    assert!(
        answer(&kernel, 1, "w")
            .unwrap()
            .starts_with("acquired (owner_died")
    );
    assert_eq!(kernel.check_invariants(), Ok(()));
}

#[test]
fn a_crossed_request_answers_edeadlk_instead_of_blocking() {
    let mut kernel = kernel();
    two_running(&mut kernel);
    kernel.handle(Ts(10), acquire(0, 0, "q", json!({ "name": "a" })));
    kernel.handle(Ts(20), acquire(1, 1, "q", json!({ "name": "b" })));
    kernel.handle(Ts(30), acquire(0, 2, "w", json!({ "name": "b" })));
    let step = kernel.handle(Ts(40), acquire(1, 3, "w", json!({ "name": "a" })));
    let text = answer(&kernel, 1, "w").unwrap();
    assert!(text.starts_with("error: EDEADLK"), "{text}");
    assert!(text.contains("agent 0 waits for `b`"), "{text}");
    assert!(matches!(
        kernel.process_state(Pid(1)),
        Some(ProcessState::Running(_))
    ));
    assert!(step.trace.contains(&TraceEvent::LockDeadlock {
        pid: Pid(1),
        lock: "a".to_owned()
    }));
    assert_eq!(kernel.check_invariants(), Ok(()));
}

#[test]
fn a_wait_times_out_with_etimedout() {
    let mut kernel = kernel();
    two_running(&mut kernel);
    kernel.handle(Ts(10), acquire(0, 0, "q", json!({ "name": "a" })));
    let step = kernel.handle(
        Ts(20),
        acquire(1, 1, "w", json!({ "name": "a", "timeout_secs": 2 })),
    );
    let (timer, at) = step
        .outputs
        .iter()
        .find_map(|output| match output {
            Output::SetTimer { timer, at } => Some((*timer, *at)),
            _ => None,
        })
        .unwrap();
    assert_eq!(at, Ts(2_020));
    assert_eq!(kernel.timer_process(timer), Some(Pid(1)));
    let step = kernel.handle(at, Input::TimerFired { timer });
    assert_eq!(kernel.timer_process(timer), None);
    assert_eq!(
        answer(&kernel, 1, "w").as_deref(),
        Some("error: ETIMEDOUT: `a` was not free within 2 s")
    );
    assert!(step.trace.contains(&TraceEvent::LockTimedOut {
        pid: Pid(1),
        lock: "a".to_owned()
    }));
    assert!(kernel.locks().iter().all(|lock| lock.waiters.is_empty()));
    assert_eq!(kernel.check_invariants(), Ok(()));
}

#[test]
fn a_zero_timeout_is_a_trylock() {
    let mut kernel = kernel();
    two_running(&mut kernel);
    kernel.handle(Ts(10), acquire(0, 0, "q", json!({ "name": "a" })));
    kernel.handle(
        Ts(20),
        acquire(1, 1, "w", json!({ "name": "a", "timeout_secs": 0 })),
    );
    assert_eq!(
        answer(&kernel, 1, "w").as_deref(),
        Some("error: EBUSY: `a` is held")
    );
}

#[test]
fn bad_requests_answer_with_an_errno() {
    let mut kernel = kernel();
    kernel.handle(T0, job_spec(0));
    kernel.handle(Ts(10), acquire(0, 0, "n", json!({ "name": "nope" })));
    kernel.handle(Ts(20), acquire(0, 1, "m", json!({})));
    kernel.handle(Ts(30), acquire(0, 2, "q", json!({ "name": "a" })));
    kernel.handle(Ts(40), acquire(0, 3, "h", json!({ "name": "a" })));
    kernel.handle(Ts(50), release(0, 4, "b"));
    assert_eq!(
        answer(&kernel, 0, "n").as_deref(),
        Some("error: EPERM: `nope` is not granted")
    );
    assert!(
        answer(&kernel, 0, "m")
            .unwrap()
            .starts_with("error: EINVAL")
    );
    assert!(
        answer(&kernel, 0, "h")
            .unwrap()
            .starts_with("error: EDEADLK")
    );
    assert!(answer(&kernel, 0, "r").unwrap().starts_with("error: EPERM"));
}

#[test]
fn a_job_lock_needs_no_class() {
    let mut kernel = kernel();
    kernel.handle(T0, submitted(0, task("sys_acquire")));
    kernel.handle(Ts(10), acquire(0, 0, "q", json!({ "name": "job/schema" })));
    assert_eq!(answer(&kernel, 0, "q").as_deref(), Some("acquired"));
}

#[test]
fn locks_that_are_not_declared_are_neither_offered_nor_granted() {
    let mut kernel = kernel();
    let step = kernel.handle(T0, submitted(0, task("fs.read")));
    assert_eq!(offered(&step), ["sys_exit", "fs.read"]);
    kernel.handle(Ts(10), acquire(0, 0, "q", json!({ "name": "a" })));
    assert_eq!(
        answer(&kernel, 0, "q").as_deref(),
        Some("error: EPERM: tool `sys_acquire` is not granted")
    );
    let step = kernel.handle(T0, submitted(1, task("tests.run, sys_acquire on a")));
    assert_eq!(
        offered(&step),
        ["sys_exit", "sys_acquire", "sys_release", "tests.run"]
    );
}

#[test]
fn a_tool_without_a_capability_answers_eperm_and_never_runs() {
    let mut kernel = kernel();
    kernel.handle(T0, submitted(0, task("fs.read")));
    let step = kernel.handle(
        Ts(10),
        completed(0, 0, None, vec![call("t", "tests.run", json!({}))], 10),
    );
    assert!(tool_runs(&step).is_empty());
    assert_eq!(
        answer(&kernel, 0, "t").as_deref(),
        Some("error: EPERM: tool `tests.run` is not granted")
    );
}

#[test]
fn capabilities_outside_the_user_ceiling_are_denied_before_any_turn() {
    let mut kernel = Setup {
        classes: vec![lock("a", 1)],
        users: BTreeMap::from([("cli".to_owned(), grants(&["tool:fs.read"]))]),
        ..Setup::default()
    }
    .build();
    let wide = JobSpec {
        capabilities: Some(grants(&["tool:*"])),
        ..task("fs.read")
    };
    let step = kernel.handle(T0, submitted(0, wide));
    assert!(invocations(&step).is_empty());
    assert_eq!(
        kernel.job_output(JobId(0)).unwrap(),
        "capability `tool:*` is not granted to user `cli`"
    );
    for (job, can) in [(1, "http.get"), (2, "fs.read, sys_acquire on a")] {
        let step = kernel.handle(T0, submitted(job, task(can)));
        assert!(invocations(&step).is_empty(), "{can}");
        assert!(!kernel.job_end(JobId(job)).unwrap().ok, "{can}");
    }
    let step = kernel.handle(T0, submitted(3, task("fs.read")));
    assert_eq!(offered(&step), ["sys_exit", "fs.read"]);
}

#[test]
fn an_unknown_user_gets_no_capabilities() {
    let mut kernel = kernel();
    let from_jira = JobSpec {
        user: "jira".to_owned(),
        ..task("fs.read")
    };
    let step = kernel.handle(T0, submitted(0, from_jira));
    assert!(invocations(&step).is_empty());
    assert_eq!(
        kernel.job_output(JobId(0)).unwrap(),
        "the program needs `tool:fs.read` and the job does not grant it"
    );
}

#[test]
fn a_killed_waiter_leaves_the_queue() {
    let mut kernel = kernel();
    two_running(&mut kernel);
    kernel.handle(Ts(10), acquire(0, 0, "q", json!({ "name": "a" })));
    kernel.handle(Ts(20), acquire(1, 1, "w", json!({ "name": "a" })));
    let step = kernel.handle(Ts(30), Input::KillJob { job: JobId(1) });
    assert!(
        step.outputs
            .iter()
            .any(|output| matches!(output, Output::CancelTimer { .. }))
    );
    assert!(kernel.locks().iter().all(|lock| lock.waiters.is_empty()));
    assert_eq!(kernel.check_invariants(), Ok(()));
}

#[test]
fn a_lock_granted_while_every_slot_is_busy_waits_for_a_slot_and_keeps_the_lock() {
    let mut run = support::Run::new(
        Setup {
            multiprogramming: 2,
            cores: vec![support::core("c1", 4)],
            classes: vec![lock("a", 1)],
            ..Setup::default()
        }
        .build(),
    );
    run.step(job_spec(0));
    run.step(job_spec(1));
    run.call(0, "sys_acquire", json!({ "name": "a" }));
    run.call(1, "sys_acquire", json!({ "name": "a" }));
    assert_eq!(run.state(1), ProcessState::Blocked(BlockReason::Resource));
    run.step(job_spec(2));
    run.call(0, "sys_release", json!({ "name": "a" }));
    assert!(!matches!(run.state(1), ProcessState::Running(_)));
    run.call(2, "sys_exit", json!({ "result": "done" }));
    assert!(matches!(run.state(1), ProcessState::Running(_)));
    assert_eq!(run.answer(1), "acquired");
}
