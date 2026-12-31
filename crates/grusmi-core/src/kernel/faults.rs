use grusmi_abi::{
    CoreId, CpuError, Dur, FailReason, Pid, ProcessState, RunPhase, TraceEvent, Ts, TurnId,
};

use super::processes::failure_text;
use super::{Kernel, TimerPurpose};
use crate::config::RetrySettings;
use crate::pcb::Misfit;

fn backoff(settings: RetrySettings, attempt: u32) -> Dur {
    let factor = 1_u64 << attempt.saturating_sub(1).min(20);
    Dur(settings.base.0.saturating_mul(factor).min(settings.cap.0))
}

impl Kernel {
    pub(super) fn on_turn_failed(&mut self, now: Ts, pid: Pid, turn: TurnId, error: CpuError) {
        let Some(core) = self.take_turn(pid, turn) else {
            return;
        };
        self.trace.push(TraceEvent::TurnEnded {
            pid,
            turn,
            core: core.clone(),
            usage: None,
            cost: 0.0,
        });
        match error {
            CpuError::Permanent { reason } => {
                let cause = failure_text(FailReason::Permanent);
                if let Some(pcb) = self.processes.get_mut(&pid) {
                    pcb.misfit = Some(Misfit::said_by_the_provider(format!("{cause}: {reason}")));
                }
                self.fail(now, pid, FailReason::Permanent);
            }
            CpuError::ImageLost { reason } => {
                if let Some(pcb) = self.processes.get_mut(&pid) {
                    pcb.misfit = Some(Misfit::said_by_the_kernel(reason));
                }
                self.fail(now, pid, FailReason::Permanent);
            }
            CpuError::PromptTooLong { .. } => self.try_another_core(now, pid, core, None),
            CpuError::Unavailable => {
                self.mark_core(&core, false);
                self.retry(now, pid, None);
            }
            CpuError::Transient { retry_after } => self.retry(now, pid, retry_after),
        }
    }

    pub(super) fn try_another_core(
        &mut self,
        now: Ts,
        pid: Pid,
        core: CoreId,
        counted: Option<u64>,
    ) {
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.refused_by.insert(core, counted);
        }
        self.make_ready(now, pid);
    }

    fn retry(&mut self, now: Ts, pid: Pid, retry_after: Option<Dur>) {
        let settings = self.config.retry;
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        pcb.retries += 1;
        let attempt = pcb.retries;
        if attempt > settings.max_retries {
            self.fail(now, pid, FailReason::RetriesExhausted);
            return;
        }
        let delay = retry_after.unwrap_or_else(|| backoff(settings, attempt));
        pcb.not_before = now.plus(delay);
        self.trace.push(TraceEvent::Retried { pid, attempt });
        self.make_ready(now, pid);
        self.set_timer(now.plus(delay), TimerPurpose::Eligible);
    }

    pub(super) fn on_core_status(&mut self, now: Ts, core: CoreId, online: bool) {
        if !self.cores.contains_key(&core) {
            return;
        }
        self.mark_core(&core, online);
        if online {
            return;
        }
        let calling: Vec<(Pid, TurnId)> = self
            .processes
            .values()
            .filter_map(|pcb| match &pcb.state {
                ProcessState::Running(RunPhase::Calling { core: current }) if *current == core => {
                    pcb.turn.map(|turn| (pcb.id, turn))
                }
                _ => None,
            })
            .collect();
        for (pid, turn) in calling {
            self.on_turn_failed(now, pid, turn, CpuError::Transient { retry_after: None });
        }
    }

    fn mark_core(&mut self, core: &CoreId, online: bool) {
        let Some(slot) = self.cores.get_mut(core) else {
            return;
        };
        if slot.online == online {
            return;
        }
        slot.online = online;
        self.trace.push(TraceEvent::CoreChanged {
            core: core.clone(),
            online,
        });
    }
}
