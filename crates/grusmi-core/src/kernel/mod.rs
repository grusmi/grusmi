mod actions;
mod addresses;
mod admission;
mod agents;
mod blocking;
mod clearance;
mod cores;
mod dispatching;
mod ending;
mod faults;
mod filling;
mod flow;
mod images;
mod instructions;
mod interrupted;
mod invariants;
mod kept;
mod killing;
mod locks;
mod monitor;
mod notes;
mod paging;
mod pipes;
mod processes;
mod provenance;
mod rounds;
mod scopes;
mod turns;
mod watchdog;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::mem;

use grusmi_abi::copies::shown_to_a_model;
use grusmi_abi::{
    BlockReason, CoreId, CoreSpec, DomainId, FailReason, Input, JobId, JobSpec, Message, Output,
    Pid, ProcessState, TimerId, ToolSpec, TraceEvent, Ts, has_syscall_prefix, syscall_specs,
};

use crate::config::{KernelConfig, Policies, ToolInfo};
use crate::ipc::Ipc;
use crate::pcb::{Pcb, Quota};
use crate::policy::{Admission, Dispatch, DomainSelect, Pager, Placement, QueuedJob, Swapper};
use crate::process::Table;
use crate::resources::Manager;
pub use clearance::Clearance;
pub use cores::CoreInfo;

pub const KERNEL_SEMANTICS: u32 = 36;
pub use flow::JobEnd;
use flow::{Flow, Refusal};
pub use watchdog::call_digest;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Step {
    pub outputs: Vec<Output>,
    pub trace: Vec<TraceEvent>,
}

struct Domain {
    id: DomainId,
    cores: Vec<CoreId>,
    dispatch: Box<dyn Dispatch>,
    placement: Box<dyn Placement>,
}

struct CoreSlot {
    spec: CoreSpec,
    online: bool,
    in_flight: u32,
    domain: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimerPurpose {
    Suspend(Pid),
    Eligible,
    Acquire(Pid),
    Wait(Pid),
    Approval(Pid),
    Operator(Pid),
    Deadline(Pid),
}

pub(crate) use ending::Contract;
pub(crate) use kept::Place;

pub struct Kernel {
    config: KernelConfig,
    admission: Box<dyn Admission>,
    swapper: Box<dyn Swapper>,
    domain_select: Box<dyn DomainSelect>,
    pager: Box<dyn Pager>,
    domains: Vec<Domain>,
    cores: BTreeMap<CoreId, CoreSlot>,
    tools: BTreeMap<String, ToolInfo>,
    tool_specs: Vec<ToolSpec>,
    queue: Vec<QueuedJob>,
    job_specs: BTreeMap<JobId, JobSpec>,
    processes: BTreeMap<Pid, Pcb>,
    quotas: BTreeMap<Pid, Quota>,
    wakeups: VecDeque<Pid>,
    timers: BTreeMap<TimerId, TimerPurpose>,
    manager: Manager,
    table: Table,
    ipc: Ipc,
    flows: BTreeMap<JobId, Flow>,
    refusals: BTreeMap<JobId, Refusal>,
    sealed: BTreeSet<String>,
    births: VecDeque<Pid>,
    ended: Vec<Pid>,
    next_process: u64,
    next_turn: u64,
    next_timer: u64,
    outputs: Vec<Output>,
    trace: Vec<TraceEvent>,
}

impl Kernel {
    pub fn new(config: KernelConfig, policies: Policies) -> Result<Kernel, String> {
        if config.multiprogramming == 0 {
            return Err("multiprogramming must be at least 1".to_owned());
        }
        if config.max_waiting == 0 {
            return Err("max_waiting must be at least 1".to_owned());
        }
        if config.budget.soft_tokens > config.budget.hard_tokens {
            return Err("soft token budget exceeds the hard budget".to_owned());
        }
        if config.max_processes == 0 {
            return Err("max_processes must be at least 1".to_owned());
        }
        let fraction = |value: f64| value > 0.0 && value <= 1.0;
        if !fraction(config.context_high)
            || !fraction(config.context_target)
            || config.context_target >= config.context_high
        {
            return Err(
                "context_target and context_high must be fractions with target below high"
                    .to_owned(),
            );
        }
        let mut cores = BTreeMap::new();
        for spec in &config.cores {
            if spec.concurrency == 0 {
                return Err(format!("core `{}` has zero concurrency", spec.id.0));
            }
            let slot = CoreSlot {
                spec: spec.clone(),
                online: true,
                in_flight: 0,
                domain: None,
            };
            if cores.insert(spec.id.clone(), slot).is_some() {
                return Err(format!("duplicate core `{}`", spec.id.0));
            }
        }
        if policies.domains.is_empty() {
            return Err("at least one scheduling domain is required".to_owned());
        }
        let mut domains: Vec<Domain> = Vec::new();
        for (index, setup) in policies.domains.into_iter().enumerate() {
            if domains.iter().any(|domain| domain.id == setup.id) {
                return Err(format!("duplicate domain `{}`", setup.id.0));
            }
            for core in &setup.cores {
                let slot = cores.get_mut(core).ok_or_else(|| {
                    format!(
                        "domain `{}` references unknown core `{}`",
                        setup.id.0, core.0
                    )
                })?;
                if slot.domain.is_some() {
                    return Err(format!("core `{}` belongs to more than one domain", core.0));
                }
                slot.domain = Some(index);
            }
            domains.push(Domain {
                id: setup.id,
                cores: setup.cores,
                dispatch: setup.dispatch,
                placement: setup.placement,
            });
        }
        if let Some(orphan) = cores.values().find(|slot| slot.domain.is_none()) {
            return Err(format!("core `{}` belongs to no domain", orphan.spec.id.0));
        }
        let mut tools = BTreeMap::new();
        for tool in &config.tools {
            if has_syscall_prefix(&tool.name) {
                return Err(format!(
                    "tool `{}` uses the reserved sys_ prefix",
                    tool.name
                ));
            }
            if tools.insert(tool.name.clone(), tool.clone()).is_some() {
                return Err(format!("duplicate tool `{}`", tool.name));
            }
        }
        let manager = Manager::new(config.classes.clone())?;
        let mut tool_specs = syscall_specs();
        tool_specs.extend(config.tools.iter().map(|tool| ToolSpec {
            name: tool.name.clone(),
            description: tool.description.clone(),
            parameters: shown_to_a_model(&tool.parameters),
        }));
        Ok(Kernel {
            config,
            admission: policies.admission,
            swapper: policies.swapper,
            domain_select: policies.domain_select,
            pager: policies.pager,
            domains,
            cores,
            tools,
            tool_specs,
            queue: Vec::new(),
            job_specs: BTreeMap::new(),
            processes: BTreeMap::new(),
            quotas: BTreeMap::new(),
            wakeups: VecDeque::new(),
            timers: BTreeMap::new(),
            manager,
            table: Table::default(),
            ipc: Ipc::default(),
            flows: BTreeMap::new(),
            refusals: BTreeMap::new(),
            sealed: BTreeSet::new(),
            births: VecDeque::new(),
            ended: Vec::new(),
            next_process: 0,
            next_turn: 0,
            next_timer: 0,
            outputs: Vec::new(),
            trace: Vec::new(),
        })
    }

    pub fn handle(&mut self, now: Ts, input: Input) -> Step {
        match input {
            Input::JobSubmitted { job, job_spec } => self.on_job(now, job, *job_spec),
            Input::TurnCompleted {
                pid,
                turn,
                response,
                resolved,
                unresolved,
            } => self.on_turn_completed(now, pid, turn, response, &resolved, &unresolved),
            Input::TurnFailed { pid, turn, error } => self.on_turn_failed(now, pid, turn, error),
            Input::ToolCompleted {
                pid,
                call_id,
                output,
                failed,
            } => self.on_tool_completed(now, pid, &call_id, output, failed),
            Input::ActionResolved {
                pid,
                call_id,
                resolved,
                unresolved,
            } => self.on_action_resolved(
                now,
                pid,
                &call_id,
                resolved.as_deref(),
                unresolved.as_deref(),
            ),
            Input::ToolOutOfScope {
                pid,
                call_id,
                op,
                target,
            } => self.on_tool_out_of_scope(now, pid, &call_id, &op, &target),
            Input::ToolInterrupted {
                pid,
                call_id,
                call_seq,
                resolved,
            } => self.on_tool_interrupted(now, pid, &call_id, call_seq, resolved),
            Input::External { pid, event } => self.on_external(now, pid, event),
            Input::TimerFired { timer } => self.on_timer(now, timer),
            Input::CoreStatus { core, online } => self.on_core_status(now, core, online),
            Input::KillJob { job } => self.on_kill(now, job),
            Input::Approval {
                pid,
                call_id,
                allow,
            } => self.on_approval(now, pid, &call_id, allow),
            Input::NoteWritten { pid, call_id, .. } => self.on_note_written(now, pid, &call_id),
            Input::NodeSealed { node } => self.seal_node(node),
            Input::ServerStarted { job, node } => self.on_server_started(job, node),
        }
        loop {
            self.fill_slots(now);
            let live = self.live_processes();
            let acted = self.run_ready_actions(now);
            self.schedule(now);
            if !acted && self.live_processes() == live {
                break;
            }
        }
        self.release_the_ended();
        Step {
            outputs: mem::take(&mut self.outputs),
            trace: mem::take(&mut self.trace),
        }
    }

    fn release_the_ended(&mut self) {
        for pid in mem::take(&mut self.ended) {
            let is_awaited = self.instruction_of(pid).is_some();
            if let Some(pcb) = self.processes.get_mut(&pid) {
                pcb.release_conversation();
                if !is_awaited {
                    pcb.result = None;
                }
            }
        }
    }

    pub fn live_processes(&self) -> usize {
        self.processes
            .values()
            .filter(|pcb| !pcb.state.is_final())
            .count()
    }

    pub fn queued_jobs(&self) -> usize {
        self.queue.len()
    }

    pub fn process_state(&self, pid: Pid) -> Option<ProcessState> {
        self.processes.get(&pid).map(|pcb| pcb.state.clone())
    }

    pub fn process_messages(&self, pid: Pid) -> Option<&[Message]> {
        self.processes.get(&pid).map(|pcb| pcb.messages.as_slice())
    }

    pub fn process_result(&self, pid: Pid) -> Option<&str> {
        self.processes
            .get(&pid)
            .and_then(|pcb| pcb.result.as_deref())
    }

    pub fn process_tokens(&self, pid: Pid) -> Option<u64> {
        self.processes.get(&pid).map(|pcb| pcb.tokens)
    }

    pub fn core_in_flight(&self, core: &CoreId) -> Option<u32> {
        self.cores.get(core).map(|slot| slot.in_flight)
    }

    pub fn core_online(&self, core: &CoreId) -> Option<bool> {
        self.cores.get(core).map(|slot| slot.online)
    }

    pub fn timer_process(&self, timer: TimerId) -> Option<Pid> {
        match self.timers.get(&timer)? {
            TimerPurpose::Suspend(pid)
            | TimerPurpose::Acquire(pid)
            | TimerPurpose::Wait(pid)
            | TimerPurpose::Approval(pid)
            | TimerPurpose::Operator(pid)
            | TimerPurpose::Deadline(pid) => Some(*pid),
            TimerPurpose::Eligible => None,
        }
    }

    fn set_state(&mut self, pid: Pid, to: ProcessState) {
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        let from = mem::replace(&mut pcb.state, to.clone());
        if from != to {
            self.trace.push(TraceEvent::StateChanged { pid, from, to });
        }
    }

    fn set_timer(&mut self, at: Ts, purpose: TimerPurpose) -> TimerId {
        let timer = TimerId(self.next_timer);
        self.next_timer += 1;
        self.timers.insert(timer, purpose);
        self.outputs.push(Output::SetTimer { timer, at });
        timer
    }

    fn cancel_timer(&mut self, timer: TimerId) {
        if self.timers.remove(&timer).is_some() {
            self.outputs.push(Output::CancelTimer { timer });
        }
    }

    fn counts_toward_limit(&self, pcb: &Pcb) -> bool {
        if pcb.act.is_some() {
            return false;
        }
        match pcb.state {
            ProcessState::New | ProcessState::Ready | ProcessState::Running(_) => true,
            ProcessState::Blocked(_) => self.config.counts_blocked,
            _ => false,
        }
    }

    fn active_count(&self) -> usize {
        self.processes
            .values()
            .filter(|pcb| self.counts_toward_limit(pcb))
            .count()
    }

    fn free_slots(&self) -> usize {
        self.config
            .multiprogramming
            .saturating_sub(self.active_count())
    }

    fn has_room_for_a_new_job(&self) -> bool {
        let waiting = self
            .processes
            .values()
            .filter(|pcb| match pcb.state {
                ProcessState::Blocked(BlockReason::Tool) => true,
                ProcessState::Ready => pcb.act.is_some(),
                _ => false,
            })
            .count();
        waiting < self.config.max_waiting
    }

    fn core_has_free_slot(&self, core: &CoreId) -> bool {
        self.cores
            .get(core)
            .is_some_and(|slot| slot.online && slot.in_flight < slot.spec.concurrency)
    }

    fn make_ready(&mut self, now: Ts, pid: Pid) {
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.ready_since = now;
            pcb.turns_in_quantum = 0;
        }
        self.set_state(pid, ProcessState::Ready);
    }

    fn wake(&mut self, now: Ts, pid: Pid) {
        let suspended = matches!(
            self.processes.get(&pid).map(|pcb| &pcb.state),
            Some(ProcessState::Suspended(_))
        );
        if suspended {
            self.mark_phase(pid);
            self.trace.push(TraceEvent::SwappedIn { pid });
        }
        let approved = self
            .processes
            .get_mut(&pid)
            .and_then(|pcb| pcb.approved.take());
        if let Some(approved) = approved {
            self.set_state(pid, ProcessState::Blocked(BlockReason::Tool));
            return self.run_approved(now, pid, approved);
        }
        if self.acts(pid) {
            return self.end_action(now, pid);
        }
        self.make_ready(now, pid);
    }

    fn finish(&mut self, now: Ts, pid: Pid, result: String) {
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.result = Some(result);
        }
        self.terminate(now, pid, ProcessState::Done);
    }

    fn fail(&mut self, now: Ts, pid: Pid, reason: FailReason) {
        self.terminate(now, pid, ProcessState::Failed(reason));
    }

    fn terminate(&mut self, now: Ts, pid: Pid, state: ProcessState) {
        let ok = state == ProcessState::Done;
        let deadline = self.unneeded_deadline(pid);
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        if pcb.state.is_final() {
            return;
        }
        let result = match &state {
            ProcessState::Failed(reason) => processes::failure_text(*reason),
            _ => pcb.result.clone().unwrap_or_default(),
        };
        let timers = [
            pcb.suspend_timer.take(),
            pcb.acquire_timer.take(),
            pcb.wait_timer.take(),
            pcb.approval.take().and_then(|approval| approval.timer),
            pcb.operator_timer.take(),
            deadline,
        ];
        pcb.pending_quick.clear();
        pcb.blocking = None;
        pcb.approved = None;
        for timer in timers.into_iter().flatten() {
            self.cancel_timer(timer);
        }
        self.set_state(pid, state);
        self.ended.push(pid);
        self.close_descriptors(now, pid);
        self.drop_locks(now, pid);
        let code = self.processes.get(&pid).map_or(0, |pcb| pcb.code);
        let events = self.table.exit(pid, ok, code, result);
        match self.item_of(pid) {
            Some(item) => self.item_ended(now, pid, item, events),
            None => self.process_events(now, events),
        }
        self.recheck_pipes(now);
    }
}
