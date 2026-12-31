use grusmi_abi::flows::{Mark, Source, Taint};
use grusmi_abi::{
    BlockReason, Confidentiality, ExternalEvent, FailReason, Output, Pid, ProcessState, RunPhase,
    TimerId, TraceEvent, Trust, Ts,
};

use super::{Kernel, TimerPurpose};
use crate::policy::BlockedView;

impl Kernel {
    pub(super) fn enter_block(&mut self, now: Ts, pid: Pid) {
        let Some((reason, question)) = self
            .processes
            .get(&pid)
            .and_then(|pcb| pcb.blocking.as_ref())
            .map(|blocking| (blocking.reason, blocking.question.clone()))
        else {
            return;
        };
        self.set_state(pid, ProcessState::Blocked(reason));
        if let Some(question) = question {
            self.outputs.push(Output::AskOperator { pid, question });
        }
        let view = BlockedView { now, pid, reason };
        let answered_outside = matches!(reason, BlockReason::Tool | BlockReason::Approval);
        if !answered_outside && let Some(after) = self.swapper.suspend_after(&view) {
            let timer = self.set_timer(now.plus(after), TimerPurpose::Suspend(pid));
            if let Some(pcb) = self.processes.get_mut(&pid) {
                pcb.suspend_timer = Some(timer);
            }
        }
    }

    pub(super) fn resolve_block(&mut self, now: Ts, pid: Pid) {
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        let is_mid_turn = pcb.state == ProcessState::Running(RunPhase::Resolving)
            || !pcb.pending_quick.is_empty();
        if is_mid_turn {
            if let Some(blocking) = pcb.blocking.as_mut() {
                blocking.done = true;
            }
            return;
        }
        match pcb.state {
            ProcessState::Blocked(_) | ProcessState::Suspended(_) => {
                pcb.blocking = None;
                let timer = pcb.suspend_timer.take();
                if let Some(timer) = timer {
                    self.cancel_timer(timer);
                }
                if !self.runs_approved(pid) && self.ask_to_repeat(now, pid) {
                    return;
                }
                self.resume(now, pid);
            }
            _ => {}
        }
    }

    pub(super) fn resume(&mut self, now: Ts, pid: Pid) {
        let keeps_its_slot = self.config.counts_blocked
            && matches!(self.process_state(pid), Some(ProcessState::Blocked(_)));
        if keeps_its_slot || self.acts(pid) {
            self.wake(now, pid);
        } else {
            self.leave_approval(pid);
            self.wakeups.push_back(pid);
        }
    }

    fn runs_approved(&self, pid: Pid) -> bool {
        self.processes
            .get(&pid)
            .is_some_and(|pcb| pcb.approved.is_some())
    }

    fn leave_approval(&mut self, pid: Pid) {
        if self.process_state(pid) == Some(ProcessState::Suspended(BlockReason::Approval)) {
            self.set_state(pid, ProcessState::Suspended(BlockReason::Resource));
        }
    }

    pub(super) fn on_external(&mut self, now: Ts, pid: Pid, event: ExternalEvent) {
        let ExternalEvent::OperatorReply {
            text,
            confidentiality,
        } = event;
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        let waiting = pcb
            .blocking
            .as_ref()
            .filter(|blocking| blocking.reason == BlockReason::Operator && !blocking.done)
            .map(|blocking| blocking.call_id.clone());
        let Some(call_id) = waiting else {
            self.trace.push(TraceEvent::StaleIgnored { pid });
            return;
        };
        let timer = pcb.operator_timer.take();
        self.answer_call(pid, &call_id, text);
        if let Some(timer) = timer {
            self.cancel_timer(timer);
        }
        let is_too_much =
            confidentiality == Confidentiality::Confidential && self.needs_public_reply(pid);
        if self.acts(pid) {
            self.vouch_for(pid);
        }
        let mark = Mark::new(confidentiality, Trust::Trusted);
        self.bring(pid, &Taint::of(Source::Operator, mark));
        if is_too_much {
            return self.fail_without_core(now, pid, FailReason::ReplyNotPermitted);
        }
        self.resolve_block(now, pid);
    }

    pub(super) fn on_timer(&mut self, now: Ts, timer: TimerId) {
        match self.timers.remove(&timer) {
            Some(TimerPurpose::Suspend(pid)) => self.suspend(pid),
            Some(TimerPurpose::Acquire(pid)) => self.acquire_timed_out(now, pid),
            Some(TimerPurpose::Wait(pid)) => self.wait_timed_out(now, pid),
            Some(TimerPurpose::Approval(pid)) => self.approval_expired(now, pid),
            Some(TimerPurpose::Operator(pid)) => self.operator_timed_out(now, pid),
            Some(TimerPurpose::Deadline(pid)) => self.deadline_passed(now, pid),
            Some(TimerPurpose::Eligible) | None => {}
        }
    }

    fn suspend(&mut self, pid: Pid) {
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        pcb.suspend_timer = None;
        let ProcessState::Blocked(reason) = pcb.state.clone() else {
            return;
        };
        self.set_state(pid, ProcessState::Suspended(reason));
        self.trace.push(TraceEvent::SwappedOut { pid });
    }
}
