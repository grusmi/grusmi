use grusmi_abi::{
    Confidentiality, Output, Pid, ProcessState, Role, RunPhase, SYS_REQUEST_HUMAN, SYS_TELL,
    ToolCall, TraceEvent, Ts,
};
use serde_json::Value;

use super::Kernel;
use crate::pcb::Act;

const ERROR_PREFIX: &str = "error: ";
const UNFINISHED: &str = "the action did not finish";

impl Kernel {
    pub(super) fn acts(&self, pid: Pid) -> bool {
        self.act(pid).is_some()
    }

    fn act(&self, pid: Pid) -> Option<&Act> {
        self.processes.get(&pid)?.act.as_ref()
    }

    pub(super) fn lists_a_folder(&self, pid: Pid) -> bool {
        self.act(pid)
            .and_then(|act| self.tools.get(&act.call.name))
            .is_some_and(|tool| tool.lists_a_folder)
    }

    pub(super) fn keep_outcome(&mut self, pid: Pid, text: String) {
        if let Some(act) = self
            .processes
            .get_mut(&pid)
            .and_then(|pcb| pcb.act.as_mut())
        {
            act.outcome = Some(text);
        }
    }

    pub(super) fn run_ready_actions(&mut self, now: Ts) -> bool {
        let mut ran = false;
        while let Some(pid) = self.next_ready_action() {
            ran = true;
            self.start_action(now, pid);
        }
        ran
    }

    fn next_ready_action(&self) -> Option<Pid> {
        self.processes
            .values()
            .find(|pcb| pcb.act.is_some() && pcb.state == ProcessState::Ready)
            .map(|pcb| pcb.id)
    }

    fn start_action(&mut self, now: Ts, pid: Pid) {
        let Some((job, call)) = self
            .processes
            .get(&pid)
            .and_then(|pcb| Some((pcb.job, pcb.act.as_ref()?.call.clone())))
        else {
            return;
        };
        self.table.account_call(job);
        self.set_state(pid, ProcessState::Running(RunPhase::Resolving));
        if self.scopes(pid, &call.name).is_none() {
            self.deny_grant(pid, &call, None);
        } else {
            match call.name.as_str() {
                SYS_TELL => self.tell_operator(pid, &call),
                SYS_REQUEST_HUMAN => self.request_operator(now, pid, call),
                _ if self.needs_its_real_path(pid, &call) => self.ask_real_path(pid, call),
                _ => self.run_tool(now, pid, call, None, None),
            }
        }
        self.maybe_close_turn(now, pid);
    }

    fn needs_its_real_path(&self, pid: Pid, call: &ToolCall) -> bool {
        let names_a_path = call.arguments.get("path").is_some_and(Value::is_string);
        let admitted = || {
            let scopes = self.scopes(pid, &call.name)?;
            self.judged(pid, call, &scopes, None).ok()
        };
        names_a_path && admitted().is_some()
    }

    fn ask_real_path(&mut self, pid: Pid, call: ToolCall) {
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.pending_quick.insert(call.id.clone());
            if let Some(act) = pcb.act.as_mut() {
                act.resolving = true;
            }
        }
        self.outputs.push(Output::ResolveAction {
            pid,
            call_id: call.id,
            tool: call.name,
            arguments: call.arguments,
        });
    }

    pub(super) fn on_action_resolved(
        &mut self,
        now: Ts,
        pid: Pid,
        call_id: &str,
        resolved: Option<&str>,
        unresolved: Option<&str>,
    ) {
        let awaited = self.processes.get_mut(&pid).and_then(|pcb| {
            let act = pcb
                .act
                .as_mut()
                .filter(|act| act.resolving && act.call.id == call_id)?;
            if !pcb.pending_quick.remove(call_id) {
                return None;
            }
            act.resolving = false;
            Some(act.call.clone())
        });
        let Some(call) = awaited else {
            self.trace.push(TraceEvent::StaleIgnored { pid });
            return;
        };
        self.run_tool(now, pid, call, resolved, unresolved);
        self.maybe_close_turn(now, pid);
    }

    fn tell_operator(&mut self, pid: Pid, call: &ToolCall) {
        let confidential = self.label_of(pid) == Confidentiality::Confidential;
        let Some((job, line)) = self
            .processes
            .get(&pid)
            .and_then(|pcb| Some((pcb.job, pcb.act.as_ref()?.line)))
        else {
            return;
        };
        let text = call
            .arguments
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.trace.push(TraceEvent::OperatorTold {
            job,
            line,
            pid: Some(pid),
            text,
            confidential,
        });
        self.keep_outcome(pid, String::new());
    }

    pub(super) fn end_action(&mut self, now: Ts, pid: Pid) {
        let outcome = self
            .processes
            .get_mut(&pid)
            .and_then(|pcb| pcb.act.as_mut()?.outcome.take());
        match outcome {
            Some(result) => self.finish_instruction(now, pid, 0, result),
            None => {
                let reason = self.last_answer(pid);
                self.finish_instruction(now, pid, 1, reason);
            }
        }
    }

    fn last_answer(&self, pid: Pid) -> String {
        let answer = self.processes.get(&pid).and_then(|pcb| {
            pcb.messages
                .iter()
                .rev()
                .find(|message| message.role == Role::Tool)
                .and_then(|message| message.text.as_deref())
        });
        answer.map_or_else(
            || UNFINISHED.to_owned(),
            |text| text.strip_prefix(ERROR_PREFIX).unwrap_or(text).to_owned(),
        )
    }
}
