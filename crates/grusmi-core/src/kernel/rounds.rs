use grusmi_abi::{FailReason, Item, JobId, Pid, TraceEvent, Ts};

use super::Kernel;
use super::processes::failure_text;
use crate::process::Event;

impl Kernel {
    pub fn item_of(&self, pid: Pid) -> Option<Item> {
        let job = self.processes.get(&pid)?.job;
        self.flows.get(&job)?.execution.item(pid)
    }

    pub(super) fn report_progress(&mut self, job: JobId) {
        let Some(flow) = self.flows.get_mut(&job) else {
            return;
        };
        for progress in flow.execution.take_progress() {
            self.trace.push(TraceEvent::LoopAdvanced {
                job,
                line: progress.line,
                text: progress.text,
                done: progress.done,
                total: progress.total,
            });
        }
    }

    pub(super) fn item_ended(&mut self, now: Ts, pid: Pid, item: Item, mut events: Vec<Event>) {
        events.retain(|event| !matches!(event, Event::JobEnded(_)));
        self.process_events(now, events);
        let Some(job) = self.processes.get(&pid).map(|pcb| pcb.job) else {
            return;
        };
        let aborted = self.aborted(job);
        if aborted != Some(FailReason::Killed) {
            self.inherit_blocks(pid);
        }
        let Some(mut completion) = self.end_step(now, job, pid) else {
            return;
        };
        let failed = completion.result.is_err();
        if let Some(reason) = aborted
            && !failed
        {
            completion.result = Err(failure_text(reason));
        }
        let blocked = match aborted {
            Some(FailReason::Killed) => Vec::new(),
            _ if failed => self.silent_blocks(pid),
            _ => Vec::new(),
        };
        let confidential = failed && self.fails_with_secrets(pid);
        let Some(flow) = self.flows.get_mut(&job) else {
            return;
        };
        let leader = flow.leader;
        let finished = flow
            .execution
            .end_item(item, completion, blocked, confidential);
        self.report_progress(job);
        match finished {
            Some(result) => {
                self.cancel_the_rest(now, job);
                self.finish_program(job, leader, result.is_ok());
            }
            None => self.start_batch(now, job),
        }
    }

    fn cancel_the_rest(&mut self, now: Ts, job: JobId) {
        let alive: Vec<Pid> = self
            .processes
            .values()
            .filter(|pcb| pcb.job == job && !pcb.state.is_final())
            .map(|pcb| pcb.id)
            .collect();
        for pid in alive {
            self.kill_process(now, pid, FailReason::Killed);
            self.end_step(now, job, pid);
        }
    }
}
