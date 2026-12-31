use std::collections::{BTreeMap, BTreeSet, VecDeque};

use grusmi_abi::exe::Capability;
use grusmi_abi::flows::{Taint, Written};
use grusmi_abi::{
    Action, ActionOutcome, BlockReason, Confidentiality, CoreId, Feature, Grant, JobId, Message,
    Pid, Prefer, ProcessState, TimerId, ToolCall, Ts, TurnId,
};

use crate::ending::Closing;
use crate::kernel::{Contract, Place};
use crate::memory::{Memory, PageState};

pub(crate) struct Approval {
    pub(crate) call: ToolCall,
    pub(crate) resolved: Option<String>,
    pub(crate) timer: Option<TimerId>,
    pub(crate) rule: Option<String>,
    pub(crate) otherwise: Action,
    pub(crate) repeats: Option<u64>,
}

pub(crate) struct Misfit {
    pub(crate) text: String,
    pub(crate) is_quoted: bool,
}

impl Misfit {
    pub(crate) fn said_by_the_kernel(text: String) -> Misfit {
        Misfit {
            text,
            is_quoted: false,
        }
    }

    pub(crate) fn said_by_the_provider(text: String) -> Misfit {
        Misfit {
            text,
            is_quoted: true,
        }
    }
}

pub(crate) struct Act {
    pub(crate) call: ToolCall,
    pub(crate) line: u32,
    pub(crate) written: Written,
    pub(crate) resolving: bool,
    pub(crate) outcome: Option<String>,
}

pub(crate) struct Interrupted {
    pub(crate) call: ToolCall,
    pub(crate) call_seq: u64,
    pub(crate) resolved: Option<String>,
}

pub(crate) struct Blocking {
    pub(crate) call_id: String,
    pub(crate) reason: BlockReason,
    pub(crate) question: Option<String>,
    pub(crate) done: bool,
    pub(crate) timeout_secs: u64,
}

pub(crate) struct Quota {
    pub(crate) actions: Option<u32>,
    pub(crate) minutes: Option<u32>,
    pub(crate) messages: u32,
    pub(crate) used: u32,
    pub(crate) sent: u32,
    pub(crate) timer: Option<TimerId>,
}

pub(crate) struct Allowance {
    pub(crate) owner: Pid,
    pub(crate) warned: bool,
    pub(crate) closing: bool,
    pub(crate) open: BTreeMap<String, OpenAction>,
}

pub(crate) struct OpenAction {
    pub(crate) op: String,
    pub(crate) target: String,
    pub(crate) confidentiality: Confidentiality,
    pub(crate) has_started: bool,
    pub(crate) outcome: ActionOutcome,
}

pub(crate) struct Expected {
    pub(crate) origins: Taint,
    pub(crate) place: Place,
}

#[derive(Default)]
pub(crate) struct Watch {
    pub(crate) seen: BTreeSet<u64>,
    pub(crate) answered: BTreeSet<String>,
    pub(crate) stalled: u32,
    pub(crate) pending: bool,
    pub(crate) warn: bool,
}

pub(crate) struct Rewording {
    pub(crate) from: usize,
    pub(crate) text: String,
}

pub(crate) struct Pcb {
    pub(crate) id: Pid,
    pub(crate) job: JobId,
    pub(crate) state: ProcessState,
    pub(crate) domain: Option<usize>,
    pub(crate) requires: Vec<Feature>,
    pub(crate) messages: Vec<Message>,
    pub(crate) by_format: BTreeMap<usize, Rewording>,
    pub(crate) tokens: u64,
    pub(crate) turn: Option<TurnId>,
    pub(crate) turns_in_quantum: u32,
    pub(crate) last_core: Option<CoreId>,
    pub(crate) last_turn_end: Option<Ts>,
    pub(crate) prefer: Prefer,
    pub(crate) ready_since: Ts,
    pub(crate) not_before: Ts,
    pub(crate) retries: u32,
    pub(crate) pending_quick: BTreeSet<String>,
    pub(crate) blocking: Option<Blocking>,
    pub(crate) suspend_timer: Option<TimerId>,
    pub(crate) result: Option<String>,
    pub(crate) grants: Vec<Grant>,
    pub(crate) can: Vec<Capability>,
    pub(crate) acquire_timer: Option<TimerId>,
    pub(crate) wait_timer: Option<TimerId>,
    pub(crate) code: u8,
    pub(crate) watch: Watch,
    pub(crate) approval: Option<Approval>,
    pub(crate) approved: Option<Approval>,
    pub(crate) interrupted: VecDeque<Interrupted>,
    pub(crate) operator_timer: Option<TimerId>,
    pub(crate) memory: Memory,
    pub(crate) origins: Taint,
    pub(crate) bringing: BTreeMap<String, Expected>,
    pub(crate) contract: Contract,
    pub(crate) call_seq: u64,
    pub(crate) started: Ts,
    pub(crate) cost_micros: u64,
    pub(crate) act: Option<Act>,
    pub(crate) allowance: Option<Allowance>,
    pub(crate) refused_by: BTreeMap<CoreId, Option<u64>>,
    pub(crate) misfit: Option<Misfit>,
}

impl Pcb {
    pub(crate) fn new(
        id: Pid,
        job: JobId,
        requires: Vec<Feature>,
        messages: Vec<Message>,
        contract: Contract,
        now: Ts,
    ) -> Pcb {
        Pcb {
            id,
            job,
            state: ProcessState::New,
            domain: None,
            requires,
            messages,
            by_format: BTreeMap::new(),
            tokens: 0,
            turn: None,
            turns_in_quantum: 0,
            last_core: None,
            last_turn_end: None,
            prefer: Prefer::Cheap,
            ready_since: now,
            not_before: now,
            retries: 0,
            pending_quick: BTreeSet::new(),
            blocking: None,
            suspend_timer: None,
            result: None,
            grants: Vec::new(),
            can: Vec::new(),
            acquire_timer: None,
            wait_timer: None,
            code: 0,
            watch: Watch::default(),
            approval: None,
            approved: None,
            interrupted: VecDeque::new(),
            operator_timer: None,
            memory: Memory::default(),
            origins: Taint::default(),
            bringing: BTreeMap::new(),
            contract,
            call_seq: 0,
            started: now,
            cost_micros: 0,
            act: None,
            allowance: None,
            refused_by: BTreeMap::new(),
            misfit: None,
        }
    }

    pub(crate) fn say(&mut self, message: Message, by_format: String) {
        let rewording = Rewording {
            from: 0,
            text: by_format,
        };
        self.by_format.insert(self.messages.len(), rewording);
        self.messages.push(message);
    }

    pub(crate) fn release_conversation(&mut self) {
        self.messages = Vec::new();
        self.by_format = BTreeMap::new();
        self.memory.entries = Vec::new();
        self.watch = Watch::default();
        if let Some(act) = &mut self.act {
            act.call.arguments = serde_json::Value::Null;
            act.written = Written::default();
            act.outcome = None;
        }
    }

    pub(crate) fn view(&self, closing: Closing) -> Vec<Message> {
        let mut messages = self.memory.view(&self.messages);
        if closing == Closing::Call {
            return messages;
        }
        for (index, rewording) in &self.by_format {
            if self.memory.state(*index) == PageState::Resident
                && let Some(text) = messages
                    .get_mut(*index)
                    .and_then(|message| message.text.as_mut())
            {
                text.truncate(rewording.from);
                text.push_str(&rewording.text);
            }
        }
        messages
    }

    pub(crate) fn next_call_seq(&mut self) -> u64 {
        let seq = self.call_seq;
        self.call_seq += 1;
        seq
    }
}
