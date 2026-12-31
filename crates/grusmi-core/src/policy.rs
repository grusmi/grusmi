use std::collections::BTreeMap;

use grusmi_abi::{
    BlockReason, CoreId, CoreSize, DomainId, Dur, Feature, JobId, Pid, Prefer, ReclaimCause, Ts,
};

use crate::memory::{PageKind, PageState};

#[derive(Clone, Debug, PartialEq)]
pub struct QueuedJob {
    pub job: JobId,
    pub arrived: Ts,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AdmissionView {
    pub now: Ts,
    pub queue: Vec<QueuedJob>,
    pub free_slots: usize,
}

pub trait Admission: Send {
    fn admit(&mut self, view: &AdmissionView) -> Vec<JobId>;
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlockedView {
    pub now: Ts,
    pub pid: Pid,
    pub reason: BlockReason,
}

pub trait Swapper: Send {
    fn suspend_after(&mut self, view: &BlockedView) -> Option<Dur>;
}

#[derive(Clone, Debug, PartialEq)]
pub struct DomainCandidate {
    pub domain: DomainId,
    pub cheapest_input_cost: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DomainView {
    pub now: Ts,
    pub pid: Pid,
    pub requires: Vec<Feature>,
    pub candidates: Vec<DomainCandidate>,
}

pub trait DomainSelect: Send {
    fn select(&mut self, view: &DomainView) -> Option<DomainId>;
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReadyProcess {
    pub pid: Pid,
    pub job: JobId,
    pub ready_since: Ts,
    pub last_core: Option<CoreId>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DispatchView {
    pub now: Ts,
    pub domain: DomainId,
    pub ready: Vec<ReadyProcess>,
    pub running: BTreeMap<JobId, u32>,
}

pub trait Dispatch: Send {
    fn pick(&mut self, view: &DispatchView) -> Option<Pid>;
    fn quantum_turns(&self) -> u32;
}

#[derive(Clone, Debug, PartialEq)]
pub struct CoreCandidate {
    pub core: CoreId,
    pub input_cost: f64,
    pub free_slots: u32,
    pub size: CoreSize,
    pub cache_ttl: Option<Dur>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlacementView {
    pub now: Ts,
    pub pid: Pid,
    pub last_core: Option<CoreId>,
    pub last_turn_end: Option<Ts>,
    pub prefer: Prefer,
    pub candidates: Vec<CoreCandidate>,
}

pub trait Placement: Send {
    fn place(&mut self, view: &PlacementView) -> Option<CoreId>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageView {
    pub address: String,
    pub kind: PageKind,
    pub tokens: u64,
    pub stub_tokens: u64,
    pub last_used: u32,
    pub pinned: bool,
    pub state: PageState,
    pub previous_phase: bool,
}

impl PageView {
    pub fn evictable(&self) -> bool {
        !self.pinned && self.state == PageState::Resident && self.stub_tokens < self.tokens
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PagerView {
    pub pid: Pid,
    pub cause: ReclaimCause,
    pub total: u64,
    pub target: u64,
    pub small_only: bool,
    pub pages: Vec<PageView>,
}

pub trait Pager: Send {
    fn evict(&mut self, view: &PagerView) -> Vec<String>;
}
