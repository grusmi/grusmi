use grusmi_abi::{
    Action, BlockCause, BlockReason, Confidentiality, Dur, Message, Mode, Operation, Output, Pid,
    ProcessState, SYS_ACQUIRE, SYS_CLONE, ToolCall, TraceEvent, Ts,
};
use serde_json::Value;

use super::addresses::{NO_MESSAGES_LEFT, for_the_driver};
use super::clearance::Denial;
use super::interrupted::NOT_REPEATED;
use super::{Kernel, TimerPurpose};
use crate::pcb::{Approval, Blocking, Pcb};
use crate::refusal::Target;

const UNANSWERED: &str = "error: ETIMEDOUT: the operator did not answer in time";
const NO_QUESTION: &str = "error: EINVAL: a question needs some text";

pub(super) struct Ask {
    operation: Operation,
    rule: Option<String>,
    timeout: Dur,
    otherwise: Action,
}

pub(super) enum Verdict {
    Allow,
    Deny(String),
    Ask(Ask),
}

fn text<'a>(arguments: &'a Value, key: &str) -> &'a str {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn operation_of(call: &ToolCall, resolved: Option<&str>) -> Operation {
    let arguments = &call.arguments;
    match call.name.as_str() {
        SYS_CLONE => Operation::cloning(text(arguments, "mode")),
        SYS_ACQUIRE => Operation::acquire(text(arguments, "name")),
        name => match (
            arguments.get("path").and_then(Value::as_str),
            arguments.get("url").and_then(Value::as_str),
        ) {
            (None, Some(url)) => Operation::fetching(name, url),
            (Some(_), _) if resolved.is_some() => Operation::tool(name, resolved),
            (path, _) => Operation::tool(name, path),
        },
    }
}

fn denial(rule: Option<&str>, profile: &str) -> String {
    match rule {
        Some(rule) => format!("error: EACCES: denied by policy rule `{rule}`"),
        None => format!("error: EACCES: denied by the default of policy profile `{profile}`"),
    }
}

impl Kernel {
    pub(super) fn shown_operation(
        &self,
        pid: Pid,
        call: &ToolCall,
        resolved: Option<&str>,
    ) -> Operation {
        let operation = operation_of(call, resolved);
        let path = operation
            .path
            .as_ref()
            .map(|_| self.target_of(pid, call, resolved).shown)
            .filter(|target| !target.is_empty());
        let readable = self.label_of(pid) == Confidentiality::Public;
        let resource = operation
            .resource
            .filter(|name| readable || self.names_a_lock(name));
        Operation {
            path,
            resource,
            ..operation
        }
    }

    pub(super) fn operation_to_approve(
        &self,
        pid: Pid,
        call: &ToolCall,
        resolved: Option<&str>,
    ) -> Operation {
        Operation {
            message: self.told_sending(pid, call),
            ..self.shown_operation(pid, call, resolved)
        }
    }

    pub(super) fn police(&mut self, pid: Pid, call: &ToolCall) -> Verdict {
        self.police_at(pid, call, None)
    }

    pub(super) fn police_at(
        &mut self,
        pid: Pid,
        call: &ToolCall,
        resolved: Option<&str>,
    ) -> Verdict {
        let Some(policy) = self
            .processes
            .get(&pid)
            .and_then(|pcb| self.flows.get(&pcb.job))
            .map(|flow| &flow.policy)
        else {
            return Verdict::Allow;
        };
        let operation = operation_of(call, resolved);
        let decision = policy.decide(&operation);
        let (mode, profile) = (policy.mode, policy.profile.clone());
        if decision.action == Action::Allow {
            return Verdict::Allow;
        }
        let shown = self.shown_operation(pid, call, resolved);
        if mode == Mode::Complain {
            self.trace.push(TraceEvent::PolicyWouldBlock {
                pid,
                operation: shown,
                rule: decision.rule,
                action: decision.action,
            });
            return Verdict::Allow;
        }
        self.trace.push(TraceEvent::PolicyDecided {
            pid,
            operation: shown,
            rule: decision.rule.clone(),
            action: decision.action,
            confidentiality: self.label_of(pid),
        });
        match (decision.action, decision.timeout) {
            (Action::Ask, Some(timeout)) => Verdict::Ask(Ask {
                operation: self.operation_to_approve(pid, call, resolved),
                rule: decision.rule,
                timeout,
                otherwise: decision.otherwise,
            }),
            _ => Verdict::Deny(denial(decision.rule.as_deref(), &profile)),
        }
    }

    pub(super) fn refuse(&mut self, pid: Pid, call: &ToolCall) -> bool {
        match self.police(pid, call) {
            Verdict::Allow => false,
            Verdict::Deny(text) => {
                self.block_operation(pid, call);
                self.reply(pid, call.id.clone(), text);
                true
            }
            Verdict::Ask(ask) => {
                let text = denial(ask.rule.as_deref(), "");
                self.block_operation(pid, call);
                self.reply(pid, call.id.clone(), text);
                true
            }
        }
    }

    fn block_operation(&mut self, pid: Pid, call: &ToolCall) {
        let shown = self.shown_operation(pid, call, None);
        let target = Target {
            shown: shown.target().to_owned(),
            subject: operation_of(call, None).target().to_owned(),
        };
        self.block(pid, &shown.op, target, BlockCause::Policy);
    }

    pub(super) fn ask_approval(
        &mut self,
        now: Ts,
        pid: Pid,
        call: ToolCall,
        resolved: Option<String>,
        ask: Ask,
    ) {
        if self
            .processes
            .get(&pid)
            .is_none_or(|pcb| pcb.blocking.is_some())
        {
            self.defer_call(pid, &call, resolved.as_deref());
            return self.put_off(pid, call.id);
        }
        let timer = self.set_timer(now.plus(ask.timeout), TimerPurpose::Approval(pid));
        self.outputs.push(Output::AskApproval {
            pid,
            call_id: call.id.clone(),
            operation: ask.operation,
            rule: ask.rule.clone(),
            interrupted: false,
            confidentiality: self.label_of(pid),
        });
        if let Some(pcb) = self.processes.get_mut(&pid) {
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
                timer: Some(timer),
                rule: ask.rule,
                otherwise: ask.otherwise,
                repeats: None,
            });
        }
    }

    pub(super) fn on_approval(&mut self, now: Ts, pid: Pid, call_id: &str, allow: bool) {
        let pending = self
            .processes
            .get_mut(&pid)
            .and_then(|pcb| pcb.approval.take_if(|approval| approval.call.id == call_id));
        let Some(pending) = pending else {
            self.trace.push(TraceEvent::StaleIgnored { pid });
            return;
        };
        if let Some(timer) = pending.timer {
            self.cancel_timer(timer);
        }
        self.settle_approval(now, pid, pending, allow);
    }

    pub(super) fn approval_expired(&mut self, now: Ts, pid: Pid) {
        let Some(pending) = self
            .processes
            .get_mut(&pid)
            .and_then(|pcb| pcb.approval.take())
        else {
            return;
        };
        let allow = pending.otherwise == Action::Allow;
        self.trace.push(TraceEvent::ApprovalExpired {
            pid,
            call_id: pending.call.id.clone(),
            allow,
        });
        self.settle_approval(now, pid, pending, allow);
    }

    fn settle_approval(&mut self, now: Ts, pid: Pid, pending: Approval, allow: bool) {
        if !allow {
            let resolved = pending.resolved.as_deref();
            self.block_call(pid, &pending.call, resolved, BlockCause::Policy);
            let text = match pending.repeats {
                Some(_) => NOT_REPEATED.to_owned(),
                None => {
                    let rule = pending.rule.unwrap_or_default();
                    format!("error: EACCES: policy rule `{rule}` was not approved")
                }
            };
            self.reply(pid, pending.call.id, text);
            return self.resolve_block(now, pid);
        }
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        if matches!(pcb.state, ProcessState::Suspended(_)) {
            pcb.approved = Some(pending);
            return self.resolve_block(now, pid);
        }
        self.run_approved(now, pid, pending);
    }

    pub(super) fn run_approved(&mut self, now: Ts, pid: Pid, pending: Approval) {
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        pcb.blocking = Some(Blocking {
            call_id: pending.call.id.clone(),
            reason: BlockReason::Tool,
            question: None,
            done: false,
            timeout_secs: 0,
        });
        if self.processes.get(&pid).map(|pcb| pcb.state.clone())
            == Some(ProcessState::Blocked(BlockReason::Approval))
        {
            self.set_state(pid, ProcessState::Blocked(BlockReason::Tool));
        }
        let Some(scope) = self.scopes(pid, &pending.call.name) else {
            self.deny_grant(pid, &pending.call, pending.resolved.as_deref());
            return self.resolve_block(now, pid);
        };
        let resolved = pending.resolved.as_deref();
        match self.judged(pid, &pending.call, &scope, resolved) {
            Ok(()) => {}
            Err(Denial::Leak(sources)) => {
                self.deny_leak(pid, &pending.call, resolved, sources);
                return self.resolve_block(now, pid);
            }
            Err(Denial::Scope(at)) => {
                let target = self.target_of(pid, &pending.call, at.as_deref());
                self.deny_scope(pid, pending.call, target);
                return self.resolve_block(now, pid);
            }
        }
        if pending.repeats.is_none() {
            if self.has_sent_its_messages(pid, &pending.call.name) {
                self.reply(pid, pending.call.id, NO_MESSAGES_LEFT);
                return self.resolve_block(now, pid);
            }
            self.spend_message(pid, &pending.call.name);
        }
        self.expect_from(pid, &pending.call, resolved);
        self.action_started(pid, &pending.call.id);
        let arguments = self.filled(pid, &pending.call);
        let call_seq = pending
            .repeats
            .unwrap_or_else(|| self.processes.get_mut(&pid).map_or(0, Pcb::next_call_seq));
        self.outputs.push(Output::RunTool {
            pid,
            call_id: pending.call.id,
            call_seq,
            tool: pending.call.name,
            arguments,
            confidentiality: self.label_of(pid),
            scope: for_the_driver(scope),
            resolved: pending.resolved,
            image: self.wants_an_image(pid),
        });
    }

    pub fn awaits_operator(&self, pid: Pid) -> bool {
        self.processes.get(&pid).is_some_and(|pcb| {
            pcb.blocking
                .as_ref()
                .is_some_and(|blocking| blocking.reason == BlockReason::Operator && !blocking.done)
        })
    }

    pub fn awaits_approval(&self, pid: Pid, call_id: &str) -> bool {
        self.processes.get(&pid).is_some_and(|pcb| {
            pcb.approval
                .as_ref()
                .is_some_and(|approval| approval.call.id == call_id)
        })
    }

    pub(super) fn request_operator(&mut self, now: Ts, pid: Pid, call: ToolCall) {
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        if pcb.blocking.is_some() {
            return self.put_off(pid, call.id);
        }
        let question = text(&call.arguments, "question").to_owned();
        if question.trim().is_empty() {
            pcb.messages.push(Message::tool(call.id, NO_QUESTION));
            return;
        }
        pcb.blocking = Some(Blocking {
            call_id: call.id,
            reason: BlockReason::Operator,
            question: Some(question),
            done: false,
            timeout_secs: 0,
        });
        if let Some(after) = self.config.operator_timeout {
            let timer = self.set_timer(now.plus(after), TimerPurpose::Operator(pid));
            if let Some(pcb) = self.processes.get_mut(&pid) {
                pcb.operator_timer = Some(timer);
            }
        }
    }

    pub(super) fn operator_timed_out(&mut self, now: Ts, pid: Pid) {
        let answer = self.config.operator_default.clone();
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        pcb.operator_timer = None;
        let waiting = pcb
            .blocking
            .as_ref()
            .filter(|blocking| blocking.reason == BlockReason::Operator && !blocking.done)
            .map(|blocking| blocking.call_id.clone());
        let Some(call_id) = waiting else {
            return;
        };
        let answer = if pcb.act.is_some() {
            UNANSWERED.to_owned()
        } else {
            answer
        };
        pcb.messages.push(Message::tool(call_id, answer));
        self.resolve_block(now, pid);
    }
}
