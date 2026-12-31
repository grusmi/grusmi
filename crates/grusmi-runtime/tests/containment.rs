mod support;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use grusmi_abi::{
    CoreId, CpuError, CpuResponse, FailReason, Input, JobId, JobSpec, LogLine, Pid, ProcessState,
    TimerId, Ts,
};
use grusmi_core::{Admission, AdmissionView, Placement, PlacementView, Registry};
use grusmi_devices::DeviceTable;
use grusmi_runtime::{Cores, Engine, External, Finished, Inbox, WalConfig};
use grusmi_sched::default_registry;
use serde_json::json;
use support::{
    Rig, assert_replays, calls, compile, config, cores, daemon_file, drive, exit, program_job,
    routed_cores, submit, task,
};
use tokio::time;

struct Refuses {
    inner: Box<dyn Admission>,
    job: JobId,
}

impl Admission for Refuses {
    fn admit(&mut self, view: &AdmissionView) -> Vec<JobId> {
        assert!(
            view.queue.iter().all(|queued| queued.job != self.job),
            "broken admission policy"
        );
        self.inner.admit(view)
    }
}

struct Holds {
    inner: Box<dyn Admission>,
    job: JobId,
    armed: Arc<Mutex<Option<Ts>>>,
}

impl Admission for Holds {
    fn admit(&mut self, view: &AdmissionView) -> Vec<JobId> {
        let armed = *self.armed.lock().unwrap();
        assert!(
            armed.is_none_or(|since| view.now <= since),
            "broken admission policy"
        );
        let mut chosen = self.inner.admit(view);
        chosen.retain(|job| *job != self.job);
        chosen
    }
}

struct Strays {
    inner: Box<dyn Placement>,
    pid: Pid,
}

impl Placement for Strays {
    fn place(&mut self, view: &PlacementView) -> Option<CoreId> {
        if view.pid == self.pid && view.last_core.is_some() {
            return Some(CoreId::new("nowhere"));
        }
        self.inner.place(view)
    }
}

fn refusing(job: JobId) -> Registry {
    let mut registry = default_registry();
    registry.register_admission("fifo", move |params| {
        Ok(Box::new(Refuses {
            inner: default_registry().admission("fifo", params)?,
            job,
        }))
    });
    registry
}

fn holding(job: JobId, armed: Arc<Mutex<Option<Ts>>>) -> Registry {
    let mut registry = default_registry();
    registry.register_admission("fifo", move |params| {
        Ok(Box::new(Holds {
            inner: default_registry().admission("fifo", params)?,
            job,
            armed: Arc::clone(&armed),
        }))
    });
    registry
}

fn straying(pid: Pid) -> Registry {
    let mut registry = default_registry();
    registry.register_placement("cheapest", move |params| {
        Ok(Box::new(Strays {
            inner: default_registry().placement("cheapest", params)?,
            pid,
        }))
    });
    registry
}

fn engine(config: &WalConfig, cores: Cores, registry: Registry) -> (Engine, Inbox) {
    let registry = Arc::new(registry);
    let (engine, inbox) = Rig {
        registry: Arc::clone(&registry),
        ..Rig::new(config)
    }
    .start(cores);
    let owned = config.clone();
    let engine = engine.with_rebuild(move || owned.build_kernel(&registry));
    (engine, inbox)
}

fn alpha() -> JobSpec {
    task("", "Work on alpha")
}

fn beta() -> JobSpec {
    task("", "Work on beta")
}

fn two_jobs(config: &WalConfig) -> Cores {
    let steps = || {
        vec![
            calls(0, vec![("sys_mem_usage", json!({}))]),
            exit(1, "done"),
        ]
    };
    routed_cores(
        config,
        vec![("Work on alpha", steps()), ("Work on beta", steps())],
    )
}

fn parallel() -> WalConfig {
    let mut config = config();
    config.kernel.multiprogramming = 2;
    config.nodes[0].core.as_mut().unwrap().concurrency = 2;
    config
}

#[tokio::test]
async fn a_job_the_admission_policy_breaks_on_is_rejected_and_the_other_job_finishes() {
    let config = parallel();
    let (mut engine, mut inbox) = engine(&config, two_jobs(&config), refusing(JobId(1)));
    submit(&mut engine, 0, alpha()).unwrap();
    let rejected = submit(&mut engine, 1, beta()).unwrap();
    assert_eq!(
        rejected,
        vec![Finished {
            job: JobId(1),
            ok: false
        }]
    );
    let reason = engine.rejection(JobId(1)).unwrap().reason.clone();
    assert!(
        reason.starts_with("the kernel rejected an input: the kernel panicked"),
        "{reason}"
    );
    assert!(reason.contains("broken admission policy"), "{reason}");
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert_eq!(
        finished,
        vec![Finished {
            job: JobId(0),
            ok: true
        }]
    );
    assert_eq!(engine.rejection(JobId(0)), None);
    let log = engine.into_lines();
    assert!(!log.iter().any(|line| matches!(
        line,
        LogLine::Input {
            input: Input::JobSubmitted { job: JobId(1), .. },
            ..
        }
    )));
    assert_replays(&config, &refusing(JobId(1)), &DeviceTable::new(), &log);
}

#[tokio::test]
async fn a_turn_the_placement_policy_breaks_on_kills_only_its_job() {
    let mut config = parallel();
    config.kernel.quantum_turns = 1;
    let (mut engine, mut inbox) = engine(&config, two_jobs(&config), straying(Pid(1)));
    submit(&mut engine, 0, alpha()).unwrap();
    submit(&mut engine, 1, beta()).unwrap();
    let finished = drive(&mut engine, &mut inbox, &[0, 1]).await;
    assert!(finished.contains(&Finished {
        job: JobId(0),
        ok: true
    }));
    assert!(finished.contains(&Finished {
        job: JobId(1),
        ok: false
    }));
    let reason = engine.rejection(JobId(1)).unwrap().reason.clone();
    assert!(
        reason.contains("placement policy chose a core that is not a candidate"),
        "{reason}"
    );
    assert_eq!(
        engine.kernel().process_state(Pid(1)),
        Some(ProcessState::Failed(FailReason::Killed))
    );
    let log = engine.into_lines();
    assert!(log.iter().any(|line| matches!(
        line,
        LogLine::Input {
            input: Input::KillJob { job: JobId(1) },
            ..
        }
    )));
    assert_replays(&config, &straying(Pid(1)), &DeviceTable::new(), &log);
}

#[tokio::test]
async fn an_input_of_no_job_is_dropped_and_the_kernel_keeps_its_state() {
    let config = parallel();
    let armed = Arc::new(Mutex::new(None));
    let (mut engine, _inbox) = engine(
        &config,
        two_jobs(&config),
        holding(JobId(0), Arc::clone(&armed)),
    );
    submit(&mut engine, 0, alpha()).unwrap();
    assert_eq!(engine.kernel().queued_jobs(), 1);
    *armed.lock().unwrap() = Some(engine.now());
    time::sleep(Duration::from_millis(5)).await;
    let before = engine.lines().len();
    let finished = engine
        .step(Input::TimerFired { timer: TimerId(99) })
        .unwrap();
    assert!(finished.is_empty());
    assert_eq!(engine.lines().len(), before);
    assert_eq!(engine.kernel().queued_jobs(), 1);
    assert_eq!(engine.rejection(JobId(0)), None);
}

#[tokio::test]
async fn without_a_way_to_rebuild_the_kernel_a_rejected_input_is_fatal() {
    let config = parallel();
    let (mut engine, _inbox) = Rig {
        registry: Arc::new(refusing(JobId(0))),
        ..Rig::new(&config)
    }
    .start(two_jobs(&config));
    let error = submit(&mut engine, 0, alpha()).unwrap_err();
    assert!(error.contains("broken admission policy"), "{error}");
    assert!(error.contains("cannot be rebuilt"), "{error}");
    assert_eq!(engine.broken(), Some(error.as_str()));
}

#[tokio::test]
async fn a_core_recovery_the_kernel_rejects_is_probed_again() {
    let config = parallel();
    let core = CoreId::new(config.nodes[0].name.clone());
    let armed = Arc::new(Mutex::new(None));
    let (mut engine, mut inbox) = engine(
        &config,
        two_jobs(&config),
        holding(JobId(0), Arc::clone(&armed)),
    );
    submit(&mut engine, 0, alpha()).unwrap();
    engine
        .step(Input::CoreStatus {
            core: core.clone(),
            online: false,
        })
        .unwrap();
    assert_eq!(engine.kernel().core_online(&core), Some(false));
    *armed.lock().unwrap() = Some(engine.now());
    time::sleep(Duration::from_millis(5)).await;
    let recovered = time::timeout(Duration::from_secs(2), inbox.recv())
        .await
        .expect("the core was not probed")
        .unwrap();
    assert!(matches!(recovered, Input::CoreStatus { online: true, .. }));
    assert!(engine.step(recovered).unwrap().is_empty());
    assert_eq!(engine.kernel().core_online(&core), Some(false));
    *armed.lock().unwrap() = None;
    let again = time::timeout(Duration::from_secs(2), inbox.recv())
        .await
        .expect("the core was never probed again")
        .unwrap();
    engine.step(again).unwrap();
    assert_eq!(engine.kernel().core_online(&core), Some(true));
    assert_eq!(engine.broken(), None);
}

const PARALLEL: &str = "Program p\nInput notes: x, as a list of text\n\nFor each note in {notes}, up to 2 at once, collecting title into titles:\n  Name {note}, into title\nReturn titles\n";

fn looping() -> JobSpec {
    JobSpec {
        arguments: BTreeMap::from([("notes".to_owned(), "[\"a\",\"b\",\"c\"]".to_owned())]),
        ..program_job(compile(PARALLEL).unwrap())
    }
}

fn queued_behind_a_loop(replies: Vec<Result<CpuResponse, CpuError>>) -> (Engine, Inbox) {
    let config = WalConfig::new(&daemon_file(""), 0, &External::default()).unwrap();
    assert_eq!(config.kernel.multiprogramming, 2);
    let (mut engine, inbox) = engine(&config, cores(&config, replies), default_registry());
    submit(&mut engine, 0, looping()).unwrap();
    submit(&mut engine, 1, looping()).unwrap();
    submit(&mut engine, 2, alpha()).unwrap();
    assert_eq!(engine.kernel().queued_jobs(), 2);
    (engine, inbox)
}

#[tokio::test]
async fn killing_a_parallel_loop_leaves_the_engine_whole() {
    let (mut engine, _inbox) = queued_behind_a_loop(Vec::new());
    engine.kill(JobId(0)).unwrap();
    assert_eq!(engine.broken(), None);
    assert_eq!(engine.kernel().queued_jobs(), 1);
}

#[tokio::test]
async fn a_parallel_loop_the_provider_rejects_leaves_the_engine_whole() {
    let refusal = CpuError::Permanent {
        reason: "http 400: no".to_owned(),
    };
    let (mut engine, mut inbox) = queued_behind_a_loop(vec![Err(refusal)]);
    let refused = time::timeout(Duration::from_secs(10), inbox.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(refused, Input::TurnFailed { .. }));
    engine.step(refused).unwrap();
    assert_eq!(engine.broken(), None);
    assert_eq!(engine.rejection(JobId(0)), None);
    assert_eq!(engine.kernel().queued_jobs(), 1);
}
