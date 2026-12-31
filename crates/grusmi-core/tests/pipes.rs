mod support;

use grusmi_abi::{BlockReason, Input, JobId, Output, ProcessState};
use grusmi_core::{Step, data_frame};
use serde_json::{Value, json};
use support::{Run, Setup, submitted, task};

const PIPING: &str = "sys_pipe, sys_close, sys_send, sys_recv, sys_clone";

fn started() -> Run {
    let mut run = Run::new(
        Setup {
            cores: vec![support::core("c1", 8)],
            multiprogramming: 8,
            ..Setup::default()
        }
        .build(),
    );
    run.step(submitted(0, task(PIPING)));
    run
}

fn fork(run: &mut Run, parent: u64) -> Step {
    run.call(parent, "sys_clone", json!({ "mode": "fork" }))
}

fn message(from: u64, text: &str) -> String {
    let source = format!("agent {from}");
    format!(
        "message from {source} (job 0)\n{}",
        data_frame(&source, text)
    )
}

fn call(run: &mut Run, pid: u64, name: &str, arguments: Value) -> String {
    run.call(pid, name, arguments);
    run.answer(pid)
}

#[test]
fn a_child_sends_its_results_to_the_parent_and_then_the_pipe_ends() {
    let mut run = started();
    assert_eq!(
        call(&mut run, 0, "sys_pipe", json!({})),
        "pipe: read fd 3, write fd 4"
    );
    fork(&mut run, 0);
    assert_eq!(call(&mut run, 0, "sys_close", json!({ "fd": 4 })), "closed");
    assert_eq!(call(&mut run, 1, "sys_close", json!({ "fd": 3 })), "closed");
    run.call(0, "sys_recv", json!({ "fd": 3 }));
    assert_eq!(run.state(0), ProcessState::Blocked(BlockReason::Pipe));
    assert_eq!(
        call(
            &mut run,
            1,
            "sys_send",
            json!({ "fd": 4, "message": "tests written" })
        ),
        "sent"
    );
    assert_eq!(run.answer(0), message(1, "tests written"));
    assert!(!matches!(run.state(0), ProcessState::Blocked(_)));
    run.call(1, "sys_exit", json!({ "result": "done" }));
    assert_eq!(
        call(&mut run, 0, "sys_recv", json!({ "fd": 3 })),
        "end of pipe"
    );
}

#[test]
fn a_blocked_reader_wakes_with_the_end_when_the_last_writer_exits() {
    let mut run = started();
    call(&mut run, 0, "sys_pipe", json!({}));
    fork(&mut run, 0);
    call(&mut run, 0, "sys_close", json!({ "fd": 4 }));
    run.call(0, "sys_recv", json!({ "fd": 3 }));
    assert_eq!(run.state(0), ProcessState::Blocked(BlockReason::Pipe));
    run.call(1, "sys_exit", json!({ "result": "done" }));
    assert_eq!(run.answer(0), "end of pipe");
}

#[test]
fn writing_to_a_pipe_nobody_reads_is_epipe() {
    let mut run = started();
    call(&mut run, 0, "sys_pipe", json!({}));
    call(&mut run, 0, "sys_close", json!({ "fd": 3 }));
    assert_eq!(
        call(&mut run, 0, "sys_send", json!({ "fd": 4, "message": "x" })),
        "error: EPIPE: no reader is left on this pipe"
    );
}

#[test]
fn a_full_pipe_holds_the_sender_and_timeout_zero_does_not_wait() {
    let mut run = started();
    call(&mut run, 0, "sys_pipe", json!({ "capacity": 1 }));
    call(&mut run, 0, "sys_clone", json!({ "mode": "thread" }));
    assert_eq!(
        call(&mut run, 0, "sys_send", json!({ "fd": 4, "message": "a" })),
        "sent"
    );
    assert_eq!(
        call(
            &mut run,
            0,
            "sys_send",
            json!({ "fd": 4, "message": "b", "timeout_secs": 0 })
        ),
        "error: EAGAIN: the pipe is full"
    );
    run.call(1, "sys_send", json!({ "fd": 4, "message": "c" }));
    assert_eq!(run.state(1), ProcessState::Blocked(BlockReason::Pipe));
    assert_eq!(
        call(&mut run, 0, "sys_recv", json!({ "fd": 3 })),
        message(0, "a")
    );
    assert_eq!(run.answer(1), "sent");
    assert_eq!(
        call(&mut run, 0, "sys_recv", json!({ "fd": 3 })),
        message(1, "c")
    );
    assert_eq!(
        call(
            &mut run,
            0,
            "sys_recv",
            json!({ "fd": 3, "timeout_secs": 0 })
        ),
        "error: EAGAIN: the pipe is empty"
    );
}

#[test]
fn a_receive_that_waits_too_long_times_out() {
    let mut run = started();
    call(&mut run, 0, "sys_pipe", json!({}));
    call(&mut run, 0, "sys_clone", json!({ "mode": "thread" }));
    let step = run.call(0, "sys_recv", json!({ "fd": 3, "timeout_secs": 5 }));
    let timer = step
        .outputs
        .iter()
        .find_map(|output| match output {
            Output::SetTimer { timer, .. } => Some(*timer),
            _ => None,
        })
        .unwrap();
    run.step(Input::TimerFired { timer });
    assert_eq!(
        run.answer(0),
        "error: ETIMEDOUT: no message arrived within 5 s"
    );
    assert_eq!(
        call(
            &mut run,
            1,
            "sys_send",
            json!({ "fd": 4, "message": "late" })
        ),
        "sent"
    );
}

#[test]
fn receiving_when_only_you_can_write_is_a_deadlock() {
    let mut run = started();
    call(&mut run, 0, "sys_pipe", json!({}));
    assert_eq!(
        call(&mut run, 0, "sys_recv", json!({ "fd": 3 })),
        "error: EDEADLK: waiting would deadlock: agent 0 waits to receive from pipe 0 (writers: agent 0)"
    );
    assert!(!matches!(run.state(0), ProcessState::Blocked(_)));
}

#[test]
fn a_reader_left_as_its_own_last_writer_is_told_at_once() {
    let mut run = started();
    call(&mut run, 0, "sys_pipe", json!({}));
    fork(&mut run, 0);
    run.call(0, "sys_recv", json!({ "fd": 3 }));
    assert_eq!(run.state(0), ProcessState::Blocked(BlockReason::Pipe));
    run.call(1, "sys_exit", json!({ "result": "done" }));
    assert!(
        run.answer(0)
            .starts_with("error: EDEADLK: waiting would deadlock: agent 0 waits to receive from pipe 0 (writers: agent 0)"),
        "{}",
        run.answer(0)
    );
    assert!(!matches!(run.state(0), ProcessState::Blocked(_)));
}

#[test]
fn a_fork_can_hand_back_every_descriptor_and_the_child_gets_its_own_copy() {
    let mut run = started();
    call(&mut run, 0, "sys_pipe", json!({}));
    fork(&mut run, 0);
    assert_eq!(call(&mut run, 1, "sys_close", json!({ "fd": 4 })), "closed");
    assert_eq!(
        call(&mut run, 1, "sys_close", json!({ "fd": 4 })),
        "error: EBADF: fd 4 is not open"
    );
    assert_eq!(
        call(
            &mut run,
            0,
            "sys_send",
            json!({ "fd": 4, "message": "still mine" })
        ),
        "sent"
    );
    assert_eq!(
        call(&mut run, 1, "sys_recv", json!({ "fd": 3 })),
        message(0, "still mine")
    );
}

#[test]
fn bad_arguments_are_refused() {
    let mut run = started();
    assert_eq!(
        call(&mut run, 0, "sys_pipe", json!({ "capacity": 0 })),
        "error: EINVAL: `capacity` must be between 1 and 256"
    );
    call(&mut run, 0, "sys_pipe", json!({}));
    assert_eq!(
        call(&mut run, 0, "sys_send", json!({ "fd": 3, "message": "x" })),
        "error: EBADF: fd 3 is not open for writing"
    );
    assert_eq!(
        call(&mut run, 0, "sys_recv", json!({ "fd": 4 })),
        "error: EBADF: fd 4 is not open for reading"
    );
    assert_eq!(
        call(
            &mut run,
            0,
            "sys_send",
            json!({ "fd": 4, "message": "x".repeat(9000) })
        ),
        "error: EMSGSIZE: messages are limited to 8192 bytes"
    );
    assert_eq!(
        call(&mut run, 0, "sys_send", json!({ "fd": 4 })),
        "error: EINVAL: `message` is required"
    );
}

#[test]
fn a_sender_held_by_a_full_pipe_gets_epipe_when_the_last_reader_closes() {
    let mut run = started();
    call(&mut run, 0, "sys_pipe", json!({ "capacity": 1 }));
    call(&mut run, 0, "sys_clone", json!({ "mode": "thread" }));
    call(&mut run, 0, "sys_send", json!({ "fd": 4, "message": "a" }));
    run.call(1, "sys_send", json!({ "fd": 4, "message": "b" }));
    assert_eq!(run.state(1), ProcessState::Blocked(BlockReason::Pipe));
    assert_eq!(call(&mut run, 0, "sys_close", json!({ "fd": 3 })), "closed");
    assert_eq!(
        run.answer(1),
        "error: EPIPE: no reader is left on this pipe"
    );
    assert!(!matches!(run.state(1), ProcessState::Blocked(_)));
}

#[test]
fn a_killed_job_leaves_no_reader_behind() {
    let mut run = started();
    call(&mut run, 0, "sys_pipe", json!({}));
    fork(&mut run, 0);
    run.call(0, "sys_recv", json!({ "fd": 3 }));
    assert_eq!(run.state(0), ProcessState::Blocked(BlockReason::Pipe));
    let step = run.step(Input::KillJob { job: JobId(0) });
    assert!(
        step.outputs
            .iter()
            .any(|output| matches!(output, Output::CancelTimer { .. }))
    );
    assert!(run.state(0).is_final() && run.state(1).is_final());
    run.step(submitted(1, task(PIPING)));
    assert_eq!(
        call(&mut run, 2, "sys_recv", json!({ "fd": 3 })),
        "error: EBADF: fd 3 is not open for reading"
    );
}
