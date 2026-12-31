use std::collections::BTreeMap;

use grusmi_abi::{
    ActionOutcome, BlockCause, BlockReason, CoreId, CpuResponse, FailReason, Message, Output, Pid,
    ProcessState, RunPhase, SYS_ACQUIRE, SYS_CLONE, SYS_CLOSE, SYS_EXIT, SYS_MEM_READ,
    SYS_MEM_WRITE, SYS_PIPE, SYS_RECV, SYS_RELEASE, SYS_REQUEST_HUMAN, SYS_SEND, SYS_WAIT,
    ToolCall, TraceEvent, Ts, TurnId,
};

use super::Kernel;
use super::addresses::{NO_MESSAGES_LEFT, for_the_driver};
use super::agents::NO_ACTIONS_LEFT;
use super::clearance::Denial;
use super::ending::Ended;
use super::monitor::Verdict;
use crate::ending::Problem;
use crate::frame::framed_result;

pub(super) const BUDGET_WARNING: &str = "SIGXCPU: the token budget is almost exhausted. Wrap up now and call sys_exit with your result.";

pub(super) const BUDGET_WARNING_BY_FORMAT: &str =
    "SIGXCPU: the token budget is almost exhausted. Wrap up now and answer with your result.";

pub(super) enum Answered {
    Given(String),
    Refused(String),
}

impl Kernel {
    pub(super) fn on_turn_completed(
        &mut self,
        now: Ts,
        pid: Pid,
        turn: TurnId,
        response: CpuResponse,
        resolved: &BTreeMap<u32, String>,
        unresolved: &BTreeMap<u32, String>,
    ) {
        let Some(core) = self.take_turn(pid, turn) else {
            return;
        };
        let counted = response.usage.input;
        let overflowed = self.overflows(pid, &core, counted);
        let cut = self.cut_at(&core, &response);
        let discarded = overflowed || cut.is_some();
        let cost = self
            .cores
            .get(&core)
            .map_or(0.0, |slot| slot.spec.cost.price(&response.usage));
        self.trace.push(TraceEvent::TurnEnded {
            pid,
            turn,
            core: core.clone(),
            usage: Some(response.usage),
            cost,
        });
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        pcb.tokens = pcb.tokens.saturating_add(response.usage.total());
        pcb.last_turn_end = Some(now);
        pcb.turns_in_quantum += 1;
        pcb.retries = 0;
        if !discarded {
            pcb.memory.turns += 1;
            pcb.messages.push(
                Message::assistant(response.text.clone(), response.tool_calls.clone())
                    .echoing(response.echo.clone()),
            );
            pcb.watch.pending = true;
        }
        let job = pcb.job;
        let cost_micros = (cost * 1_000_000.0).round() as u64;
        pcb.cost_micros = pcb.cost_micros.saturating_add(cost_micros);
        let calls = if discarded {
            0
        } else {
            response.tool_calls.len()
        };
        self.table.account(job, calls as u64, cost_micros);
        let over = self.table.charge(pid, response.usage.total());
        if !over.is_empty() {
            self.note_spender(job, pid);
            for victim in over {
                self.kill_process(now, victim, FailReason::BudgetExceeded);
            }
            return;
        }
        if self.table.cross_soft(job) {
            self.trace.push(TraceEvent::BudgetWarned { job });
        }
        if overflowed {
            return self.try_another_core(now, pid, core, Some(counted));
        }
        if let Some(tokens) = cut {
            return self.end_instruction(now, pid, Ended::cut(tokens));
        }
        let closing = self.closing_for(pid, &core);
        if self.is_in_its_last_turn(pid) && !self.tries_to_close(pid, &response, closing) {
            return self.fail_without_actions(now, pid);
        }
        if let Some(ended) = self.ending_of(pid, &response, closing) {
            return self.end_instruction(now, pid, ended);
        }
        let exits = response.tool_calls.iter().any(|call| call.name == SYS_EXIT);
        if exits && !self.reject_unread(now, pid, &Problem::NotAlone) {
            return;
        }
        self.set_state(pid, ProcessState::Running(RunPhase::Resolving));
        let alone = response.tool_calls.len() == 1;
        for (index, call) in (0u32..).zip(response.tool_calls) {
            let resolved = resolved.get(&index).map(String::as_str);
            let unresolved = unresolved.get(&index).map(String::as_str);
            if call.name == SYS_EXIT {
                self.reply_not_alone(pid, call.id);
                continue;
            }
            if self.has_spent_its_actions(pid) {
                self.reply(pid, call.id, NO_ACTIONS_LEFT);
                continue;
            }
            let is_offered = self.offers(pid, &call.name);
            let has_sent_all = self.has_sent_its_messages(pid, &call.name);
            self.spend_action(pid, &call, resolved);
            if has_sent_all {
                self.reply(pid, call.id, NO_MESSAGES_LEFT);
                continue;
            }
            if !is_offered {
                self.deny_grant(pid, &call, resolved);
                continue;
            }
            match call.name.as_str() {
                SYS_CLONE => self.sys_clone(now, pid, call, alone),
                SYS_MEM_READ => self.sys_mem_read(pid, call),
                SYS_MEM_WRITE => self.sys_mem_write(pid, call),
                SYS_ACQUIRE => self.sys_acquire(now, pid, call),
                SYS_RELEASE => self.sys_release(now, pid, call),
                SYS_WAIT => self.sys_wait(now, pid, call),
                SYS_PIPE => self.sys_pipe(pid, call),
                SYS_CLOSE => self.sys_close(now, pid, call),
                SYS_SEND => self.sys_send(now, pid, call),
                SYS_RECV => self.sys_recv(now, pid, call),
                SYS_REQUEST_HUMAN => self.request_operator(now, pid, call),
                _ => self.run_tool(now, pid, call, resolved, unresolved),
            }
        }
        self.maybe_close_turn(now, pid);
    }

    pub(super) fn take_turn(&mut self, pid: Pid, turn: TurnId) -> Option<CoreId> {
        let current = self.processes.get(&pid).and_then(|pcb| match &pcb.state {
            ProcessState::Running(RunPhase::Calling { core }) if pcb.turn == Some(turn) => {
                Some(core.clone())
            }
            _ => None,
        });
        let Some(core) = current else {
            self.trace.push(TraceEvent::StaleIgnored { pid });
            return None;
        };
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.turn = None;
        }
        if let Some(slot) = self.cores.get_mut(&core) {
            slot.in_flight = slot.in_flight.saturating_sub(1);
        }
        Some(core)
    }

    pub(super) fn run_tool(
        &mut self,
        now: Ts,
        pid: Pid,
        call: ToolCall,
        resolved: Option<&str>,
        unresolved: Option<&str>,
    ) {
        if !self.tools.contains_key(&call.name) {
            let text = format!("error: unknown tool `{}`", call.name);
            return self.reply(pid, call.id, text);
        }
        let Some(scope) = self.scopes(pid, &call.name) else {
            return self.deny_grant(pid, &call, resolved);
        };
        let judged = self.judged(pid, &call, &scope, resolved);
        self.retry_call(pid, &call, resolved);
        match judged {
            Ok(()) => {}
            Err(Denial::Leak(sources)) => return self.deny_leak(pid, &call, resolved, sources),
            Err(Denial::Scope(at)) => {
                let target = self.target_of(pid, &call, at.as_deref());
                return self.deny_scope(pid, call, target);
            }
        }
        if let Some(reason) = unresolved {
            self.block_call(pid, &call, None, BlockCause::Policy);
            return self.reply(pid, call.id, format!("error: EACCES: {reason}"));
        }
        match self.police_at(pid, &call, resolved) {
            Verdict::Allow => {}
            Verdict::Deny(text) => {
                self.block_call(pid, &call, resolved, BlockCause::Policy);
                return self.reply(pid, call.id, text);
            }
            Verdict::Ask(ask) => {
                let resolved = resolved.map(str::to_owned);
                return self.ask_approval(now, pid, call, resolved, ask);
            }
        }
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        pcb.pending_quick.insert(call.id.clone());
        let call_seq = pcb.next_call_seq();
        self.expect_from(pid, &call, resolved);
        self.spend_message(pid, &call.name);
        self.action_started(pid, &call.id);
        let arguments = self.filled(pid, &call);
        self.outputs.push(Output::RunTool {
            pid,
            call_id: call.id,
            call_seq,
            tool: call.name,
            arguments,
            confidentiality: self.label_of(pid),
            scope: for_the_driver(scope),
            resolved: resolved.map(str::to_owned),
            image: self.wants_an_image(pid),
        });
    }

    pub(super) fn exceeds(&self, pid: Pid, tool: &str) -> bool {
        self.tools
            .get(tool)
            .is_some_and(|info| self.label_of(pid) > info.ceiling)
    }

    pub(super) fn on_tool_completed(
        &mut self,
        now: Ts,
        pid: Pid,
        call_id: &str,
        output: String,
        failed: bool,
    ) {
        let (outcome, answered) = if failed {
            let refused = Answered::Refused(format!("error: {output}"));
            (ActionOutcome::Refused, refused)
        } else {
            (ActionOutcome::Done, Answered::Given(output))
        };
        self.action_answered(pid, call_id, outcome);
        self.deliver(now, pid, call_id, answered);
    }

    pub(super) fn deliver(&mut self, now: Ts, pid: Pid, call_id: &str, answered: Answered) {
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        let is_quick =
            pcb.act.as_ref().is_none_or(|act| !act.resolving) && pcb.pending_quick.remove(call_id);
        let is_awaited = is_quick
            || pcb
                .blocking
                .as_ref()
                .is_some_and(|blocking| blocking.call_id == call_id && !blocking.done);
        if !is_awaited {
            self.trace.push(TraceEvent::StaleIgnored { pid });
            return;
        }
        match answered {
            Answered::Refused(text) => self.reply(pid, call_id.to_owned(), text),
            Answered::Given(text) => {
                self.found_an_answer(pid, call_id);
                let framed = self
                    .requested_call(pid, call_id)
                    .filter(|_| !self.acts(pid))
                    .map(|call| framed_result(&call.name, &text));
                self.answer_call(pid, call_id, framed.unwrap_or(text));
            }
        }
        self.bring_from(pid, call_id);
        if is_quick {
            self.maybe_close_turn(now, pid);
        } else {
            self.resolve_block(now, pid);
        }
    }

    pub(super) fn answer_call(&mut self, pid: Pid, call_id: &str, text: String) {
        if self.acts(pid) {
            self.keep_outcome(pid, text);
        } else {
            self.reply(pid, call_id.to_owned(), text);
        }
    }

    pub(super) fn maybe_close_turn(&mut self, now: Ts, pid: Pid) {
        let Some(pcb) = self.processes.get(&pid) else {
            return;
        };
        let is_in_its_turn = pcb.state == ProcessState::Running(RunPhase::Resolving);
        if !is_in_its_turn && pcb.state != ProcessState::Blocked(BlockReason::Tool) {
            return;
        }
        if !pcb.pending_quick.is_empty() {
            return self.set_state(pid, ProcessState::Blocked(BlockReason::Tool));
        }
        let waiting = pcb.blocking.as_ref().is_some_and(|blocking| !blocking.done);
        if !waiting {
            if let Some(pcb) = self.processes.get_mut(&pid) {
                pcb.blocking = None;
            }
            if self.ask_to_repeat(now, pid) {
                return;
            }
            if is_in_its_turn {
                self.end_turn(now, pid);
            } else {
                self.resume(now, pid);
            }
            return;
        }
        self.enter_block(now, pid);
    }

    pub(super) fn end_turn(&mut self, now: Ts, pid: Pid) {
        if self.acts(pid) {
            return self.end_action(now, pid);
        }
        self.reclaim(pid);
        let Some(pcb) = self.processes.get(&pid) else {
            return;
        };
        let quantum = pcb
            .domain
            .map_or(1, |index| self.domains[index].dispatch.quantum_turns());
        let requeue = pcb.turns_in_quantum >= quantum;
        let next_core = pcb.last_core.clone().filter(|core| {
            !requeue
                && self.core_has_free_slot(core)
                && self
                    .preferred_slots(pid, self.request_chars(pid))
                    .iter()
                    .any(|slot| slot.spec.id == *core)
        });
        match next_core {
            Some(core) if !requeue => self.start_turn(now, pid, core),
            _ => self.make_ready(now, pid),
        }
    }
}
