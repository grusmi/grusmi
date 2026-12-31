mod support;

use grusmi_abi::{Pid, ProcessState, TraceEvent};
use grusmi_core::{Kernel, Step, data_frame};
use serde_json::json;
use support::{Run, Setup};

fn kernel() -> Kernel {
    Setup {
        cores: vec![support::core("c1", 8)],
        multiprogramming: 8,
        ..Setup::default()
    }
    .build()
}

fn exit(run: &mut Run, pid: u64, result: &str, code: u8) -> Step {
    run.call(pid, "sys_exit", json!({ "result": result, "code": code }))
}

fn finished(step: &Step) -> Option<(Pid, bool)> {
    step.trace.iter().find_map(|event| match event {
        TraceEvent::JobFinished { pid, ok, .. } => Some((*pid, *ok)),
        _ => None,
    })
}

#[test]
fn a_nonzero_exit_code_fails_the_instruction() {
    let mut run = Run::new(kernel());
    run.step(support::job_spec(0));
    let step = exit(&mut run, 0, "could not fix it", 3);
    assert_eq!(finished(&step), Some((Pid(0), false)));
    assert_eq!(run.state(0), ProcessState::Done);
    assert_eq!(run.kernel.process_code(Pid(0)), Some(1));
}

#[test]
fn an_invalid_exit_code_is_refused_and_the_process_goes_on() {
    let mut run = Run::new(kernel());
    run.step(support::job_spec(0));
    run.call(0, "sys_exit", json!({ "result": "x", "code": 300 }));
    assert_eq!(
        run.answer(0),
        "error: EINVAL: `code` must be an integer between 0 and 255. Call sys_exit again."
    );
    assert!(!run.state(0).is_final());
}

#[test]
fn sys_wait_reports_the_exit_code() {
    let mut run = Run::new(kernel());
    run.step(support::job_spec(0));
    run.call(0, "sys_clone", json!({ "mode": "thread" }));
    exit(&mut run, 1, "half done", 2);
    run.call(0, "sys_wait", json!({ "pid": 1 }));
    assert_eq!(
        run.answer(0),
        format!(
            "agent 1 exited with code 1\n{}",
            data_frame("agent 1", "half done")
        )
    );
}
