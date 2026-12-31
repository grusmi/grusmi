use std::collections::BTreeSet;

use grusmi_abi::flows::{Mark, Source, Taint};
use grusmi_abi::{
    Grant, MAX_NOTE_CHARS, MAX_PROGRAM_NOTES, Message, Note, Output, Pid, ToolCall, TraceEvent,
    Trust, Ts,
};

use super::Kernel;
use super::flow::Flow;
use crate::frame::data_frame;

const NOTES_HEADER: &str = "Notes you can read with sys_mem_read:";

pub(super) fn note_id(text: &str) -> &str {
    text.strip_prefix("note:").unwrap_or(text)
}

fn live_notes(notes: &[Note]) -> Vec<&Note> {
    let replaced: BTreeSet<&str> = notes
        .iter()
        .filter_map(|note| note.replaces.as_deref())
        .collect();
    notes
        .iter()
        .filter(|note| !replaced.contains(note.id.as_str()))
        .collect()
}

pub(super) fn origins_of(note: &Note) -> Taint {
    let mut origins = note.origins.clone();
    if origins.is_empty() || note.confidentiality > origins.confidentiality() {
        let mark = Mark::new(note.confidentiality, Trust::Untrusted);
        origins.add(Source::Unknown, mark);
    }
    origins
}

fn has_room(flow: &Flow, replaces: Option<&str>) -> bool {
    let kept: Vec<Note> = flow
        .notes
        .iter()
        .chain(flow.pending_notes.values())
        .cloned()
        .collect();
    let live = live_notes(&kept);
    live.len() < MAX_PROGRAM_NOTES || live.iter().any(|note| Some(note.id.as_str()) == replaces)
}

impl Kernel {
    pub(super) fn list_notes(&mut self, pid: Pid) {
        let Some(job) = self.processes.get(&pid).map(|pcb| pcb.job) else {
            return;
        };
        let addresses: Vec<String> = self
            .flows
            .get(&job)
            .map(|flow| live_notes(&flow.notes))
            .unwrap_or_default()
            .iter()
            .map(|note| format!("note:{}", note.id))
            .collect();
        if addresses.is_empty() {
            return;
        }
        let Some(task) = self
            .processes
            .get_mut(&pid)
            .and_then(|pcb| pcb.messages.last_mut())
            .and_then(|message| message.text.as_mut())
        else {
            return;
        };
        task.push_str(&format!("\n\n{NOTES_HEADER} {}", addresses.join(", ")));
    }

    pub(super) fn grants_tool(&self, pid: Pid, tool: &str) -> bool {
        self.processes
            .get(&pid)
            .is_some_and(|pcb| Grant::allows_tool(&pcb.grants, tool))
    }

    pub(super) fn read_note(&self, pid: Pid, address: &str) -> Option<(String, Taint)> {
        let job = self.processes.get(&pid)?.job;
        let id = note_id(address);
        let note = self
            .flows
            .get(&job)?
            .notes
            .iter()
            .find(|note| note.id == id)?;
        let source = format!("note:{}", note.id);
        Some((data_frame(&source, &note.text), origins_of(note)))
    }

    pub(super) fn sys_mem_write(&mut self, pid: Pid, call: ToolCall) {
        let text = call
            .arguments
            .get("text")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_owned();
        if text.trim().is_empty() {
            return self.reply(pid, call.id, "error: EINVAL: a note needs some text");
        }
        if text.chars().count() > MAX_NOTE_CHARS {
            let reason = format!("error: EINVAL: a note holds at most {MAX_NOTE_CHARS} characters");
            return self.reply(pid, call.id, reason);
        }
        let Some(job) = self.processes.get(&pid).map(|pcb| pcb.job) else {
            return;
        };
        let replaces = call
            .arguments
            .get("replaces")
            .and_then(|value| value.as_str())
            .map(|text| note_id(text).to_owned());
        let origins = self.origins_of(pid).at_rest();
        let Some(flow) = self.flows.get_mut(&job) else {
            return;
        };
        if let Some(old) = &replaces
            && !flow.notes.iter().any(|note| &note.id == old)
        {
            let reason = format!("error: EINVAL: there is no note `{old}` to replace");
            return self.reply(pid, call.id, reason);
        }
        if !has_room(flow, replaces.as_deref()) {
            let reason = format!(
                "error: ENOSPC: this program already keeps {MAX_PROGRAM_NOTES} notes; name one in `replaces`"
            );
            return self.reply(pid, call.id, reason);
        }
        let id = format!("{}-{}", job.0, flow.next_note);
        flow.next_note += 1;
        flow.pending_notes.insert(
            (pid, call.id.clone()),
            Note {
                id: id.clone(),
                text: text.clone(),
                confidentiality: origins.confidentiality(),
                origins,
                replaces: replaces.clone(),
            },
        );
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.pending_quick.insert(call.id.clone());
        }
        self.outputs.push(Output::WriteNote {
            pid,
            call_id: call.id,
            note: id,
            text,
            replaces,
        });
    }

    pub(super) fn on_note_written(&mut self, now: Ts, pid: Pid, call_id: &str) {
        let pending = self
            .processes
            .get(&pid)
            .filter(|pcb| pcb.pending_quick.contains(call_id))
            .map(|pcb| pcb.job)
            .and_then(|job| {
                let note = self
                    .flows
                    .get_mut(&job)?
                    .pending_notes
                    .remove(&(pid, call_id.to_owned()))?;
                Some((job, note))
            });
        let Some((job, note)) = pending else {
            self.trace.push(TraceEvent::StaleIgnored { pid });
            return;
        };
        let answer = format!("note:{} saved", note.id);
        if let Some(flow) = self.flows.get_mut(&job) {
            self.trace.push(TraceEvent::NoteSaved {
                job,
                pid,
                program: flow.name.clone(),
                owner: flow.owner,
                note: note.id.clone(),
                text: note.text.clone(),
                confidentiality: note.confidentiality,
                origins: note.origins.clone(),
                replaces: note.replaces.clone(),
            });
            flow.notes.push(note);
        }
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.pending_quick.remove(call_id);
            pcb.messages.push(Message::tool(call_id, answer));
        }
        self.maybe_close_turn(now, pid);
    }
}
