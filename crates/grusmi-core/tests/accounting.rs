mod support;

use grusmi_abi::{JobId, TraceEvent};
use grusmi_core::Step;
use serde_json::json;
use support::{Run, Setup, completed, job_spec};

fn tree() -> Vec<Step> {
    let mut run = Run::new(
        Setup {
            cores: vec![support::core("c1", 8)],
            multiprogramming: 8,
            ..Setup::default()
        }
        .build(),
    );
    let mut steps = vec![run.step(job_spec(0))];
    steps.push(run.calls(
        0,
        vec![
            ("sys_acquire", json!({ "name": "job/a" })),
            ("sys_release", json!({ "name": "job/a" })),
        ],
        10,
    ));
    steps.push(run.call(0, "sys_clone", json!({ "mode": "thread" })));
    steps.push(run.call(1, "sys_exit", json!({ "result": "child" })));
    steps.push(run.call(0, "sys_exit", json!({ "result": "parent" })));
    steps
}

fn accounted(steps: &[Step]) -> Vec<TraceEvent> {
    steps
        .iter()
        .flat_map(|step| &step.trace)
        .filter(|event| matches!(event, TraceEvent::JobAccounted { .. }))
        .cloned()
        .collect()
}

#[test]
fn the_job_counts_turns_calls_and_cost_of_every_process() {
    let steps = tree();
    assert_eq!(
        accounted(&steps),
        [TraceEvent::JobAccounted {
            job: JobId(0),
            tokens: 40,
            turns: 4,
            calls: 5,
            cost_micros: 40,
        }]
    );
}

#[test]
fn the_accounting_follows_the_end_of_the_job() {
    let steps = tree();
    let last = steps.last().unwrap();
    let finished = last
        .trace
        .iter()
        .position(|event| matches!(event, TraceEvent::JobFinished { .. }))
        .unwrap();
    assert!(matches!(
        last.trace[finished + 1],
        TraceEvent::JobAccounted { .. }
    ));
}

#[test]
fn a_huge_count_of_tokens_after_another_turn_spends_the_budget() {
    let mut run = Run::new(Setup::default().build());
    run.step(job_spec(0));
    run.step(completed(0, 0, Some("still working"), Vec::new(), 10));
    let last = run.step(completed(0, 1, Some("still working"), Vec::new(), u64::MAX));
    let totals = accounted(&[last]);
    assert!(
        matches!(
            totals[..],
            [TraceEvent::JobAccounted {
                tokens: u64::MAX,
                ..
            }]
        ),
        "{totals:?}"
    );
}

#[test]
fn running_the_same_inputs_gives_the_same_totals() {
    assert_eq!(accounted(&tree()), accounted(&tree()));
}

#[test]
fn the_usage_is_visible_while_the_job_runs() {
    let mut run = Run::new(Setup::default().build());
    run.step(job_spec(0));
    run.calls(
        0,
        vec![
            ("sys_acquire", json!({ "name": "job/a" })),
            ("sys_release", json!({ "name": "job/a" })),
        ],
        10,
    );
    let usage = run.kernel.job_usage(JobId(0));
    assert_eq!(
        (usage.tokens, usage.turns, usage.calls, usage.cost_micros),
        (10, 1, 2, 10)
    );
}
