use grusmi_abi::{FailReason, JobId, Pid, TraceEvent, Ts};

use super::Kernel;

impl Kernel {
    pub(super) fn on_kill(&mut self, now: Ts, job: JobId) {
        if let Some(position) = self.queue.iter().position(|queued| queued.job == job) {
            self.queue.remove(position);
            self.job_specs.remove(&job);
            self.trace.push(TraceEvent::JobCancelled { job });
            return;
        }
        self.mark_killed(job);
        if let Some(root) = self.table.root(job) {
            self.kill_process(now, root, FailReason::Killed);
        }
        let rest: Vec<Pid> = self
            .processes
            .values()
            .filter(|pcb| pcb.job == job && !pcb.state.is_final())
            .map(|pcb| pcb.id)
            .collect();
        for pid in rest {
            self.kill_process(now, pid, FailReason::Killed);
        }
    }
}
