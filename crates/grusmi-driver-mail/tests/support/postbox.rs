#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

use super::egress::web::Authority;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    Greeting,
    Hello,
    Login,
    Sender,
    Recipient,
    Start,
    Message,
    Farewell,
}

pub const BEFORE_THE_MESSAGE: [Moment; 6] = [
    Moment::Greeting,
    Moment::Hello,
    Moment::Login,
    Moment::Sender,
    Moment::Recipient,
    Moment::Start,
];

#[derive(Clone, Debug)]
pub enum Reply {
    Text(String),
    Silence,
    Hangup,
}

impl Reply {
    pub fn text(text: &str) -> Reply {
        Reply::Text(text.to_owned())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Received {
    pub commands: Vec<String>,
    pub data: String,
}

type Journal = Arc<Mutex<Vec<Received>>>;

pub struct Postbox {
    pub address: SocketAddr,
    authority: Authority,
    journal: Journal,
}

fn usual(moment: Moment) -> &'static str {
    match moment {
        Moment::Greeting => "220 secure.test ESMTP\r\n",
        Moment::Hello => "250-secure.test\r\n250-8BITMIME\r\n250 AUTH PLAIN LOGIN\r\n",
        Moment::Login => "235 2.7.0 welcome\r\n",
        Moment::Sender | Moment::Recipient => "250 2.1.0 ok\r\n",
        Moment::Start => "354 go ahead\r\n",
        Moment::Message => "250 2.0.0 queued\r\n",
        Moment::Farewell => "221 2.0.0 bye\r\n",
    }
}

fn moment_of(command: &str) -> Moment {
    match command.split([' ', ':']).next().unwrap_or_default() {
        "EHLO" => Moment::Hello,
        "AUTH" => Moment::Login,
        "MAIL" => Moment::Sender,
        "RCPT" => Moment::Recipient,
        "DATA" => Moment::Start,
        "QUIT" => Moment::Farewell,
        _ => panic!("an unknown command: {command}"),
    }
}

#[derive(Clone)]
struct Odd {
    moment: Moment,
    reply: Reply,
    visits: usize,
}

struct Clerk<S> {
    stream: BufReader<S>,
    odd: Option<Odd>,
    journal: Journal,
    visit: usize,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Clerk<S> {
    fn note(&self, write: impl FnOnce(&mut Received)) {
        write(&mut self.journal.lock().unwrap()[self.visit]);
    }

    async fn line(&mut self) -> Option<String> {
        let mut line = Vec::new();
        let read = self.stream.read_until(b'\n', &mut line).await.ok()?;
        (read > 0).then(|| String::from_utf8(line).unwrap())
    }

    async fn answer(&mut self, moment: Moment) -> Option<()> {
        let reply = match &self.odd {
            Some(odd) if odd.moment == moment && self.visit < odd.visits => odd.reply.clone(),
            _ => Reply::text(usual(moment)),
        };
        match reply {
            Reply::Text(text) => {
                self.stream.write_all(text.as_bytes()).await.ok()?;
                self.stream.flush().await.ok()
            }
            Reply::Silence => std::future::pending().await,
            Reply::Hangup => None,
        }
    }

    async fn message(&mut self) -> Option<()> {
        loop {
            let line = self.line().await?;
            if line == ".\r\n" {
                return Some(());
            }
            let line = line.strip_prefix('.').unwrap_or(&line).to_owned();
            self.note(|received| received.data.push_str(&line));
        }
    }

    async fn attend(mut self) -> Option<()> {
        self.answer(Moment::Greeting).await?;
        loop {
            let command = self.line().await?.trim_end().to_owned();
            let moment = moment_of(&command);
            self.note(|received| received.commands.push(command));
            self.answer(moment).await?;
            if moment == Moment::Start {
                self.message().await?;
                self.answer(Moment::Message).await?;
            }
        }
    }
}

impl Postbox {
    async fn with(odd: Option<Odd>) -> Postbox {
        let authority = Authority::new();
        let journal = Journal::default();
        let visits = journal.clone();
        let address = authority
            .serve_with(move |stream| {
                let (journal, odd) = (visits.clone(), odd.clone());
                async move {
                    let visit = {
                        let mut visits = journal.lock().unwrap();
                        visits.push(Received::default());
                        visits.len() - 1
                    };
                    let stream = BufReader::new(stream);
                    let clerk = Clerk {
                        stream,
                        odd,
                        journal,
                        visit,
                    };
                    clerk.attend().await;
                }
            })
            .await;
        Postbox {
            address,
            authority,
            journal,
        }
    }

    pub async fn open() -> Postbox {
        Postbox::with(None).await
    }

    pub async fn answering(moment: Moment, reply: Reply) -> Postbox {
        Postbox::with(Some(Odd {
            moment,
            reply,
            visits: usize::MAX,
        }))
        .await
    }

    pub async fn answering_first(moment: Moment, reply: Reply) -> Postbox {
        Postbox::with(Some(Odd {
            moment,
            reply,
            visits: 1,
        }))
        .await
    }

    pub fn root(&self) -> String {
        self.authority.root().display().to_string()
    }

    pub fn visits(&self) -> Vec<Received> {
        self.journal.lock().unwrap().clone()
    }

    pub fn only(&self) -> Received {
        let visits = self.visits();
        assert_eq!(visits.len(), 1, "{visits:?}");
        visits.into_iter().next().unwrap()
    }
}
