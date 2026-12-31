use grusmi_abi::{Budget, Feature, JobId, JobSpec, Pid, TraceEvent, Ts};

use super::Kernel;
use super::flow::{Flow, Refusal};
use super::instructions::Execution;
use crate::policy::{AdmissionView, DomainCandidate, QueuedJob};

impl Kernel {
    pub(super) fn on_job(&mut self, now: Ts, job: JobId, job_spec: JobSpec) {
        self.job_specs.insert(job, job_spec);
        self.queue.push(QueuedJob { job, arrived: now });
        self.trace.push(TraceEvent::JobQueued { job });
    }

    pub(super) fn fill_slots(&mut self, now: Ts) {
        loop {
            let free = self.free_slots();
            if free == 0 {
                return;
            }
            if let Some(pid) = self.wakeups.pop_front() {
                if self
                    .processes
                    .get(&pid)
                    .is_some_and(|pcb| !pcb.state.is_final())
                {
                    self.wake(now, pid);
                }
                continue;
            }
            if let Some(pid) = self.births.pop_front() {
                if self
                    .processes
                    .get(&pid)
                    .is_some_and(|pcb| !pcb.state.is_final())
                {
                    self.make_ready(now, pid);
                }
                continue;
            }
            if self.queue.is_empty() || !self.has_room_for_a_new_job() {
                return;
            }
            let view = AdmissionView {
                now,
                queue: self.queue.clone(),
                free_slots: free,
            };
            let chosen = self.admission.admit(&view);
            let Some(&job) = chosen.first() else {
                return;
            };
            assert!(
                chosen.len() <= free,
                "admission policy admitted more jobs than free slots"
            );
            let position = self
                .queue
                .iter()
                .position(|queued| queued.job == job)
                .expect("admission policy chose a job that is not queued");
            self.queue.remove(position);
            self.admit(now, job);
        }
    }

    fn granted_budget(&self, job_spec: &JobSpec) -> Budget {
        let ceiling = self.config.budget;
        let wanted = job_spec.budget.unwrap_or(ceiling);
        let hard_tokens = wanted.hard_tokens.min(ceiling.hard_tokens);
        Budget {
            soft_tokens: wanted.soft_tokens.min(ceiling.soft_tokens).min(hard_tokens),
            hard_tokens,
        }
    }

    fn admit(&mut self, now: Ts, job: JobId) {
        let job_spec = self
            .job_specs
            .remove(&job)
            .expect("queued jobs keep their spec");
        let pid = Pid(self.next_process);
        self.next_process += 1;
        self.trace.push(TraceEvent::Admitted { job, pid });
        let execution = match self.prepare(&job_spec) {
            Ok(execution) => execution,
            Err(reason) => return self.refuse_job(job, pid, reason),
        };
        let mut flow = Flow::new(&job_spec, execution, pid);
        for note in &mut flow.notes {
            self.seal_note(note);
        }
        let finished = flow.execution.advance();
        self.flows.insert(job, flow);
        self.report_progress(job);
        if let Some(result) = finished {
            return self.finish_program(job, pid, result.is_ok());
        }
        let limit = self.job_limit(&job_spec);
        let budget = self.granted_budget(&job_spec);
        self.table.admit(job, pid, limit, budget);
        if self.load_instruction(now, job, pid) {
            self.make_ready(now, pid);
        }
        self.start_batch(now, job);
    }

    fn prepare(&self, job_spec: &JobSpec) -> Result<Execution, String> {
        if let Some(reason) = self.denied(job_spec) {
            return Err(reason);
        }
        let limit = self.job_limit(job_spec) as usize;
        let execution = Execution::new(job_spec, limit)?;
        match self.unrunnable(job_spec) {
            Some(reason) => Err(reason),
            None => Ok(execution),
        }
    }

    fn refuse_job(&mut self, job: JobId, pid: Pid, reason: String) {
        self.trace.push(TraceEvent::ProgramFinished {
            job,
            ok: false,
            output: reason.clone(),
            blocked: Vec::new(),
        });
        self.trace_end(job, pid, false);
        self.refusals.insert(job, Refusal { pid, reason });
    }

    pub(super) fn job_limit(&self, job_spec: &JobSpec) -> u32 {
        job_spec
            .max_processes
            .map_or(self.config.max_processes, |wanted| {
                wanted.min(self.config.max_processes)
            })
            .max(1)
    }

    pub(super) fn domain_candidates(&self, requires: &[Feature]) -> Vec<DomainCandidate> {
        self.domains
            .iter()
            .filter_map(|domain| {
                domain
                    .cores
                    .iter()
                    .filter_map(|id| self.cores.get(id))
                    .filter(|slot| slot.spec.supports(requires))
                    .map(|slot| slot.spec.cost.input)
                    .reduce(f64::min)
                    .map(|cheapest| DomainCandidate {
                        domain: domain.id.clone(),
                        cheapest_input_cost: cheapest,
                    })
            })
            .collect()
    }
}
