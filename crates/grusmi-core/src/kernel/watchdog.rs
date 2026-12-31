use std::collections::{BTreeMap, BTreeSet};
use std::mem;

use grusmi_abi::device::OpClass;
use grusmi_abi::{FailReason, JobId, Message, Pid, Role, SYS_MEM_READ, TraceEvent, Ts};
use serde_json::{Value, json};

use super::Kernel;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

pub fn call_digest(name: &str, arguments: &Value, result: &str) -> u64 {
    json!([name, arguments, result])
        .to_string()
        .bytes()
        .fold(FNV_OFFSET, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME)
        })
}

pub(super) struct Warning {
    pub(super) by_call: String,
    pub(super) by_format: String,
}

fn stall_warning(turns: u32) -> Warning {
    let stalled = format!(
        "WATCHDOG: your last {turns} turns repeated earlier calls with the same results. Change your approach, or"
    );
    Warning {
        by_call: format!("{stalled} call sys_exit with what you have."),
        by_format: format!("{stalled} answer with what you have."),
    }
}

struct Repeatable {
    id: String,
    op: String,
    digest: u64,
}

fn last_turn_calls(messages: &[Message]) -> Vec<Repeatable> {
    let Some(start) = messages
        .iter()
        .rposition(|message| message.role == Role::Assistant)
    else {
        return Vec::new();
    };
    let results: BTreeMap<&str, &str> = messages[start + 1..]
        .iter()
        .filter(|message| message.role == Role::Tool)
        .filter_map(|message| {
            Some((
                message.tool_call_id.as_deref()?,
                message.text.as_deref().unwrap_or_default(),
            ))
        })
        .collect();
    messages[start]
        .tool_calls
        .iter()
        .map(|call| {
            let result = results.get(call.id.as_str()).copied().unwrap_or_default();
            Repeatable {
                id: call.id.clone(),
                op: call.name.clone(),
                digest: call_digest(&call.name, &call.arguments, result),
            }
        })
        .collect()
}

impl Kernel {
    pub(super) fn watch_turn(&mut self, now: Ts, pid: Pid) -> bool {
        if self.has_spent_its_actions(pid) {
            return true;
        }
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return true;
        };
        let answered = mem::take(&mut pcb.watch.answered);
        let Some(limit) = self.config.stall_after else {
            return true;
        };
        if !pcb.watch.pending {
            return true;
        }
        pcb.watch.pending = false;
        let calls = last_turn_calls(&pcb.messages);
        let mut progressed = false;
        for call in &calls {
            progressed |= pcb.watch.seen.insert(call.digest);
        }
        if progressed {
            pcb.watch.stalled = 0;
            return true;
        }
        if self.is_agent(pid) && self.only_look(&calls, &answered) {
            return true;
        }
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return true;
        };
        pcb.watch.stalled += 1;
        if pcb.watch.stalled >= limit.saturating_mul(2) {
            self.fail(now, pid, FailReason::Stalled);
            return false;
        }
        if pcb.watch.stalled == limit {
            pcb.watch.warn = true;
            self.trace.push(TraceEvent::Stalled { pid });
        }
        true
    }

    pub(super) fn found_an_answer(&mut self, pid: Pid, call_id: &str) {
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.watch.answered.insert(call_id.to_owned());
        }
    }

    fn only_look(&self, calls: &[Repeatable], answered: &BTreeSet<String>) -> bool {
        let looks = |call: &Repeatable| {
            let tool = self.tools.get(&call.op);
            let observes = tool.is_some_and(|tool| tool.class == OpClass::Observe);
            answered.contains(&call.id) && (observes || call.op == SYS_MEM_READ)
        };
        !calls.is_empty() && calls.iter().all(looks)
    }

    pub(super) fn take_stall_warning(&mut self, pid: Pid) -> Option<Warning> {
        let limit = self.config.stall_after?;
        let pcb = self.processes.get_mut(&pid)?;
        if !pcb.watch.warn {
            return None;
        }
        pcb.watch.warn = false;
        Some(stall_warning(limit))
    }

    pub fn job_stalled(&self, job: JobId) -> bool {
        self.processes
            .values()
            .any(|pcb| pcb.job == job && self.process_stalled(pcb.id))
    }

    pub fn process_stalled(&self, pid: Pid) -> bool {
        let Some(limit) = self.config.stall_after else {
            return false;
        };
        self.processes
            .get(&pid)
            .is_some_and(|pcb| !pcb.state.is_final() && pcb.watch.stalled >= limit)
    }
}
