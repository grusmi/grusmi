use grusmi_abi::{
    Action, BlockReason, Output, Pid, ProcessState, RunPhase, ToolCall, TraceEvent, Ts,
};

use super::{Kernel, TimerPurpose};
use crate::pcb::{Approval, Blocking, Interrupted};

pub(super) const NOT_REPEATED: &str = "error: EINTR: the call was interrupted by a restart and repeating it was not approved; it may already have taken effect";

impl Kernel {
    pub fn repeats(&self, tool: &str) -> bool {
        self.tools.get(tool).is_some_and(|info| !info.effects)
    }

    pub(super) fn requested_call(&self, pid: Pid, call_id: &str) -> Option<ToolCall> {
        self.processes
            .get(&pid)?
            .messages
            .iter()
            .rev()
            .flat_map(|message| message.tool_calls.iter())
            .find(|call| call.id == call_id)
            .cloned()
    }

    pub(super) fn on_tool_interrupted(
        &mut self,
        now: Ts,
        pid: Pid,
        call_id: &str,
        call_seq: u64,
        resolved: Option<String>,
    ) {
        let requested = self.requested_call(pid, call_id);
        let (Some(call), Some(pcb)) = (requested, self.processes.get_mut(&pid)) else {
            self.trace.push(TraceEvent::StaleIgnored { pid });
            return;
        };
        let interrupted = Interrupted {
            call,
            call_seq,
            resolved,
        };
        if pcb.pending_quick.remove(call_id) {
            pcb.interrupted.push_back(interrupted);
            return self.maybe_close_turn(now, pid);
        }
        let running = pcb.approval.is_none()
            && pcb
                .blocking
                .as_ref()
                .is_some_and(|blocking| blocking.call_id == call_id && !blocking.done);
        if !running {
            self.trace.push(TraceEvent::StaleIgnored { pid });
            return;
        }
        pcb.interrupted.push_back(interrupted);
        self.resolve_block(now, pid);
        self.maybe_close_turn(now, pid);
    }

    pub(super) fn ask_to_repeat(&mut self, now: Ts, pid: Pid) -> bool {
        let Some(Interrupted {
            call,
            call_seq,
            resolved,
        }) = self
            .processes
            .get_mut(&pid)
            .and_then(|pcb| pcb.interrupted.pop_front())
        else {
            return false;
        };
        let timer = self
            .config
            .operator_timeout
            .map(|after| self.set_timer(now.plus(after), TimerPurpose::Approval(pid)));
        let operation = self.operation_to_approve(pid, &call, resolved.as_deref());
        self.outputs.push(Output::AskApproval {
            pid,
            call_id: call.id.clone(),
            operation,
            rule: None,
            interrupted: true,
            confidentiality: self.label_of(pid),
        });
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return false;
        };
        pcb.blocking = Some(Blocking {
            call_id: call.id.clone(),
            reason: BlockReason::Approval,
            question: None,
            done: false,
            timeout_secs: 0,
        });
        pcb.approval = Some(Approval {
            call,
            resolved,
            timer,
            rule: None,
            otherwise: Action::Deny,
            repeats: Some(call_seq),
        });
        let state = match pcb.state {
            ProcessState::Suspended(_) => ProcessState::Suspended(BlockReason::Approval),
            ProcessState::Blocked(_) | ProcessState::Running(RunPhase::Resolving) => {
                ProcessState::Blocked(BlockReason::Approval)
            }
            _ => return true,
        };
        self.set_state(pid, state);
        true
    }
}
