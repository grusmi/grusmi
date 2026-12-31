mod support;

use grusmi_abi::{
    Action, BlockReason, ClassSpec, Dur, ExternalEvent, Input, JobId, JobSpec, LockClass, Output,
    Pid, Policy, ProcessState, Rule, SYS_REQUEST_HUMAN, TimerId, TraceEvent, Ts,
};
use grusmi_core::Step;
use serde_json::json;
use support::{
    Run, Setup, SwapAfter, finished, invocations, submitted, task, tool_done, tool_runs,
};

const WORKING: &str = "fs.read, fs.write, sys_clone, sys_request_human, sys_acquire on migrations";

fn migrations() -> ClassSpec {
    ClassSpec {
        name: "migrations".to_owned(),
        lock: LockClass {
            capacity: 1,
            rw: false,
        },
    }
}

fn swapping(multiprogramming: usize) -> Run {
    Run::new(
        Setup {
            multiprogramming,
            cores: vec![support::core("c1", 4)],
            swapper: Box::new(SwapAfter(Dur::from_mins(10))),
            classes: vec![migrations()],
            ..Setup::default()
        }
        .build(),
    )
}

fn started() -> Run {
    let mut run = swapping(4);
    run.step(submitted(0, task(WORKING)));
    run
}

fn reply(pid: u64, text: &str) -> Input {
    Input::External {
        pid: Pid(pid),
        event: ExternalEvent::OperatorReply {
            text: text.to_owned(),
            confidentiality: grusmi_abi::Confidentiality::Public,
        },
    }
}

fn suspend_timer(run: &Run, step: &Step, pid: u64) -> Option<TimerId> {
    let at = Ts(run.now).plus(Dur::from_mins(10));
    step.outputs.iter().find_map(|output| match output {
        Output::SetTimer { timer, at: when }
            if *when == at && run.kernel.timer_process(*timer) == Some(Pid(pid)) =>
        {
            Some(*timer)
        }
        _ => None,
    })
}

fn ask(run: &mut Run, pid: u64) -> TimerId {
    let step = run.call(pid, SYS_REQUEST_HUMAN, json!({ "question": "merge?" }));
    suspend_timer(run, &step, pid).expect("a operator wait arms the suspend timer")
}

fn suspended(run: &mut Run, pid: u64) -> Step {
    let timer = ask(run, pid);
    let step = run.step(Input::TimerFired { timer });
    assert_eq!(
        run.state(pid),
        ProcessState::Suspended(BlockReason::Operator)
    );
    step
}

fn finish(run: &mut Run, pid: u64) -> Step {
    let turn = run.turns[&pid];
    run.step(finished(pid, turn, 10))
}

#[test]
fn a_suspended_process_keeps_its_locks() {
    let mut run = started();
    run.call(0, "sys_acquire", json!({ "name": "migrations" }));
    let step = suspended(&mut run, 0);
    assert!(step.trace.contains(&TraceEvent::SwappedOut { pid: Pid(0) }));
    let held = run.kernel.locks();
    assert_eq!(held[0].holders.len(), 1);
    assert_eq!(held[0].holders[0].0, Pid(0));
}

#[test]
fn a_process_with_a_call_in_flight_is_never_suspended() {
    let mut run = swapping(4);
    let guard = Rule {
        name: "guard".to_owned(),
        op: "fs.write".to_owned(),
        path: None,
        kind: None,
        resource: None,
        action: Action::Ask,
        timeout: Some(Dur::from_mins(1)),
        otherwise: None,
    };
    run.step(submitted(
        0,
        JobSpec {
            policy: Some(Policy {
                rules: vec![guard],
                ..Policy::default()
            }),
            ..task(WORKING)
        },
    ));
    let step = run.call(0, "fs.write", json!({ "path": "a" }));
    assert_eq!(run.state(0), ProcessState::Blocked(BlockReason::Approval));
    assert_eq!(suspend_timer(&run, &step, 0), None);
    let step = approve(&mut run, 0, true);
    assert_eq!(run.state(0), ProcessState::Blocked(BlockReason::Tool));
    assert_eq!(suspend_timer(&run, &step, 0), None);
}

#[test]
fn the_reply_brings_a_suspended_process_back_at_once() {
    let mut run = started();
    suspended(&mut run, 0);
    let step = run.step(reply(0, "yes"));
    assert!(step.trace.contains(&TraceEvent::SwappedIn { pid: Pid(0) }));
    assert_eq!(invocations(&step).len(), 1);
    let last = run.kernel.process_messages(Pid(0)).unwrap().last().cloned();
    assert_eq!(last.unwrap().text.as_deref(), Some("yes"));
}

#[test]
fn a_suspended_process_comes_back_without_preparing_anything() {
    let mut run = started();
    suspended(&mut run, 0);
    let step = run.step(reply(0, "yes"));
    assert!(
        step.outputs
            .iter()
            .all(|output| matches!(output, Output::InvokeCpu { .. })),
        "{:?}",
        step.outputs
    );
    assert!(matches!(run.state(0), ProcessState::Running(_)));
}

#[test]
fn a_thread_goes_on_while_its_parent_is_suspended() {
    let mut run = started();
    run.call(0, "sys_clone", json!({ "mode": "thread" }));
    suspended(&mut run, 0);
    let step = run.call(1, "fs.read", json!({ "path": "a" }));
    assert_eq!(tool_runs(&step).len(), 1);
    assert_eq!(run.state(0), ProcessState::Suspended(BlockReason::Operator));
}

#[test]
fn killing_a_suspended_job_leaves_room_for_the_next() {
    let mut run = swapping(1);
    run.step(submitted(0, task(WORKING)));
    suspended(&mut run, 0);
    run.step(Input::KillJob { job: JobId(0) });
    run.step(submitted(1, task(WORKING)));
    assert!(matches!(run.state(1), ProcessState::Running(_)));
}

#[test]
fn a_process_suspended_on_a_lock_gets_it() {
    let mut run = started();
    run.step(submitted(1, task(WORKING)));
    run.call(0, "sys_acquire", json!({ "name": "migrations" }));
    let step = run.call(1, "sys_acquire", json!({ "name": "migrations" }));
    assert_eq!(run.state(1), ProcessState::Blocked(BlockReason::Resource));
    let timer = suspend_timer(&run, &step, 1).unwrap();
    run.step(Input::TimerFired { timer });
    assert_eq!(run.state(1), ProcessState::Suspended(BlockReason::Resource));
    run.call(0, "sys_release", json!({ "name": "migrations" }));
    assert!(matches!(run.state(1), ProcessState::Running(_)));
    assert_eq!(run.answer(1), "acquired");
}

#[test]
fn a_parent_suspended_while_it_waits_for_a_child_gets_its_result() {
    let mut run = started();
    run.call(0, "sys_clone", json!({ "mode": "fork" }));
    let step = run.call(0, "sys_wait", json!({}));
    assert_eq!(run.state(0), ProcessState::Blocked(BlockReason::Child));
    let timer = suspend_timer(&run, &step, 0).unwrap();
    run.step(Input::TimerFired { timer });
    assert_eq!(run.state(0), ProcessState::Suspended(BlockReason::Child));
    run.call(1, "sys_exit", json!({ "result": "done" }));
    assert!(matches!(run.state(0), ProcessState::Running(_)));
    assert!(run.answer(0).starts_with("agent 1 exited"));
}

fn interrupted_while_suspended(run: &mut Run, calls: usize) {
    let mut turn = vec![("fs.write", json!({ "path": "a" })); calls];
    turn.push((SYS_REQUEST_HUMAN, json!({ "question": "go on?" })));
    run.calls(0, turn, 10);
    let mut timer = None;
    for index in 0..calls {
        let step = run.step(Input::ToolInterrupted {
            pid: Pid(0),
            call_id: format!("0-0-{index}"),
            call_seq: index as u64,
            resolved: None,
        });
        timer = suspend_timer(run, &step, 0);
    }
    run.step(Input::TimerFired {
        timer: timer.expect("the wait for the operator arms the suspend timer"),
    });
    run.step(reply(0, "yes"));
    assert_eq!(run.state(0), ProcessState::Suspended(BlockReason::Approval));
}

fn approve(run: &mut Run, index: usize, allow: bool) -> Step {
    run.step(Input::Approval {
        pid: Pid(0),
        call_id: format!("0-0-{index}"),
        allow,
    })
}

fn repeated(step: &Step) -> Vec<String> {
    tool_runs(step)
        .into_iter()
        .map(|(_, call_id, _)| call_id)
        .collect()
}

#[test]
fn an_approved_repetition_of_a_suspended_process_runs() {
    let mut run = started();
    interrupted_while_suspended(&mut run, 1);
    let step = approve(&mut run, 0, true);
    assert_eq!(repeated(&step), ["0-0-0"]);
    assert_eq!(run.state(0), ProcessState::Blocked(BlockReason::Tool));
    let step = run.step(tool_done(0, "0-0-0"));
    assert_eq!(invocations(&step).len(), 1);
}

#[test]
fn a_denied_repetition_leaves_the_approval_state() {
    let mut run = started();
    interrupted_while_suspended(&mut run, 1);
    let step = approve(&mut run, 0, false);
    assert!(repeated(&step).is_empty());
    assert_eq!(invocations(&step).len(), 1);
    assert!(run.answer(0).starts_with("error: EINTR"));
}

#[test]
fn repetitions_of_a_suspended_process_are_asked_one_at_a_time() {
    let mut run = started();
    interrupted_while_suspended(&mut run, 2);
    approve(&mut run, 0, false);
    assert_eq!(run.state(0), ProcessState::Suspended(BlockReason::Approval));
    assert!(run.kernel.awaits_approval(Pid(0), "0-0-1"));
    let step = approve(&mut run, 1, true);
    assert_eq!(repeated(&step), ["0-0-1"]);
}

#[test]
fn a_suspended_process_is_answered_even_when_no_slot_is_free() {
    let mut run = swapping(1);
    run.step(submitted(0, task(WORKING)));
    interrupted_while_suspended(&mut run, 1);
    run.step(submitted(1, task(WORKING)));
    assert!(repeated(&approve(&mut run, 0, true)).is_empty());
    assert_eq!(run.state(0), ProcessState::Suspended(BlockReason::Resource));
    let step = finish(&mut run, 1);
    assert_eq!(repeated(&step), ["0-0-0"]);
}

#[test]
fn killing_a_process_that_waits_to_repeat_an_approved_call_drops_the_call() {
    let mut run = swapping(1);
    run.step(submitted(0, task(WORKING)));
    interrupted_while_suspended(&mut run, 1);
    run.step(submitted(1, task(WORKING)));
    approve(&mut run, 0, true);
    run.step(Input::KillJob { job: JobId(0) });
    assert!(repeated(&finish(&mut run, 1)).is_empty());
}
