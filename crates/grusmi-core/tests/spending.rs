mod support;

use grusmi_abi::{JobId, JobSpec};
use grusmi_core::{Budget, Step};
use serde_json::json;
use support::{Run, Setup, compile, completed, core, invocations, submitted};

const THREE: &str = "Program p\nCan sys_clone\n\nIn parallel:\n  Look for one, into a\n  Look for two, into b\n  Look for three, into c\nJoin {a}, {b} and {c}, into it\nReturn it\n";
const SPENT_BY_THE_SECOND: &str = "line 6, branch 2 of 3: the token budget was exceeded";

fn started() -> Run {
    let kernel = Setup {
        multiprogramming: 16,
        cores: vec![core("c1", 16)],
        budget: Budget {
            soft_tokens: 1_000,
            hard_tokens: 1_000,
        },
        ..Setup::default()
    }
    .build();
    let mut run = Run::new(kernel);
    run.step(submitted(0, JobSpec::new(compile(THREE).unwrap())));
    run
}

fn spend(run: &mut Run, pid: u64) -> Step {
    let turn = run.turns[&pid];
    run.step(completed(
        pid,
        turn,
        Some("still thinking"),
        Vec::new(),
        1_000,
    ))
}

fn exit(run: &mut Run, pid: u64, arguments: serde_json::Value) {
    run.call(pid, "sys_exit", arguments);
}

fn assert_ends_with(run: &Run, output: &str) {
    assert!(!run.kernel.job_end(JobId(0)).expect("the job ended").ok);
    assert_eq!(run.kernel.job_output(JobId(0)).as_deref(), Some(output));
    assert_eq!(run.kernel.live_processes(), 0);
}

#[test]
fn a_branch_that_spends_the_budget_is_the_one_named() {
    let mut run = started();
    let step = spend(&mut run, 1);
    assert!(invocations(&step).is_empty());
    assert_ends_with(&run, SPENT_BY_THE_SECOND);
}

#[test]
fn a_branch_that_failed_before_is_not_blamed_for_the_budget() {
    let mut run = started();
    exit(
        &mut run,
        0,
        json!({ "outcome": "failed", "reason": "nothing there" }),
    );
    assert!(run.kernel.job_end(JobId(0)).is_none());
    spend(&mut run, 1);
    assert_ends_with(&run, SPENT_BY_THE_SECOND);
}

#[test]
fn a_branch_that_ended_well_is_named_when_its_child_spends_the_budget() {
    let mut run = started();
    run.call(1, "sys_clone", json!({ "mode": "fork" }));
    let child = 3;
    exit(&mut run, 1, json!({ "outcome": "done", "result": "two" }));
    exit(&mut run, 0, json!({ "outcome": "done", "result": "one" }));
    exit(&mut run, 2, json!({ "outcome": "done", "result": "three" }));
    assert!(run.kernel.job_end(JobId(0)).is_none());
    spend(&mut run, child);
    assert_ends_with(&run, SPENT_BY_THE_SECOND);
}
