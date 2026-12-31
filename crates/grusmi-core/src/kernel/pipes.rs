use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::{BlockReason, Pid, ToolCall, TraceEvent, Ts};
use serde_json::Value;

use super::Kernel;
use crate::frame::data_frame;
use crate::ipc::{
    DEFAULT_CAPACITY, End, Event, MAX_CAPACITY, MAX_MESSAGE_BYTES, Message, PipeId, Received,
    Refused, Sent,
};
use crate::process::{Life, Wait, Waits};

const DEFAULT_PIPE_SECS: u64 = 300;
const MAX_PIPE_SECS: u64 = 3_600;
const EPIPE: &str = "error: EPIPE: no reader is left on this pipe";
const END_OF_PIPE: &str = "end of pipe";

fn describe(message: &Message) -> String {
    format!(
        "message from agent {} (job {})\n{}",
        message.from.0,
        message.job.0,
        data_frame(&format!("agent {}", message.from.0), &message.text)
    )
}

fn number(arguments: &Value, name: &str) -> Result<Option<u64>, String> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("`{name}` must be a non-negative integer")),
    }
}

fn descriptor(arguments: &Value) -> Result<u32, String> {
    let fd = number(arguments, "fd")?.ok_or_else(|| "`fd` is required".to_owned())?;
    u32::try_from(fd).map_err(|_| "`fd` is too large".to_owned())
}

fn timeout(arguments: &Value) -> Result<u64, String> {
    Ok(number(arguments, "timeout_secs")?
        .unwrap_or(DEFAULT_PIPE_SECS)
        .min(MAX_PIPE_SECS))
}

fn text(arguments: &Value, name: &str) -> Result<String, String> {
    arguments
        .get(name)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("`{name}` is required"))
}

impl Kernel {
    pub(super) fn process_of(&self, pid: Pid) -> Pid {
        self.table.info(pid).map_or(pid, |info| info.tgid)
    }

    fn pipe_wait(&self, pipe: PipeId, end: End, processes: &BTreeSet<Pid>) -> Wait {
        let peers = self
            .table
            .processes()
            .into_iter()
            .filter(|info| info.life == Life::Alive && processes.contains(&info.tgid))
            .map(|info| info.pid)
            .collect();
        Wait::Pipe {
            pipe: pipe.0,
            receiving: end == End::Read,
            peers,
        }
    }

    pub(super) fn pipe_waits(&self) -> BTreeMap<Pid, Wait> {
        self.ipc
            .waits()
            .into_iter()
            .map(|wait| {
                let pipe = self.pipe_wait(wait.pipe, wait.end, &wait.peers);
                (wait.pid, pipe)
            })
            .collect()
    }

    pub(super) fn waits(&self) -> Waits {
        let mut waits = self.table.waits();
        waits.extend(self.pipe_waits());
        waits
    }

    fn would_block(&self, pid: Pid, pipe: PipeId, end: End) -> Option<String> {
        let other = match end {
            End::Read => End::Write,
            End::Write => End::Read,
        };
        let wait = self.pipe_wait(pipe, end, &self.ipc.holders(pipe, other));
        self.manager.would_deadlock(pid, &wait, &self.waits())
    }

    fn refuse_deadlock(&mut self, pid: Pid, call_id: String, name: &str, cycle: &str) {
        self.trace.push(TraceEvent::WaitDeadlock {
            pid,
            wait: name.to_owned(),
        });
        self.reply(
            pid,
            call_id,
            format!("error: EDEADLK: waiting would deadlock: {cycle}"),
        );
    }

    pub(super) fn sys_pipe(&mut self, pid: Pid, call: ToolCall) {
        let capacity = match number(&call.arguments, "capacity") {
            Ok(None) => DEFAULT_CAPACITY,
            Ok(Some(capacity)) if (1..=u64::from(MAX_CAPACITY)).contains(&capacity) => {
                capacity as u32
            }
            Ok(Some(_)) => {
                return self.reply(
                    pid,
                    call.id,
                    format!("error: EINVAL: `capacity` must be between 1 and {MAX_CAPACITY}"),
                );
            }
            Err(reason) => return self.reply(pid, call.id, format!("error: EINVAL: {reason}")),
        };
        let (read, write) = self.ipc.pipe(self.process_of(pid), capacity);
        self.reply(
            pid,
            call.id,
            format!("pipe: read fd {read}, write fd {write}"),
        );
    }

    pub(super) fn sys_close(&mut self, now: Ts, pid: Pid, call: ToolCall) {
        let fd = match descriptor(&call.arguments) {
            Ok(fd) => fd,
            Err(reason) => return self.reply(pid, call.id, format!("error: EINVAL: {reason}")),
        };
        match self.ipc.close(self.process_of(pid), fd) {
            Ok(events) => {
                self.reply(pid, call.id, "closed");
                self.pipe_events(now, events);
                self.recheck_pipes(now);
            }
            Err(_) => self.reply(pid, call.id, format!("error: EBADF: fd {fd} is not open")),
        }
    }

    pub(super) fn sys_send(&mut self, now: Ts, pid: Pid, call: ToolCall) {
        let Some(job) = self.processes.get(&pid).map(|pcb| pcb.job) else {
            return;
        };
        let parsed = descriptor(&call.arguments).and_then(|fd| {
            let message = text(&call.arguments, "message")?;
            Ok((fd, message, timeout(&call.arguments)?))
        });
        let (fd, text, secs) = match parsed {
            Ok(parsed) => parsed,
            Err(reason) => return self.reply(pid, call.id, format!("error: EINVAL: {reason}")),
        };
        let process = self.process_of(pid);
        let message = Message {
            from: pid,
            job,
            text,
            origins: self.origins_of(pid),
        };
        match self.ipc.send(process, fd, message.clone()) {
            Err(Refused::BadFd(_)) => self.reply(
                pid,
                call.id,
                format!("error: EBADF: fd {fd} is not open for writing"),
            ),
            Err(Refused::TooLarge(_)) => self.reply(
                pid,
                call.id,
                format!("error: EMSGSIZE: messages are limited to {MAX_MESSAGE_BYTES} bytes"),
            ),
            Ok((Sent::Sent, events)) => {
                self.reply(pid, call.id, "sent");
                self.pipe_events(now, events);
            }
            Ok((Sent::Broken, _)) => self.reply(pid, call.id, EPIPE),
            Ok((Sent::Full, _)) if secs == 0 => {
                self.reply(pid, call.id, "error: EAGAIN: the pipe is full");
            }
            Ok((Sent::Full, _)) => {
                if self.blocked(pid) {
                    return self.put_off(pid, call.id);
                }
                let Some(pipe) = self.ipc.pipe_of(process, fd) else {
                    return;
                };
                if let Some(cycle) = self.would_block(pid, pipe, End::Write) {
                    return self.refuse_deadlock(pid, call.id, "sys_send", &cycle);
                }
                if self.ipc.park(pid, process, fd, Some(message)).is_ok() {
                    self.park_process(now, pid, call.id, secs);
                }
            }
        }
    }

    pub(super) fn sys_recv(&mut self, now: Ts, pid: Pid, call: ToolCall) {
        let parsed = descriptor(&call.arguments).and_then(|fd| Ok((fd, timeout(&call.arguments)?)));
        let (fd, secs) = match parsed {
            Ok(parsed) => parsed,
            Err(reason) => return self.reply(pid, call.id, format!("error: EINVAL: {reason}")),
        };
        let process = self.process_of(pid);
        match self.ipc.recv(process, fd) {
            Err(_) => self.reply(
                pid,
                call.id,
                format!("error: EBADF: fd {fd} is not open for reading"),
            ),
            Ok((Received::Message(message), events)) => {
                self.bring(pid, &message.origins);
                self.reply(pid, call.id, describe(&message));
                self.pipe_events(now, events);
            }
            Ok((Received::Ended, _)) => self.reply(pid, call.id, END_OF_PIPE),
            Ok((Received::Empty, _)) if secs == 0 => {
                self.reply(pid, call.id, "error: EAGAIN: the pipe is empty");
            }
            Ok((Received::Empty, _)) => {
                if self.blocked(pid) {
                    return self.put_off(pid, call.id);
                }
                let Some(pipe) = self.ipc.pipe_of(process, fd) else {
                    return;
                };
                if let Some(cycle) = self.would_block(pid, pipe, End::Read) {
                    return self.refuse_deadlock(pid, call.id, "sys_recv", &cycle);
                }
                if self.ipc.park(pid, process, fd, None).is_ok() {
                    self.park_process(now, pid, call.id, secs);
                }
            }
        }
    }

    fn blocked(&self, pid: Pid) -> bool {
        self.processes
            .get(&pid)
            .is_some_and(|pcb| pcb.blocking.is_some())
    }

    fn park_process(&mut self, now: Ts, pid: Pid, call_id: String, secs: u64) {
        self.block_on(pid, call_id, BlockReason::Pipe, secs);
        self.arm_wait(now, pid, secs);
    }

    pub(super) fn pipe_events(&mut self, now: Ts, events: Vec<Event>) {
        for event in events {
            match event {
                Event::Delivered { pid, message } => {
                    self.bring(pid, &message.origins);
                    self.answer_block(now, pid, describe(&message));
                }
                Event::Ended { pid } => self.answer_block(now, pid, END_OF_PIPE.to_owned()),
                Event::Accepted { pid } => self.answer_block(now, pid, "sent".to_owned()),
                Event::Broken { pid } => self.answer_block(now, pid, EPIPE.to_owned()),
            }
        }
    }

    pub(super) fn recheck_pipes(&mut self, now: Ts) {
        let waiting: Vec<Pid> = self.ipc.waits().iter().map(|wait| wait.pid).collect();
        for pid in waiting {
            let Some((pipe, end)) = self.ipc.waiting_on(pid) else {
                continue;
            };
            let Some(cycle) = self.would_block(pid, pipe, end) else {
                continue;
            };
            self.ipc.cancel(pid);
            let name = match end {
                End::Read => "sys_recv",
                End::Write => "sys_send",
            };
            self.trace.push(TraceEvent::WaitDeadlock {
                pid,
                wait: name.to_owned(),
            });
            self.answer_block(
                now,
                pid,
                format!("error: EDEADLK: waiting would deadlock: {cycle}"),
            );
        }
    }

    pub(super) fn pipe_timed_out(&mut self, now: Ts, pid: Pid, secs: u64) -> bool {
        let Some((_, end)) = self.ipc.waiting_on(pid) else {
            return false;
        };
        self.ipc.cancel(pid);
        let text = match end {
            End::Read => format!("error: ETIMEDOUT: no message arrived within {secs} s"),
            End::Write => format!("error: ETIMEDOUT: the pipe stayed full for {secs} s"),
        };
        self.answer_block(now, pid, text);
        true
    }

    pub(super) fn close_descriptors(&mut self, now: Ts, pid: Pid) {
        self.ipc.cancel(pid);
        if self.process_of(pid) != pid {
            return;
        }
        let events = self.ipc.exit(pid);
        self.pipe_events(now, events);
    }
}
