use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::{BlockReason, CoreId, CoreSize, DomainId, Dur, JobId, Pid, Prefer, Ts};
use grusmi_core::{
    Admission, AdmissionView, BlockedView, CoreCandidate, Dispatch, DispatchView, DomainCandidate,
    DomainSelect, DomainView, Placement, PlacementView, QueuedJob, ReadyProcess, Swapper,
};

const ROUNDS: u64 = 200;

struct Draws(u64);

impl Draws {
    fn draw(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.draw() % bound.max(1)
    }
}

pub fn admission(make: &dyn Fn() -> Box<dyn Admission>) -> Result<(), String> {
    let (mut first, mut second) = (make(), make());
    let mut draws = Draws(1);
    for round in 0..ROUNDS {
        let size = draws.below(6);
        let view = AdmissionView {
            now: Ts(draws.below(10_000)),
            queue: (0..size)
                .map(|job| QueuedJob {
                    job: JobId(job),
                    arrived: Ts(draws.below(1_000)),
                })
                .collect(),
            free_slots: usize::try_from(draws.below(4)).unwrap_or(0),
        };
        let chosen = first.admit(&view);
        if chosen != second.admit(&view) {
            return Err(format!("round {round}: admission is not deterministic"));
        }
        if chosen.len() > view.free_slots {
            return Err(format!("round {round}: admitted more jobs than free slots"));
        }
        let mut seen = BTreeSet::new();
        for job in &chosen {
            if !view.queue.iter().any(|queued| queued.job == *job) {
                return Err(format!("round {round}: admitted a job that is not queued"));
            }
            if !seen.insert(*job) {
                return Err(format!("round {round}: admitted the same job twice"));
            }
        }
        if view.free_slots > 0 && !view.queue.is_empty() && chosen.is_empty() {
            return Err(format!(
                "round {round}: left free slots idle with a non-empty queue"
            ));
        }
    }
    Ok(())
}

pub fn swapper(make: &dyn Fn() -> Box<dyn Swapper>) -> Result<(), String> {
    let (mut first, mut second) = (make(), make());
    let mut draws = Draws(2);
    let reasons = [
        BlockReason::Tool,
        BlockReason::Operator,
        BlockReason::Child,
        BlockReason::Resource,
    ];
    for round in 0..ROUNDS {
        let reason = reasons[usize::try_from(draws.below(4)).unwrap_or(0)];
        let view = BlockedView {
            now: Ts(draws.below(10_000)),
            pid: Pid(draws.below(10)),
            reason,
        };
        if first.suspend_after(&view) != second.suspend_after(&view) {
            return Err(format!("round {round}: swapper is not deterministic"));
        }
    }
    Ok(())
}

pub fn domain_select(make: &dyn Fn() -> Box<dyn DomainSelect>) -> Result<(), String> {
    let (mut first, mut second) = (make(), make());
    let mut draws = Draws(3);
    for round in 0..ROUNDS {
        let size = 1 + draws.below(4);
        let view = DomainView {
            now: Ts(draws.below(10_000)),
            pid: Pid(draws.below(10)),
            requires: Vec::new(),
            candidates: (0..size)
                .map(|index| DomainCandidate {
                    domain: DomainId::new(format!("d{index}")),
                    cheapest_input_cost: draws.below(5) as f64,
                })
                .collect(),
        };
        let chosen = first.select(&view);
        if chosen != second.select(&view) {
            return Err(format!(
                "round {round}: domain selection is not deterministic"
            ));
        }
        match chosen {
            Some(domain)
                if view
                    .candidates
                    .iter()
                    .any(|candidate| candidate.domain == domain) => {}
            _ => return Err(format!("round {round}: chose no candidate domain")),
        }
    }
    Ok(())
}

pub fn dispatch(make: &dyn Fn() -> Box<dyn Dispatch>) -> Result<(), String> {
    let (mut first, mut second) = (make(), make());
    if first.quantum_turns() == 0 {
        return Err("quantum must be at least one turn".to_owned());
    }
    let mut draws = Draws(4);
    for round in 0..ROUNDS {
        let size = 1 + draws.below(5);
        let mut ready: Vec<ReadyProcess> = (0..size)
            .map(|pid| ReadyProcess {
                pid: Pid(pid),
                job: JobId(pid),
                ready_since: Ts(draws.below(1_000)),
                last_core: None,
            })
            .collect();
        ready.sort_by(|a, b| a.ready_since.cmp(&b.ready_since).then(a.pid.cmp(&b.pid)));
        let view = DispatchView {
            now: Ts(1_000),
            domain: DomainId::new("d"),
            ready,
            running: BTreeMap::new(),
        };
        let chosen = first.pick(&view);
        if chosen != second.pick(&view) {
            return Err(format!("round {round}: dispatch is not deterministic"));
        }
        match chosen {
            Some(pid) if view.ready.iter().any(|entry| entry.pid == pid) => {}
            _ => return Err(format!("round {round}: picked no ready process")),
        }
    }
    let mut policy = make();
    let mut ready: Vec<ReadyProcess> = (0..5)
        .map(|pid| ReadyProcess {
            pid: Pid(pid),
            job: JobId(pid),
            ready_since: Ts(pid),
            last_core: None,
        })
        .collect();
    let mut served = [0_u32; 5];
    for step in 0..50 {
        let view = DispatchView {
            now: Ts(100 + step),
            domain: DomainId::new("d"),
            ready: ready.clone(),
            running: BTreeMap::new(),
        };
        let pid = policy
            .pick(&view)
            .ok_or_else(|| "picked nobody with processes ready".to_owned())?;
        let position = ready
            .iter()
            .position(|entry| entry.pid == pid)
            .ok_or_else(|| "picked an process that is not ready".to_owned())?;
        ready.remove(position);
        served[usize::try_from(pid.0).unwrap_or(0)] += 1;
        ready.push(ReadyProcess {
            pid,
            job: JobId(pid.0),
            ready_since: Ts(100 + step),
            last_core: None,
        });
    }
    if served.contains(&0) {
        return Err(format!("some processes starved: served {served:?}"));
    }
    Ok(())
}

pub fn placement(make: &dyn Fn() -> Box<dyn Placement>) -> Result<(), String> {
    let (mut first, mut second) = (make(), make());
    let mut draws = Draws(5);
    for round in 0..ROUNDS {
        let size = 1 + draws.below(4);
        let view = PlacementView {
            now: Ts(draws.below(10_000)),
            pid: Pid(draws.below(10)),
            last_core: Some(CoreId::new(format!("c{}", draws.below(5)))),
            last_turn_end: Some(Ts(draws.below(10_000))),
            prefer: [Prefer::Cheap, Prefer::Large, Prefer::Small][draws.below(3) as usize],
            candidates: (0..size)
                .map(|index| CoreCandidate {
                    core: CoreId::new(format!("c{index}")),
                    input_cost: draws.below(5) as f64,
                    free_slots: 1 + u32::try_from(draws.below(3)).unwrap_or(0),
                    size: if draws.below(2) == 0 {
                        CoreSize::Small
                    } else {
                        CoreSize::Large
                    },
                    cache_ttl: (draws.below(2) == 0).then(|| Dur::from_secs(draws.below(600))),
                })
                .collect(),
        };
        let chosen = first.place(&view);
        if chosen != second.place(&view) {
            return Err(format!("round {round}: placement is not deterministic"));
        }
        match chosen {
            Some(core)
                if view
                    .candidates
                    .iter()
                    .any(|candidate| candidate.core == core) => {}
            _ => return Err(format!("round {round}: chose no candidate core")),
        }
    }
    Ok(())
}
