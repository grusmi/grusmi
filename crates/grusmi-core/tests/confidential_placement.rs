mod support;

use grusmi_abi::{
    Confidentiality, CoreId, CoreSpec, FailReason, Input, Pid, ProcessState, TraceEvent,
};
use grusmi_core::{Placement, PlacementView};
use serde_json::json;
use support::{Run, Setup, invocations, tool_runs};

struct Cheapest;

impl Placement for Cheapest {
    fn place(&mut self, view: &PlacementView) -> Option<CoreId> {
        view.candidates
            .iter()
            .min_by(|a, b| a.input_cost.total_cmp(&b.input_cost))
            .map(|candidate| candidate.core.clone())
    }
}

fn core(id: &str, cost: f64, ceiling: Confidentiality) -> CoreSpec {
    let mut spec = support::core(id, 1);
    spec.cost.input = cost;
    spec.max_confidentiality = ceiling;
    spec
}

fn kernel(cores: Vec<CoreSpec>) -> Run {
    Run::new(
        Setup {
            cores,
            placement: Box::new(Cheapest),
            ..Setup::default()
        }
        .build(),
    )
}

fn read_secret(run: &mut Run) {
    let step = run.call(0, "fs.read", json!({ "path": "secret.txt" }));
    let (_, call_id, _) = tool_runs(&step).remove(0);
    run.step(support::tool_done(0, &call_id));
}

fn used(step: &grusmi_core::Step) -> Vec<String> {
    invocations(step)
        .into_iter()
        .map(|(_, _, core)| core.0)
        .collect()
}

#[test]
fn a_confidential_process_skips_public_cores() {
    let mut run = kernel(vec![
        core("cheap-public", 0.1, Confidentiality::Public),
        core("dear-private", 5.0, Confidentiality::Confidential),
    ]);
    let first = run.step(support::job_spec(0));
    assert_eq!(used(&first), ["cheap-public"]);

    let step = run.call(0, "fs.read", json!({ "path": "secret.txt" }));
    let (_, call_id, _) = tool_runs(&step).remove(0);
    let step = run.step(support::tool_done(0, &call_id));
    assert!(
        step.trace
            .iter()
            .all(|event| !matches!(event, TraceEvent::LeakBlocked { .. }))
    );
    assert_eq!(used(&step), ["dear-private"]);
}

#[test]
fn a_confidential_process_fails_when_no_core_accepts_it() {
    let mut run = kernel(vec![core("only-public", 0.1, Confidentiality::Public)]);
    run.step(support::job_spec(0));
    let step = run.call(0, "fs.read", json!({ "path": "secret.txt" }));
    let (_, call_id, _) = tool_runs(&step).remove(0);
    let step = run.step(support::tool_done(0, &call_id));
    assert_eq!(
        run.state(0),
        ProcessState::Failed(FailReason::NoPermittedCore)
    );
    assert!(step.trace.contains(&TraceEvent::LeakBlocked {
        pid: Pid(0),
        tool: "generate".to_owned(),
        sources: Vec::new(),
    }));
    assert!(used(&step).is_empty());
}

#[test]
fn a_confidential_process_waits_when_the_permitted_core_is_offline() {
    let mut run = kernel(vec![
        core("cheap-public", 0.1, Confidentiality::Public),
        core("dear-private", 5.0, Confidentiality::Confidential),
    ]);
    run.step(support::job_spec(0));
    run.step(Input::CoreStatus {
        core: CoreId::new("dear-private"),
        online: false,
    });
    let step = run.call(0, "fs.read", json!({ "path": "secret.txt" }));
    let (_, call_id, _) = tool_runs(&step).remove(0);
    let step = run.step(support::tool_done(0, &call_id));
    assert_eq!(run.state(0), ProcessState::Ready);
    assert!(used(&step).is_empty());
    assert!(
        step.trace
            .iter()
            .all(|event| !matches!(event, TraceEvent::LeakBlocked { .. }))
    );

    let step = run.step(Input::CoreStatus {
        core: CoreId::new("dear-private"),
        online: true,
    });
    assert_eq!(used(&step), ["dear-private"]);
}

#[test]
fn a_process_becoming_confidential_moves_to_a_permitted_core_on_its_next_turn() {
    let mut run = kernel(vec![
        core("cheap-public", 0.1, Confidentiality::Public),
        core("dear-private", 5.0, Confidentiality::Confidential),
    ]);
    let first = run.step(support::job_spec(0));
    assert_eq!(used(&first), ["cheap-public"]);
    read_secret(&mut run);
    assert_eq!(
        run.kernel.process_state(Pid(0)),
        Some(ProcessState::Running(grusmi_abi::RunPhase::Calling {
            core: CoreId::new("dear-private"),
        }))
    );
}

#[test]
fn a_public_process_may_use_any_core() {
    let mut run = kernel(vec![
        core("cheap-public", 0.1, Confidentiality::Public),
        core("dear-private", 5.0, Confidentiality::Confidential),
    ]);
    let step = run.step(support::job_spec(0));
    assert_eq!(used(&step), ["cheap-public"]);
}

struct Elsewhere;

impl Placement for Elsewhere {
    fn place(&mut self, view: &PlacementView) -> Option<CoreId> {
        view.candidates
            .iter()
            .find(|candidate| Some(&candidate.core) != view.last_core.as_ref())
            .or(view.candidates.first())
            .map(|candidate| candidate.core.clone())
    }
}

#[test]
fn a_tainted_process_migrates_to_a_core_that_accepts_its_label() {
    let mut run = kernel(vec![
        core("cloud", 0.1, Confidentiality::Public),
        core("local", 5.0, Confidentiality::Confidential),
    ]);
    let first = run.step(support::job_spec(0));
    assert_eq!(used(&first), ["cloud"]);
    let step = run.call(0, "fs.read", json!({ "path": "secret.txt" }));
    let (_, call_id, _) = tool_runs(&step).remove(0);
    let step = run.step(support::tool_done(0, &call_id));
    let migrated = step
        .trace
        .iter()
        .position(|event| {
            *event
                == TraceEvent::Migrated {
                    pid: Pid(0),
                    from: CoreId::new("cloud"),
                    to: CoreId::new("local"),
                }
        })
        .expect("no migration in the trace");
    let started = step
        .trace
        .iter()
        .position(
            |event| matches!(event, TraceEvent::TurnStarted { core, .. } if core.0 == "local"),
        )
        .unwrap();
    assert!(migrated < started);
}

#[test]
fn moving_for_load_is_not_a_migration() {
    let mut run = Run::new(
        Setup {
            cores: vec![
                core("left", 1.0, Confidentiality::Confidential),
                core("right", 1.0, Confidentiality::Confidential),
            ],
            placement: Box::new(Elsewhere),
            dispatch: Box::new(support::Oldest(1)),
            ..Setup::default()
        }
        .build(),
    );
    let first = run.step(support::job_spec(0));
    let step = run.call(0, "fs.read", json!({ "path": "secret.txt" }));
    let (_, call_id, _) = tool_runs(&step).remove(0);
    let second = run.step(support::tool_done(0, &call_id));
    assert_ne!(used(&first), used(&second));
    assert!(
        second
            .trace
            .iter()
            .all(|event| !matches!(event, TraceEvent::Migrated { .. }))
    );
}
