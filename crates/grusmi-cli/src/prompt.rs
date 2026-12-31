use std::collections::VecDeque;
use std::io::{self, Write};
use std::os::fd::AsFd;

use grusmi_abi::control::{JobEvent, NOT_FOUND, NOT_WAITING};
use grusmi_abi::inbox::InboxItem;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::termios::{QueueSelector, tcflush};

use crate::client::{Client, ClientError};
use crate::error::Failure;
use crate::inbox::{
    ASK_IF_PUBLIC, Answer, call_for, command_for, prompt_of, says_public, typed_answer, waiting,
    what,
};
use crate::output::{print_text, written};

const CHECK_EVERY: u32 = 10;
const READ_SIZE: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Typed {
    Nothing,
    Line(String),
    Closed,
}

pub trait Answers: Send {
    fn discard(&mut self);
    fn poll(&mut self) -> io::Result<Typed>;
}

pub struct TerminalAnswers<T: AsFd> {
    input: T,
    typed: Vec<u8>,
}

impl<T: AsFd> TerminalAnswers<T> {
    pub fn new(input: T) -> TerminalAnswers<T> {
        TerminalAnswers {
            input,
            typed: Vec::new(),
        }
    }

    fn take_line(&mut self) -> Option<Typed> {
        let end = self.typed.iter().position(|byte| *byte == b'\n')?;
        let line: Vec<u8> = self.typed.drain(..=end).collect();
        Some(Typed::Line(String::from_utf8_lossy(&line).into_owned()))
    }
}

impl<T: AsFd + Send> Answers for TerminalAnswers<T> {
    fn discard(&mut self) {
        self.typed.clear();
        let _ = tcflush(&self.input, QueueSelector::IFlush);
    }

    fn poll(&mut self) -> io::Result<Typed> {
        if let Some(line) = self.take_line() {
            return Ok(line);
        }
        let mut ready = [PollFd::new(&self.input, PollFlags::IN)];
        let now = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        if poll(&mut ready, Some(&now))? == 0 {
            return Ok(Typed::Nothing);
        }
        let mut chunk = [0; READ_SIZE];
        let read = rustix::io::read(&self.input, &mut chunk)?;
        self.typed.extend_from_slice(&chunk[..read]);
        if read > 0 {
            return Ok(self.take_line().unwrap_or(Typed::Nothing));
        }
        if self.typed.is_empty() {
            return Ok(Typed::Closed);
        }
        let rest = std::mem::take(&mut self.typed);
        Ok(Typed::Line(String::from_utf8_lossy(&rest).into_owned()))
    }
}

pub(crate) struct Dialog<'a> {
    answers: &'a mut dyn Answers,
    client: Client,
    title: String,
    open: VecDeque<InboxItem>,
    reply: Option<String>,
    asked: bool,
    closed: bool,
    ticks: u32,
}

impl<'a> Dialog<'a> {
    pub(crate) fn new(answers: &'a mut dyn Answers, client: Client, title: &str) -> Dialog<'a> {
        Dialog {
            answers,
            client,
            title: title.to_owned(),
            open: VecDeque::new(),
            reply: None,
            asked: false,
            closed: false,
            ticks: 0,
        }
    }

    pub(crate) fn notice(&mut self, event: &JobEvent) {
        if !self.closed {
            self.open.extend(InboxItem::of_event(event, &self.title));
        }
    }

    pub(crate) fn must_ask(&self) -> bool {
        !self.asked && !self.open.is_empty()
    }

    pub(crate) fn holds_the_screen(&self) -> bool {
        self.asked
    }

    pub(crate) fn ask(&mut self, out: &mut impl Write) -> Result<(), Failure> {
        let Some(item) = self.open.front() else {
            return Ok(());
        };
        self.answers.discard();
        self.asked = true;
        self.ticks = 0;
        print_text(out, &format!("\n{}", what(item)))?;
        written(write!(out, "{}", prompt_of(item)).and_then(|()| out.flush()))
    }

    pub(crate) async fn tick(&mut self, out: &mut impl Write) -> Result<Option<String>, Failure> {
        let Some(item) = self.open.front().filter(|_| self.asked).cloned() else {
            return Ok(None);
        };
        let typed = self
            .answers
            .poll()
            .map_err(|error| Failure::daemon(format!("cannot read the answer: {error}")))?;
        match typed {
            Typed::Nothing => self.recheck(&item, out).await,
            Typed::Closed => {
                self.leave(&item, out)?;
                self.closed = true;
                self.open.clear();
                Ok(None)
            }
            Typed::Line(line) => match self.answer(&item, &line) {
                Some(Answer::Text { text, .. }) if self.reply.is_none() => {
                    self.reply = Some(text);
                    written(write!(out, "{ASK_IF_PUBLIC}").and_then(|()| out.flush()))?;
                    Ok(None)
                }
                Some(answer) => match self.client.call(call_for(&item, &answer)).await {
                    Ok(_) => Ok(Some(self.release())),
                    Err(ClientError::Rpc(error))
                        if error.code == NOT_WAITING || error.code == NOT_FOUND =>
                    {
                        self.gone(&item, out)
                    }
                    Err(error) => Err(error.into()),
                },
                None if line.trim().is_empty() => {
                    self.leave(&item, out)?;
                    Ok(None)
                }
                None => {
                    self.ask(out)?;
                    Ok(None)
                }
            },
        }
    }

    fn answer(&self, item: &InboxItem, line: &str) -> Option<Answer> {
        match &self.reply {
            Some(text) => Some(Answer::Text {
                text: text.clone(),
                public: says_public(line),
            }),
            None => typed_answer(item, line),
        }
    }

    async fn recheck(
        &mut self,
        item: &InboxItem,
        out: &mut impl Write,
    ) -> Result<Option<String>, Failure> {
        self.ticks += 1;
        if !self.ticks.is_multiple_of(CHECK_EVERY) {
            return Ok(None);
        }
        let open = waiting(&mut self.client).await?;
        if open.iter().any(|other| other.id() == item.id()) {
            return Ok(None);
        }
        print_text(out, "")?;
        self.gone(item, out)
    }

    fn gone(&mut self, item: &InboxItem, out: &mut impl Write) -> Result<Option<String>, Failure> {
        print_text(out, &format!("{} no longer waits for an answer", item.id()))?;
        Ok(Some(self.release()))
    }

    fn leave(&mut self, item: &InboxItem, out: &mut impl Write) -> Result<(), Failure> {
        self.release();
        print_text(
            out,
            &format!("it waits in the inbox; answer with: {}", command_for(item)),
        )
    }

    fn release(&mut self) -> String {
        self.asked = false;
        self.reply = None;
        self.open
            .pop_front()
            .map(|item| item.id().to_owned())
            .unwrap_or_default()
    }
}
