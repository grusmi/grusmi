mod support;

use grusmi_abi::{FailReason, Input, Message, Pid, ProcessState, Role, TraceEvent};
use grusmi_core::{Budget, Step, call_digest};
use serde_json::json;
use support::{Run, Setup, job_spec};

fn watched(stall_after: Option<u32>) -> Run {
    let mut run = Run::new(
        Setup {
            stall_after,
            ..Setup::default()
        }
        .build(),
    );
    run.step(job_spec(0));
    run
}

fn read(run: &mut Run, path: &str, output: &str) -> Step {
    let turn = run.turns[&0];
    run.call(0, "fs.read", json!({ "path": path }));
    run.step(Input::ToolCompleted {
        pid: Pid(0),
        call_id: format!("0-{turn}-0"),
        output: output.to_owned(),
        failed: false,
    })
}

fn stalls(steps: &[Step]) -> usize {
    steps
        .iter()
        .flat_map(|step| &step.trace)
        .filter(|event| matches!(event, TraceEvent::Stalled { pid } if *pid == Pid(0)))
        .count()
}

fn warnings(run: &Run, pid: u64) -> Vec<String> {
    run.kernel
        .process_messages(Pid(pid))
        .unwrap()
        .iter()
        .filter(|message: &&Message| message.role == Role::User)
        .filter_map(|message| message.text.clone())
        .filter(|text| text.starts_with("WATCHDOG") || text.starts_with("SIGXCPU"))
        .collect()
}

#[test]
fn repeating_a_call_warns_at_n_turns_and_fails_at_twice_n() {
    let mut run = watched(Some(2));
    let mut steps = Vec::new();
    for _ in 0..3 {
        steps.push(read(&mut run, "a", "same"));
    }
    assert_eq!(stalls(&steps), 1);
    assert!(run.kernel.process_stalled(Pid(0)));
    assert_eq!(
        warnings(&run, 0),
        [
            "WATCHDOG: your last 2 turns repeated earlier calls with the same results. Change your approach, or call sys_exit with what you have."
        ]
    );
    read(&mut run, "a", "same");
    assert!(!run.state(0).is_final());
    read(&mut run, "a", "same");
    assert_eq!(run.state(0), ProcessState::Failed(FailReason::Stalled));
}

#[test]
fn a_cycle_of_two_calls_is_detected() {
    let mut run = watched(Some(2));
    let steps: Vec<Step> = ["a", "b", "a", "b"]
        .into_iter()
        .map(|path| read(&mut run, path, path))
        .collect();
    assert_eq!(stalls(&steps), 1);
}

#[test]
fn calls_with_new_results_are_never_flagged() {
    let mut run = watched(Some(2));
    let steps: Vec<Step> = (0..8)
        .map(|index| read(&mut run, "a", &format!("v{index}")))
        .collect();
    assert_eq!(stalls(&steps), 0);
    assert!(!run.kernel.process_stalled(Pid(0)));
}

#[test]
fn progress_resets_the_count_and_a_new_stall_warns_again() {
    let mut run = watched(Some(2));
    let mut steps = Vec::new();
    for _ in 0..3 {
        steps.push(read(&mut run, "a", "same"));
    }
    steps.push(read(&mut run, "b", "other"));
    assert!(!run.kernel.process_stalled(Pid(0)));
    for _ in 0..2 {
        steps.push(read(&mut run, "a", "same"));
    }
    assert_eq!(stalls(&steps), 2);
    assert!(!run.state(0).is_final());
}

#[test]
fn never_disables_the_watchdog() {
    let mut run = watched(None);
    let steps: Vec<Step> = (0..10).map(|_| read(&mut run, "a", "same")).collect();
    assert_eq!(stalls(&steps), 0);
    assert!(!run.state(0).is_final());
}

#[test]
fn the_watchdog_and_the_budget_warning_arrive_together() {
    let mut run = Run::new(
        Setup {
            stall_after: Some(2),
            budget: Budget {
                soft_tokens: 25,
                hard_tokens: 20_000,
            },
            ..Setup::default()
        }
        .build(),
    );
    run.step(job_spec(0));
    for _ in 0..3 {
        read(&mut run, "a", "same");
    }
    let warnings = warnings(&run, 0);
    assert_eq!(warnings.len(), 2);
    assert!(warnings.iter().any(|text| text.starts_with("SIGXCPU")));
    assert!(warnings.iter().any(|text| text.starts_with("WATCHDOG")));
}

#[test]
fn the_digest_ignores_the_order_of_argument_keys() {
    let one = call_digest(
        "fs.read",
        &serde_json::from_str(r#"{"path":"a","limit":3}"#).unwrap(),
        "x",
    );
    let other = call_digest(
        "fs.read",
        &serde_json::from_str(r#"{"limit":3,"path":"a"}"#).unwrap(),
        "x",
    );
    assert_eq!(one, other);
    assert_ne!(one, call_digest("fs.read", &json!({ "path": "a" }), "x"));
}

#[test]
fn the_digest_of_a_known_call_is_fixed() {
    assert_eq!(
        call_digest("fs.read", &json!({ "path": "a" }), "x"),
        0x5691_16e8_1e20_406a
    );
}
