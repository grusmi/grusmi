use std::borrow::Cow;

use grusmi_abi::{
    Block, BlockCause, Confidentiality, CpuResponse, FailReason, JobBlock, Message, Pid,
    ProcessState, RunPhase, SYS_EXIT, Schema, ToolCall, ToolSpec, TraceEvent, Ts,
    instruction_exit_spec,
};

use super::Kernel;
use crate::config::ToolInfo;
use crate::ending::{
    Closing, Ending, Exit, Expects, MAX_REPAIRS, NO_OUTCOME, Problem, judge, read_exit,
    tries_to_close, unaccounted, written_exit,
};
use crate::refusal::{CallIdentity, Target, clean_target, refused_target, subject};

#[derive(Clone, PartialEq)]
struct Failure {
    op: String,
    subject: String,
    cause: BlockCause,
}

#[derive(Clone)]
pub(super) struct Refusal {
    failure: Failure,
    target: String,
    level: Confidentiality,
    number: u32,
    source: Option<(Pid, u32)>,
    waits_for: Option<CallIdentity>,
}

impl Refusal {
    fn new(op: &str, target: Target, cause: BlockCause, level: Confidentiality) -> Refusal {
        Refusal {
            failure: Failure {
                op: op.to_owned(),
                subject: target.subject,
                cause,
            },
            target: target.shown,
            level,
            number: 0,
            source: None,
            waits_for: None,
        }
    }

    fn block(&self) -> Block {
        Block {
            op: self.failure.op.clone(),
            target: self.target.clone(),
            cause: self.failure.cause,
        }
    }

    fn label(&self) -> String {
        let hides = self.target.is_empty() && !self.failure.subject.is_empty();
        match self.source {
            Some((pid, number)) if hides => format!(
                "{} (hidden target {number} of agent {})",
                self.failure.op, pid.0
            ),
            _ => self.block().label(),
        }
    }

    pub(super) fn describe(&self) -> String {
        format!("{} ({})", self.label(), self.failure.cause.describe())
    }

    fn settled(&self) -> JobBlock {
        JobBlock {
            block: self.block(),
            confidentiality: self.level,
        }
    }

    fn repeats(&self, other: &Refusal) -> bool {
        self.failure == other.failure
            && self.target == other.target
            && self.source == other.source
            && self.waits_for == other.waits_for
    }

    fn left_by(self, child: Pid, is_hidden: bool) -> Refusal {
        Refusal {
            target: if is_hidden {
                String::new()
            } else {
                self.target
            },
            source: self.source.or(Some((child, self.number))),
            waits_for: None,
            ..self
        }
    }
}

pub(crate) struct Contract {
    expects: Expects,
    exit_tool: ToolSpec,
    refusals: Vec<Refusal>,
    accounted: Vec<Failure>,
    numbered: u32,
    repairs: u8,
    rejected: Option<String>,
}

pub(super) fn distinct(blocks: impl IntoIterator<Item = JobBlock>) -> Vec<JobBlock> {
    let mut distinct: Vec<JobBlock> = Vec::new();
    for found in blocks {
        match distinct.iter_mut().find(|known| known.block == found.block) {
            Some(known) => {
                known.confidentiality = known.confidentiality.min(found.confidentiality);
            }
            None => distinct.push(found),
        }
    }
    distinct
}

fn replies(problem: &Problem, schema: &Schema) -> [String; 2] {
    [Closing::Call, Closing::Format].map(|closing| problem.reply(schema, closing))
}

fn labels(refusals: &[Refusal]) -> Vec<String> {
    let mut labels: Vec<String> = Vec::new();
    for label in refusals.iter().map(Refusal::label) {
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    labels
}

impl Contract {
    pub(crate) fn new(expects: Expects) -> Contract {
        Contract {
            exit_tool: instruction_exit_spec(&expects.schema),
            expects,
            refusals: Vec::new(),
            accounted: Vec::new(),
            numbered: 0,
            repairs: 0,
            rejected: None,
        }
    }

    pub(crate) fn of_a_child() -> Contract {
        Contract::new(Expects {
            schema: Schema::Text,
            needs_value: false,
        })
    }

    pub(crate) fn schema(&self) -> &Schema {
        &self.expects.schema
    }

    pub(crate) fn exit_tool(&self) -> &ToolSpec {
        &self.exit_tool
    }

    fn refusals_with(&self, inheritable: Vec<Refusal>) -> Vec<Refusal> {
        let mut refusals = self.refusals.clone();
        refusals.extend(inheritable);
        refusals
    }

    fn own_blocks(&self) -> Vec<Block> {
        let own = self
            .refusals
            .iter()
            .filter(|refusal| refusal.source.is_none());
        distinct(own.map(Refusal::settled))
            .into_iter()
            .map(|settled| settled.block)
            .collect()
    }

    pub(crate) fn silent_blocks(&self) -> Vec<JobBlock> {
        distinct(self.silent_with(Vec::new()).iter().map(Refusal::settled))
    }

    fn silent_with(&self, inheritable: Vec<Refusal>) -> Vec<Refusal> {
        let mut refusals = self.refusals_with(inheritable);
        refusals.retain(|refusal| !self.accounted.contains(&refusal.failure));
        refusals
    }

    fn account(&mut self, exit: &Exit) {
        let labels = labels(&self.refusals);
        let silent = unaccounted(&labels, &exit.despite);
        self.accounted = self
            .refusals
            .iter()
            .filter(|refusal| !silent.contains(&refusal.label()))
            .map(|refusal| refusal.failure.clone())
            .collect();
    }

    fn hand_over(&mut self) -> Vec<Refusal> {
        let silent = self.silent_with(Vec::new());
        self.accounted
            .extend(silent.iter().map(|refusal| refusal.failure.clone()));
        silent
    }

    fn refuse(&mut self, refusal: Refusal) {
        if self.refusals.iter().any(|known| known.repeats(&refusal)) {
            return;
        }
        if refusal.source.is_some() {
            return self.refusals.push(refusal);
        }
        self.numbered += 1;
        self.refusals.push(Refusal {
            number: self.numbered,
            ..refusal
        });
    }

    fn retry(&mut self, call: &CallIdentity) {
        self.refusals
            .retain(|refusal| refusal.waits_for.as_ref() != Some(call));
    }

    pub(crate) fn rejected(&self) -> Option<&str> {
        self.rejected.as_deref()
    }
}

pub(super) struct Ended {
    call_id: Option<String>,
    exit: Result<Exit, Problem>,
}

fn written(text: &str, schema: &Schema, closing: Closing) -> Result<Exit, Problem> {
    match written_exit(text, schema, closing) {
        Some(Ok(exit)) => Ok(exit),
        Some(Err(problem)) => Err(Problem::Invalid(problem)),
        None => Err(Problem::NoClosing),
    }
}

fn ending_of(response: &CpuResponse, schema: &Schema, closing: Closing) -> Option<Ended> {
    match response.tool_calls.as_slice() {
        [] => Some(Ended {
            call_id: None,
            exit: written(
                response.text.as_deref().unwrap_or_default(),
                schema,
                closing,
            ),
        }),
        [call] if call.name == SYS_EXIT => Some(Ended {
            call_id: Some(call.id.clone()),
            exit: read_exit(&call.arguments).map_err(Problem::Invalid),
        }),
        _ => None,
    }
}

impl Ended {
    pub(super) fn cut(tokens: u64) -> Ended {
        Ended {
            call_id: None,
            exit: Err(Problem::Cut(tokens)),
        }
    }
}

impl Kernel {
    pub(super) fn ending_of(
        &self,
        pid: Pid,
        response: &CpuResponse,
        closing: Closing,
    ) -> Option<Ended> {
        ending_of(response, self.contract(pid)?.schema(), closing)
    }

    pub(super) fn tries_to_close(
        &self,
        pid: Pid,
        response: &CpuResponse,
        closing: Closing,
    ) -> bool {
        if !response.tool_calls.is_empty() {
            return response.tool_calls.iter().any(|call| call.name == SYS_EXIT);
        }
        let text = response.text.as_deref().unwrap_or_default();
        self.contract(pid)
            .is_some_and(|contract| tries_to_close(text, contract.schema(), closing))
    }

    fn as_declared(&self, pid: Pid, exit: Result<Exit, Problem>) -> Result<Exit, Problem> {
        let exit = exit?;
        if self.is_agent(pid) && !exit.has_outcome {
            return Err(Problem::Invalid(NO_OUTCOME.to_owned()));
        }
        Ok(exit)
    }

    pub(super) fn end_instruction(&mut self, now: Ts, pid: Pid, ended: Ended) {
        let exit = self.as_declared(pid, ended.exit);
        let inheritable = self.inheritable(pid);
        let Some(contract) = self.contract(pid) else {
            return;
        };
        let ending = match &exit {
            Ok(exit) => judge(
                &contract.expects,
                &labels(&contract.refusals_with(inheritable)),
                exit,
            ),
            Err(problem) => Ending::Repair(problem.clone()),
        };
        let closes = match &ending {
            Ending::Done(_) => true,
            Ending::Failed(_) => false,
            Ending::Repair(_) => contract.repairs >= MAX_REPAIRS,
        };
        if closes {
            self.inherit_blocks(pid);
            if let (Ok(exit), Some(contract)) = (&exit, self.contract_mut(pid)) {
                contract.account(exit);
            }
        }
        match ending {
            Ending::Done(result) => self.finish_instruction(now, pid, 0, result),
            Ending::Failed(reason) => self.finish_instruction(now, pid, 1, reason),
            Ending::Repair(problem) => {
                let goes_on = match exit {
                    Ok(_) | Err(Problem::Cut(_)) => self.reject_ending(now, pid, &problem),
                    Err(_) => self.reject_unread(now, pid, &problem),
                };
                if goes_on {
                    self.ask_repair(now, pid, ended.call_id, &problem);
                }
            }
        }
    }

    fn ending_with(&self, pid: Pid) -> Vec<Pid> {
        let mut children = self.table.children(pid);
        children.retain(|child| {
            let ended = self
                .processes
                .get(child)
                .is_some_and(|pcb| pcb.state.is_final());
            ended || self.process_of(*child) == pid
        });
        children
    }

    fn inheritable(&self, pid: Pid) -> Vec<Refusal> {
        self.ending_with(pid)
            .into_iter()
            .filter_map(|child| {
                let silent = self.contract(child)?.silent_with(self.inheritable(child));
                Some(self.left_to(pid, child, silent))
            })
            .flatten()
            .collect()
    }

    fn left_to(&self, heir: Pid, child: Pid, refusals: Vec<Refusal>) -> Vec<Refusal> {
        let is_hidden = self.label_of(child) > self.label_of(heir);
        refusals
            .into_iter()
            .map(|refusal| refusal.left_by(child, is_hidden))
            .collect()
    }

    pub(super) fn inherit_blocks(&mut self, pid: Pid) {
        for child in self.ending_with(pid) {
            self.take_blocks(pid, child);
        }
    }

    pub(super) fn take_blocks(&mut self, heir: Pid, child: Pid) -> Vec<Refusal> {
        self.inherit_blocks(child);
        let silent = self
            .contract_mut(child)
            .map(Contract::hand_over)
            .unwrap_or_default();
        let refusals = self.left_to(heir, child, silent);
        if let Some(contract) = self.contract_mut(heir) {
            for refusal in &refusals {
                contract.refuse(refusal.clone());
            }
        }
        refusals
    }

    pub(super) fn reject_unread(&mut self, now: Ts, pid: Pid, problem: &Problem) -> bool {
        let has_no_repairs = self
            .contract(pid)
            .is_some_and(|contract| contract.repairs >= MAX_REPAIRS);
        if has_no_repairs && self.is_in_its_last_turn(pid) {
            self.fail_without_actions(now, pid);
            return false;
        }
        self.reject_ending(now, pid, problem)
    }

    fn reject_ending(&mut self, now: Ts, pid: Pid, problem: &Problem) -> bool {
        let Some(contract) = self.contract_mut(pid) else {
            return false;
        };
        if contract.repairs >= MAX_REPAIRS {
            contract.rejected = Some(problem.to_string());
            self.fail(now, pid, FailReason::ResultRejected);
            return false;
        }
        contract.repairs += 1;
        let attempt = contract.repairs;
        self.trace.push(TraceEvent::ResultRejected {
            pid,
            attempt,
            problem: problem.to_string(),
        });
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.watch.pending = false;
        }
        true
    }

    pub(super) fn finish_instruction(&mut self, now: Ts, pid: Pid, code: u8, result: String) {
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.code = code;
        }
        self.finish(now, pid, result);
    }

    pub(super) fn reply_not_alone(&mut self, pid: Pid, call_id: String) {
        if let Some(pcb) = self.processes.get_mut(&pid) {
            let [by_call, by_format] = replies(&Problem::NotAlone, pcb.contract.schema());
            pcb.say(Message::tool(call_id, by_call), by_format);
        }
    }

    fn ask_repair(&mut self, now: Ts, pid: Pid, call_id: Option<String>, problem: &Problem) {
        if let Some(pcb) = self.processes.get_mut(&pid) {
            let [reply, by_format] = replies(problem, pcb.contract.schema());
            let message = match call_id {
                Some(call_id) => Message::tool(call_id, reply),
                None => Message::user(reply),
            };
            pcb.say(message, by_format);
        }
        self.set_state(pid, ProcessState::Running(RunPhase::Resolving));
        self.maybe_close_turn(now, pid);
    }

    fn contract(&self, pid: Pid) -> Option<&Contract> {
        self.processes.get(&pid).map(|pcb| &pcb.contract)
    }

    fn contract_mut(&mut self, pid: Pid) -> Option<&mut Contract> {
        self.processes.get_mut(&pid).map(|pcb| &mut pcb.contract)
    }

    fn reaches_a_host(&self, op: &str) -> bool {
        self.tools.get(op).is_some_and(ToolInfo::reaches_a_host)
    }

    pub(super) fn shown_target(&self, pid: Pid, op: &str, target: &str) -> String {
        if self.exceeds(pid, op) {
            String::new()
        } else {
            clean_target(self.reaches_a_host(op), target)
        }
    }

    pub(super) fn target_of(&self, pid: Pid, call: &ToolCall, resolved: Option<&str>) -> Target {
        let is_a_host = self.reaches_a_host(&call.name);
        let target = self
            .addressed_to(pid, call)
            .unwrap_or_else(|| refused_target(&call.name, is_a_host, &call.arguments, resolved));
        Target {
            shown: self.shown_target(pid, &call.name, &target),
            subject: subject(call, resolved, target),
        }
    }

    fn refuse_call(&mut self, pid: Pid, refusal: Refusal) {
        if let Some(contract) = self.contract_mut(pid) {
            contract.refuse(refusal);
        }
    }

    pub(super) fn block(&mut self, pid: Pid, op: &str, target: Target, cause: BlockCause) {
        let level = self.label_of(pid);
        self.refuse_call(pid, Refusal::new(op, target, cause, level));
    }

    pub(super) fn defer_call(&mut self, pid: Pid, call: &ToolCall, resolved: Option<&str>) {
        let target = self.target_of(pid, call, resolved);
        let level = self.label_of(pid);
        self.refuse_call(
            pid,
            Refusal {
                waits_for: Some(CallIdentity::of(call, resolved)),
                ..Refusal::new(&call.name, target, BlockCause::Policy, level)
            },
        );
    }

    pub(super) fn retry_call(&mut self, pid: Pid, call: &ToolCall, resolved: Option<&str>) {
        if let Some(contract) = self.contract_mut(pid) {
            contract.retry(&CallIdentity::of(call, resolved));
        }
    }

    pub(super) fn block_call(
        &mut self,
        pid: Pid,
        call: &ToolCall,
        resolved: Option<&str>,
        cause: BlockCause,
    ) {
        let target = self.target_of(pid, call, resolved);
        self.block(pid, &call.name, target, cause);
    }

    pub fn process_blocks(&self, pid: Pid) -> Vec<Block> {
        self.processes
            .get(&pid)
            .map(|pcb| pcb.contract.own_blocks())
            .unwrap_or_default()
    }

    pub(super) fn tools_for(&self, pid: Pid) -> Vec<Cow<'_, ToolSpec>> {
        let exit = self.processes.get(&pid).map(|pcb| pcb.contract.exit_tool());
        self.tool_specs
            .iter()
            .filter(|tool| self.offers(pid, &tool.name))
            .map(|tool| {
                exit.filter(|exit| exit.name == tool.name)
                    .map_or_else(|| self.as_offered(pid, tool), Cow::Borrowed)
            })
            .collect()
    }
}
