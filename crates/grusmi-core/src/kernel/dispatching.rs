use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::{
    BlockCause, CacheHint, CacheKind, CoreId, CpuRequest, FailReason, Feature, JobId, Message,
    Output, OutputSchema, Pid, Prefer, ProcessState, RunPhase, STRUCTURED_OUTPUT, SYS_EXIT,
    TraceEvent, Ts, TurnId,
};

use super::Kernel;
use super::turns::{BUDGET_WARNING, BUDGET_WARNING_BY_FORMAT};
use crate::ending::Closing;
use crate::policy::{CoreCandidate, DispatchView, PlacementView, ReadyProcess};
use crate::refusal::Target;

const GENERATE: &str = "generate";

impl Kernel {
    pub(super) fn schedule(&mut self, now: Ts) {
        for index in 0..self.domains.len() {
            self.schedule_domain(now, index);
        }
    }

    fn schedule_domain(&mut self, now: Ts, index: usize) {
        let mut skipped = BTreeSet::new();
        loop {
            if !self.domain_has_free_core(index) {
                return;
            }
            let ready = self.eligible_ready(now, index, &skipped);
            if ready.is_empty() {
                return;
            }
            let view = DispatchView {
                now,
                domain: self.domains[index].id.clone(),
                ready,
                running: self.running_per_job(),
            };
            let Some(pid) = self.domains[index].dispatch.pick(&view) else {
                return;
            };
            assert!(
                view.ready.iter().any(|entry| entry.pid == pid),
                "dispatch policy picked an process that is not eligible"
            );
            self.reclaim(pid);
            let chars = self.request_chars(pid);
            let candidates = self.core_candidates(pid, chars);
            if candidates.is_empty() {
                if !self.permits_somewhere(pid) {
                    self.fail_without_core(now, pid, FailReason::NoPermittedCore);
                } else if self.fits_somewhere(pid, chars) {
                    skipped.insert(pid);
                } else {
                    self.fail_without_room(now, pid, chars);
                }
                continue;
            }
            let (last_core, last_turn_end, prefer) = self
                .processes
                .get(&pid)
                .map(|pcb| (pcb.last_core.clone(), pcb.last_turn_end, pcb.prefer))
                .unwrap_or((None, None, Prefer::Cheap));
            let placement = PlacementView {
                now,
                pid,
                last_core,
                last_turn_end,
                prefer,
                candidates,
            };
            let core = self.domains[index]
                .placement
                .place(&placement)
                .expect("placement policy returned no core despite candidates");
            assert!(
                placement
                    .candidates
                    .iter()
                    .any(|candidate| candidate.core == core),
                "placement policy chose a core that is not a candidate"
            );
            self.start_turn(now, pid, core);
        }
    }

    pub(super) fn fail_without_core(&mut self, now: Ts, pid: Pid, reason: FailReason) {
        self.trace.push(TraceEvent::LeakBlocked {
            pid,
            tool: GENERATE.to_owned(),
            sources: Vec::new(),
        });
        self.block(pid, GENERATE, Target::plain(""), BlockCause::Leak);
        self.fail(now, pid, reason);
    }

    fn eligible_ready(&self, now: Ts, index: usize, skipped: &BTreeSet<Pid>) -> Vec<ReadyProcess> {
        let mut ready: Vec<ReadyProcess> = self
            .processes
            .values()
            .filter(|pcb| {
                pcb.domain == Some(index)
                    && pcb.state == ProcessState::Ready
                    && pcb.not_before <= now
                    && !skipped.contains(&pcb.id)
            })
            .map(|pcb| ReadyProcess {
                pid: pcb.id,
                job: pcb.job,
                ready_since: pcb.ready_since,
                last_core: pcb.last_core.clone(),
            })
            .collect();
        ready.sort_by(|a, b| a.ready_since.cmp(&b.ready_since).then(a.pid.cmp(&b.pid)));
        ready
    }

    fn running_per_job(&self) -> BTreeMap<JobId, u32> {
        let mut running = BTreeMap::new();
        for pcb in self.processes.values() {
            if matches!(pcb.state, ProcessState::Running(_)) {
                *running.entry(pcb.job).or_insert(0) += 1;
            }
        }
        running
    }

    pub(super) fn domain_has_free_core(&self, index: usize) -> bool {
        self.domains[index]
            .cores
            .iter()
            .any(|core| self.core_has_free_slot(core))
    }

    fn core_candidates(&self, pid: Pid, chars: u64) -> Vec<CoreCandidate> {
        self.preferred_slots(pid, chars)
            .into_iter()
            .filter(|slot| self.core_has_free_slot(&slot.spec.id))
            .map(|slot| CoreCandidate {
                core: slot.spec.id.clone(),
                input_cost: slot.spec.cost.input,
                free_slots: slot.spec.concurrency - slot.in_flight,
                size: slot.spec.size,
                cache_ttl: slot.spec.cache.ttl(),
            })
            .collect()
    }

    pub(super) fn start_turn(&mut self, now: Ts, pid: Pid, core: CoreId) {
        if !self.watch_turn(now, pid) {
            return;
        }
        self.arm_deadline(now, pid);
        let turn = TurnId(self.next_turn);
        self.next_turn += 1;
        if self.table.take_warning(pid)
            && let Some(pcb) = self.processes.get_mut(&pid)
        {
            pcb.say(
                Message::user(BUDGET_WARNING),
                BUDGET_WARNING_BY_FORMAT.to_owned(),
            );
        }
        if let Some(warning) = self.take_stall_warning(pid)
            && let Some(pcb) = self.processes.get_mut(&pid)
        {
            pcb.say(Message::user(warning.by_call), warning.by_format);
        }
        if let Some(notice) = self.take_limit_notice(pid)
            && let Some(pcb) = self.processes.get_mut(&pid)
        {
            pcb.messages.push(Message::user(notice));
        }
        let request = self.build_request(pid, &core);
        if let Some(slot) = self.cores.get_mut(&core) {
            slot.in_flight += 1;
        }
        if let Some(from) = self.migration_source(pid, &core) {
            self.trace.push(TraceEvent::Migrated {
                pid,
                from,
                to: core.clone(),
            });
        }
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.turn = Some(turn);
            pcb.last_core = Some(core.clone());
            pcb.last_turn_end = None;
        }
        self.set_state(
            pid,
            ProcessState::Running(RunPhase::Calling { core: core.clone() }),
        );
        self.trace.push(TraceEvent::TurnStarted {
            pid,
            turn,
            core: core.clone(),
        });
        self.outputs.push(Output::InvokeCpu {
            pid,
            turn,
            core,
            request,
        });
    }

    pub fn turn_request(&self, pid: Pid, turn: TurnId) -> Option<CpuRequest> {
        let pcb = self.processes.get(&pid)?;
        let ProcessState::Running(RunPhase::Calling { core }) = &pcb.state else {
            return None;
        };
        (pcb.turn == Some(turn)).then(|| self.build_request(pid, core))
    }

    fn build_request(&self, pid: Pid, core: &CoreId) -> CpuRequest {
        let output = self.output_for(pid, core);
        let (closing, tools) = match &output {
            Some(_) => (Closing::Format, Vec::new()),
            None => (Closing::Call, self.tools_for(pid)),
        };
        let messages = self
            .processes
            .get(&pid)
            .map(|pcb| pcb.view(closing))
            .unwrap_or_default();
        CpuRequest {
            cache_hints: self.cache_hints(pid, core, messages.len()),
            messages,
            tools: tools.into_iter().map(Cow::into_owned).collect(),
            max_tokens: self.output_limit(core),
            temperature: None,
            seed: None,
            output,
        }
    }

    fn cache_hints(&self, pid: Pid, core: &CoreId, messages: usize) -> Vec<CacheHint> {
        let is_explicit = self
            .cores
            .get(core)
            .is_some_and(|slot| matches!(slot.spec.cache, CacheKind::Explicit { .. }));
        if !is_explicit || !self.is_agent(pid) {
            return Vec::new();
        }
        let last = messages.checked_sub(1);
        last.map(|message_index| CacheHint { message_index })
            .into_iter()
            .collect()
    }

    fn output_for(&self, pid: Pid, core: &CoreId) -> Option<OutputSchema> {
        let supported = self
            .cores
            .get(core)?
            .spec
            .supports(&[Feature::new(STRUCTURED_OUTPUT)]);
        let schema = self.processes.get(&pid)?.contract.schema();
        (supported && self.only_closes(pid)).then(|| OutputSchema::ending(schema))
    }

    pub(super) fn closing_for(&self, pid: Pid, core: &CoreId) -> Closing {
        match self.output_for(pid, core) {
            Some(_) => Closing::Format,
            None => Closing::Call,
        }
    }

    fn only_closes(&self, pid: Pid) -> bool {
        let tools = self.tools_for(pid);
        self.thinks(pid) && tools.iter().all(|tool| tool.name == SYS_EXIT)
    }

    fn migration_source(&self, pid: Pid, core: &CoreId) -> Option<CoreId> {
        let pcb = self.processes.get(&pid)?;
        let from = pcb.last_core.as_ref().filter(|last| *last != core)?;
        let slot = self.cores.get(from)?;
        (slot.spec.max_confidentiality < self.level_for_a_core(pid)).then(|| from.clone())
    }
}
