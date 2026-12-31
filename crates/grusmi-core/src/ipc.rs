use std::collections::{BTreeMap, BTreeSet, VecDeque};

use grusmi_abi::flows::Taint;
use grusmi_abi::{JobId, Pid};

pub const MAX_MESSAGE_BYTES: usize = 8192;
pub const DEFAULT_CAPACITY: u32 = 16;
pub const MAX_CAPACITY: u32 = 256;
const FIRST_FD: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PipeId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Read,
    Write,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub from: Pid,
    pub job: JobId,
    pub text: String,
    pub origins: Taint,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    BadFd(u32),
    TooLarge(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Received {
    Message(Message),
    Ended,
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    Sent,
    Broken,
    Full,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Delivered { pid: Pid, message: Message },
    Ended { pid: Pid },
    Accepted { pid: Pid },
    Broken { pid: Pid },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipeWait {
    pub pid: Pid,
    pub pipe: PipeId,
    pub end: End,
    pub peers: BTreeSet<Pid>,
}

struct Pipe {
    capacity: usize,
    buffer: VecDeque<Message>,
    readers: u32,
    writers: u32,
}

impl Pipe {
    fn ends(&mut self, end: End) -> &mut u32 {
        match end {
            End::Read => &mut self.readers,
            End::Write => &mut self.writers,
        }
    }
}

struct Waiting {
    pipe: PipeId,
    order: u64,
    message: Option<Message>,
}

#[derive(Default)]
pub struct Ipc {
    pipes: BTreeMap<PipeId, Pipe>,
    tables: BTreeMap<Pid, BTreeMap<u32, (PipeId, End)>>,
    waiting: BTreeMap<Pid, Waiting>,
    next_pipe: u64,
    next_order: u64,
}

impl Ipc {
    fn install(&mut self, process: Pid, pipe: PipeId, end: End) -> u32 {
        let table = self.tables.entry(process).or_default();
        let fd = (FIRST_FD..)
            .find(|fd| !table.contains_key(fd))
            .unwrap_or(FIRST_FD);
        table.insert(fd, (pipe, end));
        if let Some(entry) = self.pipes.get_mut(&pipe) {
            *entry.ends(end) += 1;
        }
        fd
    }

    pub fn pipe(&mut self, process: Pid, capacity: u32) -> (u32, u32) {
        let id = PipeId(self.next_pipe);
        self.next_pipe += 1;
        self.pipes.insert(
            id,
            Pipe {
                capacity: capacity.max(1) as usize,
                buffer: VecDeque::new(),
                readers: 0,
                writers: 0,
            },
        );
        let read = self.install(process, id, End::Read);
        let write = self.install(process, id, End::Write);
        (read, write)
    }

    pub fn pipe_of(&self, process: Pid, fd: u32) -> Option<PipeId> {
        self.tables
            .get(&process)
            .and_then(|table| table.get(&fd))
            .map(|(pipe, _)| *pipe)
    }

    fn descriptor(&self, process: Pid, fd: u32, end: End) -> Result<PipeId, Refused> {
        match self.tables.get(&process).and_then(|table| table.get(&fd)) {
            Some((pipe, found)) if *found == end => Ok(*pipe),
            _ => Err(Refused::BadFd(fd)),
        }
    }

    fn first_waiting(&self, pipe: PipeId, sending: bool) -> Option<Pid> {
        self.waiting
            .iter()
            .filter(|(_, waiting)| waiting.pipe == pipe && waiting.message.is_some() == sending)
            .min_by_key(|(_, waiting)| waiting.order)
            .map(|(pid, _)| *pid)
    }

    pub fn send(
        &mut self,
        process: Pid,
        fd: u32,
        message: Message,
    ) -> Result<(Sent, Vec<Event>), Refused> {
        let pipe = self.descriptor(process, fd, End::Write)?;
        if message.text.len() > MAX_MESSAGE_BYTES {
            return Err(Refused::TooLarge(message.text.len()));
        }
        let Some(entry) = self.pipes.get(&pipe) else {
            return Err(Refused::BadFd(fd));
        };
        if entry.readers == 0 {
            return Ok((Sent::Broken, Vec::new()));
        }
        if let Some(receiver) = self.first_waiting(pipe, false) {
            self.waiting.remove(&receiver);
            return Ok((
                Sent::Sent,
                vec![Event::Delivered {
                    pid: receiver,
                    message,
                }],
            ));
        }
        let Some(entry) = self.pipes.get_mut(&pipe) else {
            return Err(Refused::BadFd(fd));
        };
        if entry.buffer.len() >= entry.capacity {
            return Ok((Sent::Full, Vec::new()));
        }
        entry.buffer.push_back(message);
        Ok((Sent::Sent, Vec::new()))
    }

    pub fn recv(&mut self, process: Pid, fd: u32) -> Result<(Received, Vec<Event>), Refused> {
        let pipe = self.descriptor(process, fd, End::Read)?;
        let sender = self.first_waiting(pipe, true);
        let Some(entry) = self.pipes.get_mut(&pipe) else {
            return Err(Refused::BadFd(fd));
        };
        let Some(message) = entry.buffer.pop_front() else {
            if entry.writers == 0 {
                return Ok((Received::Ended, Vec::new()));
            }
            return Ok((Received::Empty, Vec::new()));
        };
        let mut events = Vec::new();
        if let Some(sender) = sender
            && let Some(waiting) = self.waiting.remove(&sender)
            && let Some(queued) = waiting.message
        {
            entry.buffer.push_back(queued);
            events.push(Event::Accepted { pid: sender });
        }
        Ok((Received::Message(message), events))
    }

    pub fn park(
        &mut self,
        pid: Pid,
        process: Pid,
        fd: u32,
        message: Option<Message>,
    ) -> Result<(), Refused> {
        let end = if message.is_some() {
            End::Write
        } else {
            End::Read
        };
        let pipe = self.descriptor(process, fd, end)?;
        let order = self.next_order;
        self.next_order += 1;
        self.waiting.insert(
            pid,
            Waiting {
                pipe,
                order,
                message,
            },
        );
        Ok(())
    }

    pub fn cancel(&mut self, pid: Pid) -> bool {
        self.waiting.remove(&pid).is_some()
    }

    pub fn waiting_on(&self, pid: Pid) -> Option<(PipeId, End)> {
        self.waiting.get(&pid).map(|waiting| {
            let end = if waiting.message.is_some() {
                End::Write
            } else {
                End::Read
            };
            (waiting.pipe, end)
        })
    }

    pub fn inherit(&mut self, parent: Pid, child: Pid) {
        let Some(table) = self.tables.get(&parent).cloned() else {
            return;
        };
        for (pipe, end) in table.values() {
            if let Some(entry) = self.pipes.get_mut(pipe) {
                *entry.ends(*end) += 1;
            }
        }
        self.tables.insert(child, table);
    }

    fn release(&mut self, pipe: PipeId, end: End) -> Vec<Event> {
        let Some(entry) = self.pipes.get_mut(&pipe) else {
            return Vec::new();
        };
        let left = entry.ends(end);
        *left = left.saturating_sub(1);
        let (readers, writers) = (entry.readers, entry.writers);
        let mut events = Vec::new();
        if end == End::Write && writers == 0 {
            let receivers: Vec<Pid> = self
                .waiting
                .iter()
                .filter(|(_, waiting)| waiting.pipe == pipe && waiting.message.is_none())
                .map(|(pid, _)| *pid)
                .collect();
            for pid in receivers {
                self.waiting.remove(&pid);
                events.push(Event::Ended { pid });
            }
        }
        if end == End::Read && readers == 0 {
            let senders: Vec<Pid> = self
                .waiting
                .iter()
                .filter(|(_, waiting)| waiting.pipe == pipe && waiting.message.is_some())
                .map(|(pid, _)| *pid)
                .collect();
            for pid in senders {
                self.waiting.remove(&pid);
                events.push(Event::Broken { pid });
            }
        }
        if readers == 0 && writers == 0 {
            self.pipes.remove(&pipe);
        }
        events
    }

    pub fn close(&mut self, process: Pid, fd: u32) -> Result<Vec<Event>, Refused> {
        let (pipe, end) = self
            .tables
            .get_mut(&process)
            .and_then(|table| table.remove(&fd))
            .ok_or(Refused::BadFd(fd))?;
        Ok(self.release(pipe, end))
    }

    pub fn exit(&mut self, process: Pid) -> Vec<Event> {
        let Some(table) = self.tables.remove(&process) else {
            return Vec::new();
        };
        table
            .into_values()
            .flat_map(|(pipe, end)| self.release(pipe, end))
            .collect()
    }

    pub fn holders(&self, pipe: PipeId, end: End) -> BTreeSet<Pid> {
        self.tables
            .iter()
            .filter(|(_, table)| {
                table
                    .values()
                    .any(|(held, found)| *held == pipe && *found == end)
            })
            .map(|(process, _)| *process)
            .collect()
    }

    pub fn waits(&self) -> Vec<PipeWait> {
        self.waiting
            .iter()
            .map(|(pid, waiting)| {
                let end = if waiting.message.is_some() {
                    End::Write
                } else {
                    End::Read
                };
                let other = match end {
                    End::Read => End::Write,
                    End::Write => End::Read,
                };
                PipeWait {
                    pid: *pid,
                    pipe: waiting.pipe,
                    end,
                    peers: self.holders(waiting.pipe, other),
                }
            })
            .collect()
    }

    pub fn check(&self) -> Result<(), String> {
        for (id, pipe) in &self.pipes {
            let count = |end: End| {
                self.tables
                    .values()
                    .flat_map(|table| table.values())
                    .filter(|(held, found)| held == id && *found == end)
                    .count() as u32
            };
            if count(End::Read) != pipe.readers || count(End::Write) != pipe.writers {
                return Err(format!("pipe {} counts the wrong number of ends", id.0));
            }
            if pipe.buffer.len() > pipe.capacity {
                return Err(format!("pipe {} holds more than its capacity", id.0));
            }
            if pipe.readers == 0 && pipe.writers == 0 {
                return Err(format!("pipe {} has no ends but still exists", id.0));
            }
        }
        for table in self.tables.values() {
            if let Some((pipe, _)) = table
                .values()
                .find(|(pipe, _)| !self.pipes.contains_key(pipe))
            {
                return Err(format!(
                    "a descriptor points at the missing pipe {}",
                    pipe.0
                ));
            }
        }
        for (pid, waiting) in &self.waiting {
            if !self.pipes.contains_key(&waiting.pipe) {
                return Err(format!("process {} waits on a missing pipe", pid.0));
            }
        }
        Ok(())
    }
}
