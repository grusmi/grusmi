use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::exe::{Capability, Limits};
use grusmi_abi::flows::{Mark, Source, Taint};
use grusmi_abi::{
    BlockReason, Confidentiality, FailReason, Feature, Grant, JobId, JobSpec, Message,
    MessageImage, Note, Pid, Policy, Prefer, ProcessState, SYS_MEM_READ, Schema, ToolCall,
    TraceEvent, Trust, Ts,
};

use super::images::with_eyes;
use super::instructions::{Execution, can_grants};
use super::kept::Kept;
use super::{Contract, Kernel};
use crate::ending::{Closing, Expects};
use crate::interpreter::Order;
use crate::pcb::{Act, Pcb, Rewording};

const ACTION: &str = "action";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobEnd {
    pub ok: bool,
    pub killed: bool,
    pub pid: Pid,
}

pub(super) struct Refusal {
    pub(super) pid: Pid,
    pub(super) reason: String,
}

pub(super) struct Flow {
    pub(super) execution: Execution,
    system_prompt: String,
    requires: Vec<Feature>,
    prefer: Prefer,
    confidentiality: Confidentiality,
    pub(super) leader: Pid,
    pub(super) killed: bool,
    pub(super) end: Option<JobEnd>,
    pub(super) policy: Policy,
    pub(super) name: String,
    pub(super) owner: Option<u32>,
    pub(super) notes: Vec<Note>,
    pub(super) next_note: u32,
    pub(super) pending_notes: BTreeMap<(Pid, String), Note>,
    pub(super) kept: Kept,
    servers: BTreeSet<String>,
}

struct Image {
    prompt: String,
    task: String,
    shown: Vec<MessageImage>,
    line: u32,
    order: Option<Order>,
    limits: Option<Limits>,
    can: Vec<Capability>,
    grants: Vec<Grant>,
    requires: Vec<Feature>,
    prefer: Prefer,
    origins: Taint,
    expects: Expects,
}

impl Flow {
    pub(super) fn new(job_spec: &JobSpec, execution: Execution, leader: Pid) -> Flow {
        Flow {
            execution,
            system_prompt: job_spec.system_prompt.clone(),
            requires: job_spec.requires.clone(),
            prefer: job_spec.prefer.unwrap_or(Prefer::Cheap),
            confidentiality: job_spec.confidentiality.unwrap_or(Confidentiality::Public),
            leader,
            killed: false,
            end: None,
            policy: job_spec.policy.clone().unwrap_or_default(),
            name: job_spec.executable.name.clone(),
            owner: job_spec.owner,
            notes: job_spec.notes.clone(),
            next_note: 0,
            pending_notes: BTreeMap::new(),
            kept: Kept::default(),
            servers: BTreeSet::new(),
        }
    }

    fn image(&mut self, pid: Pid) -> Option<Image> {
        let instruction = self.execution.take(pid)?;
        let mut origins = instruction.origins;
        if self.confidentiality == Confidentiality::Confidential {
            let mark = Mark::new(self.confidentiality, Trust::Untrusted);
            origins.add(Source::Unknown, mark);
        }
        if instruction.order.is_none() {
            let trust = if instruction.limits.is_some() {
                Trust::Untrusted
            } else {
                Trust::Trusted
            };
            origins.add(Source::Model, Mark::new(Confidentiality::Public, trust));
        }
        Some(Image {
            prompt: self
                .execution
                .system_prompt(&self.system_prompt, instruction.limits.is_some()),
            requires: with_eyes(&self.requires, !instruction.images.is_empty()),
            task: instruction.prompt,
            shown: instruction.images,
            line: instruction.line,
            order: instruction.order,
            limits: instruction.limits,
            grants: can_grants(&instruction.can),
            can: instruction.can,
            prefer: self.prefer,
            origins,
            expects: Expects {
                schema: instruction.schema,
                needs_value: instruction.into.is_some(),
            },
        })
    }
}

fn closing_by_format(messages: &[Message], schema: &Schema) -> Option<(usize, Rewording)> {
    let index = messages.len().checked_sub(1)?;
    let task = messages[index].text.as_deref()?;
    let order = task.strip_suffix(&Closing::Call.order(schema))?;
    let rewording = Rewording {
        from: order.len(),
        text: Closing::Format.order(schema),
    };
    Some((index, rewording))
}

impl Kernel {
    pub(super) fn load_instruction(&mut self, now: Ts, job: JobId, pid: Pid) -> bool {
        let Some(image) = self.flows.get_mut(&job).and_then(|flow| flow.image(pid)) else {
            return false;
        };
        let act = image.order.map(|order| Act {
            call: ToolCall {
                id: ACTION.to_owned(),
                name: order.op,
                arguments: order.arguments,
            },
            line: image.line,
            written: order.written,
            resolving: false,
            outcome: None,
        });
        let messages = match &act {
            Some(act) => vec![Message::assistant(None, vec![act.call.clone()])],
            None => vec![
                Message::system(image.prompt),
                Message {
                    images: image.shown,
                    ..Message::user(image.task)
                },
            ],
        };
        let is_action = act.is_some();
        let by_format = closing_by_format(&messages, &image.expects.schema);
        let reads_notes = Grant::allows_tool(&image.grants, SYS_MEM_READ);
        let mut pcb = Pcb::new(
            pid,
            job,
            image.requires.clone(),
            messages,
            Contract::new(image.expects),
            now,
        );
        pcb.grants = image.grants;
        pcb.can = image.can;
        pcb.prefer = image.prefer;
        pcb.act = act;
        pcb.by_format.extend(by_format);
        self.processes.insert(pid, pcb);
        if let Some(limits) = image.limits {
            self.limit(pid, limits);
        }
        self.bring(pid, &image.origins);
        if reads_notes {
            self.list_notes(pid);
        }
        self.instruction_started(job, pid);
        is_action || self.place(now, pid, &image.requires)
    }

    fn instruction_started(&mut self, job: JobId, pid: Pid) {
        let Some(flow) = self.flows.get_mut(&job) else {
            return;
        };
        flow.leader = pid;
        if let Some(instruction) = flow.execution.instruction(pid) {
            self.trace.push(TraceEvent::InstructionStarted {
                job,
                line: instruction.line,
                pid,
                text: instruction.text.clone(),
                item: flow.execution.item(pid),
            });
        }
    }

    fn place(&mut self, now: Ts, pid: Pid, requires: &[Feature]) -> bool {
        let candidates = self.domain_candidates(requires);
        if candidates.is_empty() {
            self.fail(now, pid, FailReason::NoCapableCore);
            return false;
        }
        let view = crate::policy::DomainView {
            now,
            pid,
            requires: requires.to_vec(),
            candidates,
        };
        let domain = self
            .domain_select
            .select(&view)
            .expect("domain policy returned no domain despite capable candidates");
        assert!(
            view.candidates
                .iter()
                .any(|candidate| candidate.domain == domain),
            "domain policy chose a domain without capable cores"
        );
        let index = self
            .domains
            .iter()
            .position(|entry| entry.id == domain)
            .expect("candidate domains exist");
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.domain = Some(index);
        }
        self.trace.push(TraceEvent::DomainAssigned { pid, domain });
        true
    }

    pub(super) fn next_job_step(&mut self, now: Ts, job: JobId) {
        let pid = Pid(self.next_process);
        self.next_process += 1;
        self.table.job_step(job, pid);
        if self.load_instruction(now, job, pid) {
            self.start_or_queue(now, pid);
        }
    }

    pub(super) fn start_or_queue(&mut self, now: Ts, pid: Pid) {
        if self.acts(pid) {
            return self.make_ready(now, pid);
        }
        let is_full = self.active_count() > self.config.multiprogramming;
        if is_full || !self.births.is_empty() {
            self.set_state(pid, ProcessState::Suspended(BlockReason::Child));
            self.births.push_back(pid);
        } else {
            self.make_ready(now, pid);
        }
    }

    pub(super) fn on_server_started(&mut self, job: JobId, node: String) {
        let live = self.flows.get_mut(&job).filter(|flow| flow.end.is_none());
        if live.is_some_and(|flow| !flow.servers.insert(node.clone())) {
            self.trace
                .push(TraceEvent::ServerStartedAgain { job, node });
        }
    }

    pub(super) fn end_job(&mut self, job: JobId, ok: bool, killed: bool, pid: Pid) {
        if let Some(flow) = self.flows.get_mut(&job) {
            flow.end = Some(JobEnd { ok, killed, pid });
            flow.execution.release_variables();
        }
        self.manager.job_gone(job);
        self.trace_end(job, pid, ok);
    }

    pub(super) fn trace_end(&mut self, job: JobId, pid: Pid, ok: bool) {
        self.trace.push(TraceEvent::JobFinished { job, pid, ok });
        let usage = self.table.usage(job);
        self.trace.push(TraceEvent::JobAccounted {
            job,
            tokens: usage.tokens,
            turns: usage.turns,
            calls: usage.calls,
            cost_micros: usage.cost_micros,
        });
    }

    pub(super) fn mark_killed(&mut self, job: JobId) {
        if let Some(flow) = self.flows.get_mut(&job) {
            flow.killed = true;
        }
    }

    pub fn job_leader(&self, job: JobId) -> Option<Pid> {
        self.flows
            .get(&job)
            .map(|flow| flow.leader)
            .or_else(|| self.refusals.get(&job).map(|refusal| refusal.pid))
    }

    pub fn job_end(&self, job: JobId) -> Option<JobEnd> {
        if let Some(refusal) = self.refusals.get(&job) {
            return Some(JobEnd {
                ok: false,
                killed: false,
                pid: refusal.pid,
            });
        }
        self.flows.get(&job).and_then(|flow| flow.end)
    }

    pub fn job_output(&self, job: JobId) -> Option<String> {
        if let Some(refusal) = self.refusals.get(&job) {
            return Some(refusal.reason.clone());
        }
        self.flows.get(&job)?.execution.output()
    }

    pub fn job_value(&self, job: JobId) -> Option<serde_json::Value> {
        self.flows.get(&job)?.execution.value()
    }

    pub fn process_program(&self, pid: Pid) -> Option<String> {
        let job = self.processes.get(&pid)?.job;
        self.flows.get(&job).map(|flow| flow.name.clone())
    }

    pub fn process_code(&self, pid: Pid) -> Option<u8> {
        self.processes.get(&pid).map(|pcb| pcb.code)
    }
}
