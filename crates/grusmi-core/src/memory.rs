use grusmi_abi::{Message, Pid, Role, SYS_MEM_READ, ToolCall};
use serde_json::{Value, json};

use crate::context::message_tokens;
use crate::frame::{data_frame, has_frame};

pub const STUB_EDGE: usize = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageState {
    Resident,
    Evicted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageKind {
    Result,
    Message,
}

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub(crate) address: String,
    pub(crate) state: PageState,
    pub(crate) last_used: u32,
    pub(crate) has_returned: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Memory {
    pub(crate) entries: Vec<Entry>,
    pub(crate) next: u64,
    pub(crate) turns: u32,
    pub(crate) faults: u32,
    pub(crate) phase: Option<usize>,
}

pub(crate) fn wanted_page(call: &ToolCall) -> &str {
    call.arguments
        .get("address")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

pub fn page_kind(message: &Message) -> PageKind {
    if message.role == Role::Tool {
        PageKind::Result
    } else {
        PageKind::Message
    }
}

pub fn page_content(message: &Message) -> String {
    let mut parts: Vec<String> = message.text.iter().cloned().collect();
    parts.extend(
        message
            .tool_calls
            .iter()
            .map(|call| format!("call {} {}", call.name, call.arguments)),
    );
    parts.join("\n")
}

pub fn stub_text(address: &str, content: &str) -> String {
    let short = format!(
        "EVICTED PAGE {address} ({} bytes). Call {SYS_MEM_READ} with address \"{address}\" to see it.",
        content.len()
    );
    let chars: Vec<char> = content.chars().collect();
    if chars.len() <= 2 * STUB_EDGE || has_frame(content) {
        return short;
    }
    let head: String = chars[..STUB_EDGE].iter().collect();
    let tail: String = chars[chars.len() - STUB_EDGE..].iter().collect();
    let omitted = chars.len() - 2 * STUB_EDGE;
    let preview = data_frame(
        &format!("page {address}"),
        &format!("{head}\n--- {omitted} characters omitted ---\n{tail}"),
    );
    let explicit = format!(
        "EVICTED PAGE {address} ({} bytes). Only the first and last {STUB_EDGE} characters are shown below; the {omitted} characters in between are NOT shown and may contain what you need.\n{preview}\nBefore answering anything about this page, call {SYS_MEM_READ} with address \"{address}\" to get the whole content.",
        content.len()
    );
    if explicit.chars().count() < chars.len() {
        explicit
    } else {
        short
    }
}

pub fn stub_message(message: &Message, address: &str) -> Message {
    let text = stub_text(address, &page_content(message));
    match &message.tool_call_id {
        Some(call_id) => Message::tool(call_id.clone(), text),
        None => {
            let calls = message
                .tool_calls
                .iter()
                .cloned()
                .map(|mut call| {
                    call.arguments = json!({ "evicted": address });
                    call
                })
                .collect();
            Message::assistant(Some(text), calls)
        }
    }
}

impl Memory {
    pub(crate) fn sync(&mut self, pid: Pid, messages: &[Message]) {
        for message in &messages[self.entries.len().min(messages.len())..] {
            let prefix = match page_kind(message) {
                PageKind::Result => "result",
                PageKind::Message => "msg",
            };
            self.entries.push(Entry {
                address: format!("{prefix}:{}:{}", pid.0, self.next),
                state: PageState::Resident,
                last_used: self.turns,
                has_returned: false,
            });
            self.next += 1;
        }
    }

    pub(crate) fn inherited(&self) -> Memory {
        Memory {
            turns: 0,
            faults: 0,
            phase: None,
            ..self.clone()
        }
    }

    pub(crate) fn state(&self, index: usize) -> PageState {
        self.entries
            .get(index)
            .map_or(PageState::Resident, |entry| entry.state)
    }

    pub(crate) fn pinned(&self, messages: &[Message], index: usize) -> bool {
        let last_reply = messages
            .iter()
            .rposition(|message| message.role == Role::Assistant);
        index == 0
            || messages
                .get(index)
                .is_some_and(|message| message.role == Role::User || message.role == Role::System)
            || last_reply.is_none_or(|last| index >= last)
    }

    pub(crate) fn has_outside(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.state != PageState::Resident)
    }

    pub(crate) fn find(&self, address: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.address == address)
    }

    pub(crate) fn takes_its_free_return(&mut self, address: &str) -> bool {
        let free = self
            .entries
            .iter_mut()
            .find(|entry| entry.address == address)
            .filter(|entry| entry.state != PageState::Resident && !entry.has_returned);
        free.is_some_and(|entry| !std::mem::replace(&mut entry.has_returned, true))
    }

    pub(crate) fn view(&self, messages: &[Message]) -> Vec<Message> {
        messages
            .iter()
            .enumerate()
            .map(|(index, message)| match self.entries.get(index) {
                Some(entry) if entry.state == PageState::Evicted => {
                    stub_message(message, &entry.address)
                }
                _ => message.clone(),
            })
            .collect()
    }

    pub(crate) fn stub_tokens(&self, messages: &[Message], index: usize) -> u64 {
        match (messages.get(index), self.entries.get(index)) {
            (Some(message), Some(entry)) => message_tokens(&stub_message(message, &entry.address)),
            _ => 0,
        }
    }
}
