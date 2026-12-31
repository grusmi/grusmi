mod support;

use grusmi_abi::{
    CacheKind, CoreId, CoreSize, CpuError, Dur, Input, JobSpec, Output, Pid, Prefer, Ts, TurnId,
};
use grusmi_core::Kernel;
use serde_json::json;
use support::{Recorder, Run, Setup, Views, submitted, task};

fn kernel(views: &Views) -> Kernel {
    let mut big = support::core("big", 8);
    big.size = CoreSize::Large;
    big.cache = CacheKind::Implicit {
        ttl: Dur::from_mins(5),
    };
    Setup {
        cores: vec![support::core("small", 8), big],
        multiprogramming: 8,
        dispatch: Box::new(support::Oldest(1)),
        placement: Box::new(Recorder(views.clone())),
        ..Setup::default()
    }
    .build()
}

fn submit(run: &mut Run, job_spec: JobSpec) {
    run.step(submitted(0, job_spec));
}

fn job_spec(prefer: Option<Prefer>) -> JobSpec {
    JobSpec {
        prefer,
        ..task("fs.read, sys_clone")
    }
}

#[test]
fn candidates_carry_the_core_size_and_cache_lifetime() {
    let views = Views::default();
    let mut run = Run::new(kernel(&views));
    submit(&mut run, job_spec(None));
    let view = views.last(0);
    assert_eq!(view.prefer, Prefer::Cheap);
    assert_eq!(view.last_core, None);
    assert_eq!(view.last_turn_end, None);
    let big = view
        .candidates
        .iter()
        .find(|candidate| candidate.core == CoreId::new("big"))
        .unwrap();
    assert_eq!(big.size, CoreSize::Large);
    assert_eq!(big.cache_ttl, Some(Dur::from_mins(5)));
    let small = &view.candidates[0];
    assert_eq!(small.size, CoreSize::Small);
    assert_eq!(small.cache_ttl, None);
}

#[test]
fn the_next_placement_sees_when_and_where_the_last_turn_ended() {
    let views = Views::default();
    let mut run = Run::new(kernel(&views));
    submit(&mut run, job_spec(None));
    run.call(0, "fs.read", json!({ "path": "a" }));
    let ended = Ts(run.now);
    run.step(support::tool_done(0, &format!("0-{}-0", run.turns[&0])));
    let view = views.last(0);
    assert_eq!(view.last_core, Some(CoreId::new("small")));
    assert_eq!(view.last_turn_end, Some(ended));
}

#[test]
fn a_failed_turn_leaves_no_warm_cache_behind() {
    let views = Views::default();
    let mut run = Run::new(kernel(&views));
    submit(&mut run, job_spec(None));
    run.call(0, "fs.read", json!({ "path": "a" }));
    run.step(support::tool_done(0, &format!("0-{}-0", run.turns[&0])));
    assert!(views.last(0).last_turn_end.is_some());
    let step = run.step(Input::TurnFailed {
        pid: Pid(0),
        turn: TurnId(run.turns[&0]),
        error: CpuError::Unavailable,
    });
    let timer = step
        .outputs
        .iter()
        .find_map(|output| match output {
            Output::SetTimer { timer, at } => Some((*timer, *at)),
            _ => None,
        })
        .expect("the retry arms a timer");
    run.now = timer.1.0;
    run.step(Input::TimerFired { timer: timer.0 });
    let retried = views.last(0);
    assert_eq!(retried.last_core, Some(CoreId::new("small")));
    assert_eq!(retried.last_turn_end, None);
}

#[test]
fn the_job_preference_applies_to_its_process() {
    let views = Views::default();
    let mut run = Run::new(kernel(&views));
    submit(&mut run, job_spec(Some(Prefer::Large)));
    assert_eq!(views.last(0).prefer, Prefer::Large);
}

#[test]
fn a_clone_inherits_the_preference_of_its_parent() {
    let views = Views::default();
    let mut run = Run::new(kernel(&views));
    submit(&mut run, job_spec(Some(Prefer::Large)));
    run.call(0, "sys_clone", json!({ "mode": "fork" }));
    assert_eq!(views.last(1).prefer, Prefer::Large);
}
