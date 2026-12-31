use grusmi_abi::exe::{Capability, counted};
use grusmi_abi::{
    BlockReason, Budget, CloneMode, Dur, FailReason, Grant, JobId, Message, Pid, ProcessState,
    RunPhase, ToolCall, TraceEvent, Ts, uncovered,
};
use serde_json::Value;

use super::ending::Refusal;
use super::instructions::with_pairs;
use super::{Contract, Kernel, TimerPurpose};
use crate::frame::data_frame;
use crate::pcb::{Blocking, Pcb};
use crate::process::{Event, ProcessInfo, Reaped, Refused, Usage, WaitOutcome};

pub(super) fn failure_text(reason: FailReason) -> String {
    match reason {
        FailReason::NoCapableCore => "no core offers the capabilities it requires".to_owned(),
        FailReason::BudgetExceeded => "the token budget was exceeded".to_owned(),
        FailReason::RetriesExhausted => "the model kept failing and the retries ran out".to_owned(),
        FailReason::Permanent => "the model rejected the request".to_owned(),
        FailReason::Killed => "killed".to_owned(),
        FailReason::ContextExceeded { tokens } => context_exceeded(tokens),
        FailReason::Stalled => "it repeated the same calls without making progress".to_owned(),
        FailReason::NoPermittedCore => "no core accepts data at this confidentiality".to_owned(),
        FailReason::ReplyNotPermitted => "the answer of the operator is confidential and no core takes confidential data; answer with --public if it is not, or add a core that takes it".to_owned(),
        FailReason::ResultRejected => "its result was rejected".to_owned(),
        FailReason::ActionsSpent { actions } => {
            format!("the agent used its {}", counted(actions, "action"))
        }
        FailReason::MinutesSpent { minutes } => {
            format!("the agent used its {}", counted(minutes, "minute"))
        }
    }
}

fn context_exceeded(tokens: u64) -> String {
    format!(
        "the conversation (~{tokens} tokens) does not fit the context window of any capable core"
    )
}

fn describe(child: Pid, reaped: &Reaped, blocks: &[Refusal]) -> String {
    let verb = match (reaped.ok, reaped.code) {
        (false, _) => "failed".to_owned(),
        (true, 0) => "exited".to_owned(),
        (true, code) => format!("exited with code {code}"),
    };
    let mut body = reaped.result.clone();
    if !blocks.is_empty() {
        let blocks: Vec<String> = blocks.iter().map(Refusal::describe).collect();
        body.push_str(&format!("\nblocked: {}", blocks.join(", ")));
    }
    let agent = format!("agent {}", child.0);
    format!("{agent} {verb}\n{}", data_frame(&agent, &body))
}

pub(super) fn refused(reason: Refused) -> String {
    match reason {
        Refused::Again(text) => format!("error: EAGAIN: {text}"),
        Refused::Invalid(text) => format!("error: EINVAL: {text}"),
        Refused::NoChild(text) => format!("error: ECHILD: {text}"),
    }
}

struct CloneRequest {
    mode: CloneMode,
    capabilities: Option<Vec<Grant>>,
    max_tokens: Option<u64>,
}

fn clone_request(arguments: &Value) -> Result<CloneRequest, String> {
    let mode = match arguments.get("mode").and_then(Value::as_str) {
        Some("thread") => CloneMode::Thread,
        Some("fork") => CloneMode::Fork,
        _ => return Err("`mode` must be thread or fork".to_owned()),
    };
    let capabilities = match arguments.get("capabilities") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => Some(
            items
                .iter()
                .map(|item| {
                    item.as_str()
                        .ok_or_else(|| "`capabilities` must list strings".to_owned())
                        .and_then(Grant::parse)
                })
                .collect::<Result<Vec<Grant>, String>>()?,
        ),
        Some(_) => return Err("`capabilities` must be a list".to_owned()),
    };
    let max_tokens = match arguments.get("max_tokens") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|tokens| *tokens > 0)
                .ok_or_else(|| "`max_tokens` must be a positive integer".to_owned())?,
        ),
    };
    let processes_only = capabilities.is_some() || max_tokens.is_some();
    if mode == CloneMode::Thread && processes_only {
        return Err(
            "a thread shares its process; capabilities and max_tokens apply only to fork"
                .to_owned(),
        );
    }
    Ok(CloneRequest {
        mode,
        capabilities,
        max_tokens,
    })
}

fn optional_u64(arguments: &Value, name: &str) -> Result<Option<u64>, String> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("`{name}` must be a non-negative integer")),
    }
}

impl Kernel {
    pub(super) fn reply(&mut self, pid: Pid, call_id: String, text: impl Into<String>) {
        self.action_ended(pid, &call_id);
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.messages.push(Message::tool(call_id, text.into()));
        }
    }

    pub(super) fn block_on(&mut self, pid: Pid, call_id: String, reason: BlockReason, secs: u64) {
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.blocking = Some(Blocking {
                call_id,
                reason,
                question: None,
                done: false,
                timeout_secs: secs,
            });
        }
    }

    pub(super) fn arm_wait(&mut self, now: Ts, pid: Pid, secs: u64) {
        let timer = self.set_timer(now.plus(Dur::from_secs(secs)), TimerPurpose::Wait(pid));
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.wait_timer = Some(timer);
        }
    }

    pub(super) fn answer_block(&mut self, now: Ts, pid: Pid, text: String) {
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        let waiting = pcb
            .blocking
            .as_ref()
            .filter(|blocking| !blocking.done)
            .map(|blocking| blocking.call_id.clone());
        let Some(call_id) = waiting else {
            return;
        };
        let timer = pcb.wait_timer.take();
        pcb.messages.push(Message::tool(call_id, text));
        if let Some(timer) = timer {
            self.cancel_timer(timer);
        }
        self.resolve_block(now, pid);
    }

    pub(super) fn kill_process(&mut self, now: Ts, pid: Pid, reason: FailReason) {
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        if pcb.state.is_final() {
            return;
        }
        if pcb.turn.take().is_some()
            && let ProcessState::Running(RunPhase::Calling { core }) = &pcb.state
            && let Some(slot) = self.cores.get_mut(core)
        {
            slot.in_flight = slot.in_flight.saturating_sub(1);
        }
        self.fail(now, pid, reason);
    }

    pub(super) fn sys_clone(&mut self, now: Ts, pid: Pid, call: ToolCall, alone: bool) {
        if !alone {
            return self.reply(
                pid,
                call.id,
                "error: EINVAL: sys_clone must be the only call of its turn",
            );
        }
        let request = match clone_request(&call.arguments) {
            Ok(request) => request,
            Err(reason) => return self.reply(pid, call.id, format!("error: EINVAL: {reason}")),
        };
        if self.refuse(pid, &call) {
            return;
        }
        self.sync_memory(pid);
        let Some(parent) = self.processes.get(&pid) else {
            return;
        };
        if let Some(wanted) = &request.capabilities
            && let Some(extra) = uncovered(&parent.grants, wanted)
        {
            return self.reply(
                pid,
                call.id,
                format!("error: EPERM: `{extra}` is not granted to the parent"),
            );
        }
        let job = parent.job;
        let domain = parent.domain;
        let requires = parent.requires.clone();
        let prefer = parent.prefer;
        let origins = parent.origins.clone();
        let grants = request
            .capabilities
            .clone()
            .map_or_else(|| parent.grants.clone(), with_pairs);
        let can: Vec<Capability> = parent
            .can
            .iter()
            .filter(|capability| {
                request.capabilities.is_none() || Grant::allows_tool(&grants, &capability.op)
            })
            .cloned()
            .collect();
        let mut messages = parent.messages.clone();
        let memory = parent.memory.inherited();
        let child = Pid(self.next_process);
        if let Err(reason) = self
            .table
            .clone_process(pid, child, request.mode, request.max_tokens)
        {
            return self.reply(pid, call.id, refused(reason));
        }
        self.table.inherit_warning(pid, child);
        self.next_process += 1;
        messages.push(Message::tool(
            call.id.clone(),
            format!(
                "clone returned 0 (you are agent {}, child of agent {})",
                child.0, pid.0
            ),
        ));
        let mut pcb = Pcb::new(child, job, requires, messages, Contract::of_a_child(), now);
        pcb.memory = memory;
        pcb.domain = domain;
        pcb.grants = grants;
        pcb.can = can;
        pcb.prefer = prefer;
        pcb.origins = origins;
        self.processes.insert(child, pcb);
        self.share_limits(pid, child);
        if request.mode != CloneMode::Thread {
            let process = self.process_of(pid);
            self.ipc.inherit(process, child);
        }
        self.trace.push(TraceEvent::Cloned {
            parent: pid,
            child,
            mode: request.mode,
        });
        self.reply(pid, call.id, format!("clone returned {}", child.0));
        self.start_or_queue(now, child);
    }

    pub(super) fn sys_wait(&mut self, now: Ts, pid: Pid, call: ToolCall) {
        if self
            .processes
            .get(&pid)
            .is_some_and(|pcb| pcb.blocking.is_some())
        {
            return self.put_off(pid, call.id);
        }
        let parsed = optional_u64(&call.arguments, "pid").and_then(|target| {
            let timeout = optional_u64(&call.arguments, "timeout_secs")?;
            Ok((target.map(Pid), timeout))
        });
        let (target, timeout) = match parsed {
            Ok(parsed) => parsed,
            Err(reason) => return self.reply(pid, call.id, format!("error: EINVAL: {reason}")),
        };
        let manager = &self.manager;
        let pipes = self.pipe_waits();
        let outcome = self.table.wait(pid, target, &|waiter, wait, waits| {
            let mut all = waits.clone();
            all.extend(pipes.clone());
            manager.would_deadlock(waiter, wait, &all)
        });
        match outcome {
            Err(reason) => self.reply(pid, call.id, refused(reason)),
            Ok(WaitOutcome::Deadlock(cycle)) => {
                self.trace.push(TraceEvent::WaitDeadlock {
                    pid,
                    wait: "sys_wait".to_owned(),
                });
                self.reply(
                    pid,
                    call.id,
                    format!("error: EDEADLK: waiting would deadlock: {cycle}"),
                );
            }
            Ok(WaitOutcome::Ready(child)) => {
                self.block_on(pid, call.id, BlockReason::Child, 0);
                self.collect(now, pid, child);
            }
            Ok(WaitOutcome::Blocked) if timeout == Some(0) => {
                self.table.cancel(pid);
                self.reply(pid, call.id, "no child has finished");
            }
            Ok(WaitOutcome::Blocked) => {
                let secs = timeout.unwrap_or(0);
                self.block_on(pid, call.id, BlockReason::Child, secs);
                if timeout.is_some() {
                    self.arm_wait(now, pid, secs);
                }
            }
        }
    }

    pub(super) fn wait_timed_out(&mut self, now: Ts, pid: Pid) {
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        pcb.wait_timer = None;
        let secs = pcb
            .blocking
            .as_ref()
            .filter(|blocking| !blocking.done)
            .map_or(0, |blocking| blocking.timeout_secs);
        if self.pipe_timed_out(now, pid, secs) {
            return;
        }
        if !self.table.waits().contains_key(&pid) {
            return;
        }
        self.table.cancel(pid);
        self.answer_block(
            now,
            pid,
            format!("error: ETIMEDOUT: no child finished within {secs} s"),
        );
    }

    fn collect(&mut self, now: Ts, waiter: Pid, child: Pid) {
        let Ok(reaped) = self.table.reap(waiter, child) else {
            return;
        };
        self.trace.push(TraceEvent::Reaped {
            parent: waiter,
            child,
        });
        self.mark_phase(waiter);
        self.bring(waiter, &self.origins_of(child));
        let blocks = self.take_blocks(waiter, child);
        let text = describe(child, &reaped, &blocks);
        self.answer_block(now, waiter, text);
        for other in reaped.forsaken {
            self.answer_block(now, other, "error: ECHILD: no child to wait for".to_owned());
        }
    }

    pub(super) fn process_events(&mut self, now: Ts, events: Vec<Event>) {
        for event in events {
            match event {
                Event::Kill(victim) => self.kill_process(now, victim, FailReason::Killed),
                Event::Wake { waiter, child } => self.collect(now, waiter, child),
                Event::Reparented(child) => self.trace.push(TraceEvent::Reparented { child }),
                Event::JobEnded(job) => self.program_ended(now, job),
            }
        }
    }

    pub fn job_tokens(&self, job: JobId) -> u64 {
        self.table.used(job)
    }

    pub fn job_usage(&self, job: JobId) -> Usage {
        self.table.usage(job)
    }

    pub fn job_budget(&self, job: JobId) -> Option<(Budget, bool)> {
        self.table.budget(job)
    }

    pub fn processes(&self) -> Vec<ProcessInfo> {
        self.table.processes()
    }

    pub fn process(&self, pid: Pid) -> Option<ProcessInfo> {
        self.table.info(pid)
    }

    pub fn process_tools(&self, pid: Pid) -> Option<Vec<String>> {
        self.processes.get(&pid)?;
        Some(
            self.tool_specs
                .iter()
                .filter(|tool| self.offers(pid, &tool.name))
                .map(|tool| tool.name.clone())
                .collect(),
        )
    }
}
