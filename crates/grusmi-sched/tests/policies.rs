use std::collections::BTreeMap;

use grusmi_abi::{CoreId, CoreSize, DomainId, Dur, JobId, Pid, Prefer, Ts};
use grusmi_core::{
    AdmissionView, CoreCandidate, DispatchView, DomainCandidate, DomainView, Params, PlacementView,
    QueuedJob, ReadyProcess,
};
use grusmi_sched::default_registry;

fn params(pairs: &[(&str, &str)]) -> Params {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn fifo_admission_takes_the_oldest_jobs_first() {
    let mut policy = default_registry()
        .admission("fifo", &Params::new())
        .unwrap();
    let view = AdmissionView {
        now: Ts(100),
        queue: vec![
            QueuedJob {
                job: JobId(2),
                arrived: Ts(30),
            },
            QueuedJob {
                job: JobId(1),
                arrived: Ts(10),
            },
            QueuedJob {
                job: JobId(3),
                arrived: Ts(10),
            },
        ],
        free_slots: 2,
    };
    assert_eq!(policy.admit(&view), vec![JobId(1), JobId(3)]);
}

#[test]
fn threshold_swapper_needs_a_valid_duration() {
    let registry = default_registry();
    assert!(registry.swapper("threshold", &Params::new()).is_err());
    assert!(
        registry
            .swapper("threshold", &params(&[("after", "soon")]))
            .is_err()
    );
    let mut policy = registry
        .swapper("threshold", &params(&[("after", "10m")]))
        .unwrap();
    let view = grusmi_core::BlockedView {
        now: Ts(0),
        pid: Pid(0),
        reason: grusmi_abi::BlockReason::Operator,
    };
    assert_eq!(policy.suspend_after(&view), Some(Dur::from_mins(10)));
}

#[test]
fn round_robin_reads_its_quantum() {
    let registry = default_registry();
    assert_eq!(
        registry
            .dispatch("round_robin", &Params::new())
            .unwrap()
            .quantum_turns(),
        4
    );
    assert_eq!(
        registry
            .dispatch("round_robin", &params(&[("quantum", "2")]))
            .unwrap()
            .quantum_turns(),
        2
    );
    assert!(
        registry
            .dispatch("round_robin", &params(&[("quantum", "0")]))
            .is_err()
    );
    assert_eq!(
        registry
            .dispatch("fifo", &Params::new())
            .unwrap()
            .quantum_turns(),
        u32::MAX
    );
}

#[test]
fn dispatch_picks_the_longest_waiting_process() {
    let mut policy = default_registry()
        .dispatch("round_robin", &Params::new())
        .unwrap();
    let view = DispatchView {
        now: Ts(100),
        domain: DomainId::new("d"),
        ready: vec![
            ReadyProcess {
                pid: Pid(5),
                job: JobId(5),
                ready_since: Ts(40),
                last_core: None,
            },
            ReadyProcess {
                pid: Pid(2),
                job: JobId(2),
                ready_since: Ts(20),
                last_core: None,
            },
        ],
        running: BTreeMap::new(),
    };
    assert_eq!(policy.pick(&view), Some(Pid(2)));
}

#[test]
fn dispatch_serves_the_job_with_fewer_running_processes_first() {
    for name in ["fifo", "round_robin"] {
        let mut policy = default_registry().dispatch(name, &Params::new()).unwrap();
        let ready = vec![
            ReadyProcess {
                pid: Pid(1),
                job: JobId(0),
                ready_since: Ts(10),
                last_core: None,
            },
            ReadyProcess {
                pid: Pid(7),
                job: JobId(1),
                ready_since: Ts(50),
                last_core: None,
            },
        ];
        let busy = DispatchView {
            now: Ts(100),
            domain: DomainId::new("d"),
            ready: ready.clone(),
            running: BTreeMap::from([(JobId(0), 3)]),
        };
        assert_eq!(policy.pick(&busy), Some(Pid(7)), "{name}");
        let idle = DispatchView {
            running: BTreeMap::new(),
            ..busy
        };
        assert_eq!(policy.pick(&idle), Some(Pid(1)), "{name}");
    }
}

#[test]
fn cheapest_policies_break_ties_by_name() {
    let registry = default_registry();
    let mut domains = registry.domain_select("cheapest", &Params::new()).unwrap();
    let view = DomainView {
        now: Ts(0),
        pid: Pid(0),
        requires: Vec::new(),
        candidates: vec![
            DomainCandidate {
                domain: DomainId::new("zeta"),
                cheapest_input_cost: 1.0,
            },
            DomainCandidate {
                domain: DomainId::new("alpha"),
                cheapest_input_cost: 1.0,
            },
            DomainCandidate {
                domain: DomainId::new("beta"),
                cheapest_input_cost: 3.0,
            },
        ],
    };
    assert_eq!(domains.select(&view), Some(DomainId::new("alpha")));
    let view = placing(
        Ts(0),
        None,
        Prefer::Cheap,
        vec![
            candidate("cloud", 3.0, CoreSize::Small, None),
            candidate("local", 0.0, CoreSize::Small, None),
            candidate("backup", 0.0, CoreSize::Small, None),
        ],
    );
    assert_eq!(cheapest(&view), CoreId::new("backup"));
}

fn candidate(core: &str, input_cost: f64, size: CoreSize, cache_ttl: Option<Dur>) -> CoreCandidate {
    CoreCandidate {
        core: CoreId::new(core),
        input_cost,
        free_slots: 1,
        size,
        cache_ttl,
    }
}

fn placing(
    now: Ts,
    last: Option<(&str, Ts)>,
    prefer: Prefer,
    candidates: Vec<CoreCandidate>,
) -> PlacementView {
    PlacementView {
        now,
        pid: Pid(0),
        last_core: last.map(|(core, _)| CoreId::new(core)),
        last_turn_end: last.map(|(_, ended)| ended),
        prefer,
        candidates,
    }
}

fn cheapest(view: &PlacementView) -> CoreId {
    default_registry()
        .placement("cheapest", &Params::new())
        .unwrap()
        .place(view)
        .unwrap()
}

fn warm_pool() -> Vec<CoreCandidate> {
    vec![
        candidate("big", 3.0, CoreSize::Large, Some(Dur::from_mins(5))),
        candidate("small", 0.0, CoreSize::Small, None),
    ]
}

#[test]
fn an_process_stays_on_a_core_whose_cache_is_still_warm() {
    let ended = Ts(1_000);
    let within = placing(
        ended.plus(Dur::from_secs(299)),
        Some(("big", ended)),
        Prefer::Cheap,
        warm_pool(),
    );
    assert_eq!(cheapest(&within), CoreId::new("big"));
    let expired = placing(
        ended.plus(Dur::from_mins(5)),
        Some(("big", ended)),
        Prefer::Cheap,
        warm_pool(),
    );
    assert_eq!(cheapest(&expired), CoreId::new("small"));
}

#[test]
fn affinity_needs_a_declared_cache_a_finished_turn_and_a_free_core() {
    let mut uncached = warm_pool();
    uncached[0].cache_ttl = None;
    let view = placing(Ts(10), Some(("big", Ts(5))), Prefer::Cheap, uncached);
    assert_eq!(cheapest(&view), CoreId::new("small"));
    let mut unfinished = placing(Ts(10), Some(("big", Ts(5))), Prefer::Cheap, warm_pool());
    unfinished.last_turn_end = None;
    assert_eq!(cheapest(&unfinished), CoreId::new("small"));
    let busy = placing(
        Ts(10),
        Some(("big", Ts(5))),
        Prefer::Cheap,
        vec![candidate("small", 0.0, CoreSize::Small, None)],
    );
    assert_eq!(cheapest(&busy), CoreId::new("small"));
}

#[test]
fn a_preferred_size_goes_first_but_never_makes_the_process_wait() {
    let pool = vec![
        candidate("big", 3.0, CoreSize::Large, None),
        candidate("huge", 9.0, CoreSize::Large, None),
        candidate("small", 0.0, CoreSize::Small, None),
        candidate("tiny", 0.5, CoreSize::Small, None),
    ];
    let large = placing(Ts(0), None, Prefer::Large, pool.clone());
    assert_eq!(cheapest(&large), CoreId::new("big"));
    let small = placing(Ts(0), None, Prefer::Small, pool.clone());
    assert_eq!(cheapest(&small), CoreId::new("small"));
    let cheap = placing(Ts(0), None, Prefer::Cheap, pool);
    assert_eq!(cheapest(&cheap), CoreId::new("small"));
    let only_small = placing(
        Ts(0),
        None,
        Prefer::Large,
        vec![
            candidate("tiny", 0.5, CoreSize::Small, None),
            candidate("small", 0.0, CoreSize::Small, None),
        ],
    );
    assert_eq!(cheapest(&only_small), CoreId::new("small"));
}

#[test]
fn a_warm_cache_beats_the_preferred_size() {
    let view = placing(
        Ts(60),
        Some(("small", Ts(0))),
        Prefer::Large,
        vec![
            candidate("big", 3.0, CoreSize::Large, None),
            candidate("small", 0.0, CoreSize::Small, Some(Dur::from_mins(5))),
        ],
    );
    assert_eq!(cheapest(&view), CoreId::new("small"));
}

#[test]
fn admission_and_swapper_reject_unknown_parameters() {
    let registry = default_registry();
    let stray = params(&[("after", "10m")]);
    let error = registry.swapper("never", &stray).err().unwrap();
    assert!(error.contains("unknown parameter `after`"), "{error}");
    let error = registry.admission("fifo", &stray).err().unwrap();
    assert!(error.contains("unknown parameter `after`"), "{error}");
    let error = registry
        .swapper("threshold", &params(&[("after", "10m"), ("afer", "1m")]))
        .err()
        .unwrap();
    assert!(error.contains("unknown parameter `afer`"), "{error}");
}

#[test]
fn threshold_swapper_never_suspends_a_process_that_waits_for_a_tool() {
    let registry = default_registry();
    let mut policy = registry
        .swapper("threshold", &params(&[("after", "10m")]))
        .unwrap();
    let after = |policy: &mut Box<dyn grusmi_core::Swapper>, reason| {
        policy.suspend_after(&grusmi_core::BlockedView {
            now: Ts(0),
            pid: Pid(0),
            reason,
        })
    };
    use grusmi_abi::BlockReason;
    assert_eq!(after(&mut policy, BlockReason::Tool), None);
    for reason in [
        BlockReason::Operator,
        BlockReason::Child,
        BlockReason::Pipe,
        BlockReason::Resource,
    ] {
        assert_eq!(
            after(&mut policy, reason),
            Some(Dur::from_mins(10)),
            "{reason:?}"
        );
    }
}
