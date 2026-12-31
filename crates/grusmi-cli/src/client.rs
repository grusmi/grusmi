use std::fmt;
use std::io::{self, ErrorKind};
use std::os::unix::net;
use std::path::Path;
use std::time::Duration;

use grusmi_abi::JobId;
use grusmi_abi::control::{
    Call, JobEvent, Outcome, PlacedEvent, Request, Response, RpcError, ServerLine, WatchEvent,
};
use rustix::net::sockopt::{Timeout, set_socket_timeout};
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType, connect, socket_with};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::task::spawn_blocking;

const QUEUE_PATIENCE: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientError {
    Unreachable(String),
    Denied(String),
    Transport(String),
    Rpc(RpcError),
}

impl fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Unreachable(message)
            | ClientError::Denied(message)
            | ClientError::Transport(message) => formatter.write_str(message),
            ClientError::Rpc(error) => formatter.write_str(&error.message),
        }
    }
}

fn transport(message: impl Into<String>) -> ClientError {
    ClientError::Transport(message.into())
}

fn unnumbered(response: &Response) -> Option<ClientError> {
    match &response.outcome {
        Outcome::Error(error) if response.id.is_null() => Some(ClientError::Rpc(error.clone())),
        _ => None,
    }
}

pub(crate) fn unreachable(socket: &Path, error: &io::Error) -> ClientError {
    let message = format!("cannot reach grusmid at `{}`: {error}", socket.display());
    match error.kind() {
        ErrorKind::PermissionDenied => ClientError::Denied(message),
        _ => ClientError::Unreachable(message),
    }
}

pub struct Client {
    lines: Lines<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
    next_id: u64,
    daemon_uid: Option<u32>,
}

pub async fn dial(socket: &Path) -> io::Result<UnixStream> {
    let address = SocketAddrUnix::new(socket)?;
    let waiting = spawn_blocking(move || {
        let flags = SocketFlags::CLOEXEC;
        let client = socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None)?;
        set_socket_timeout(&client, Timeout::Send, Some(QUEUE_PATIENCE))?;
        connect(&client, &address)?;
        set_socket_timeout(&client, Timeout::Send, None)?;
        io::Result::Ok(client)
    });
    let stream = net::UnixStream::from(waiting.await.map_err(io::Error::other)??);
    stream.set_nonblocking(true)?;
    UnixStream::from_std(stream)
}

impl Client {
    pub async fn connect(socket: &Path) -> Result<Client, ClientError> {
        let stream = dial(socket)
            .await
            .map_err(|error| unreachable(socket, &error))?;
        let daemon_uid = stream.peer_cred().ok().map(|peer| peer.uid());
        let (reader, writer) = stream.into_split();
        Ok(Client {
            lines: BufReader::new(reader).lines(),
            writer,
            next_id: 1,
            daemon_uid,
        })
    }

    pub fn daemon_uid(&self) -> Option<u32> {
        self.daemon_uid
    }

    async fn send(&mut self, call: Call) -> Result<u64, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut line = Request { id, call }.to_line();
        line.push('\n');
        match self.writer.write_all(line.as_bytes()).await {
            Ok(()) => Ok(id),
            Err(error) => Err(self
                .refusal()
                .await
                .unwrap_or_else(|| transport(format!("cannot send to grusmid: {error}")))),
        }
    }

    async fn refusal(&mut self) -> Option<ClientError> {
        let line = self.lines.next_line().await.ok()??;
        match ServerLine::parse(&line).ok()? {
            ServerLine::Response(response) => unnumbered(&response),
            _ => None,
        }
    }

    async fn receive(&mut self) -> Result<ServerLine, ClientError> {
        let line = self
            .lines
            .next_line()
            .await
            .map_err(|error| transport(format!("cannot read from grusmid: {error}")))?
            .ok_or_else(|| transport("grusmid closed the connection"))?;
        ServerLine::parse(&line).map_err(transport)
    }

    async fn exchange(
        &mut self,
        call: Call,
        mut on_event: impl FnMut(&JobEvent),
    ) -> Result<Value, ClientError> {
        let id = self.send(call).await?;
        loop {
            match self.receive().await? {
                ServerLine::Event(placed) => on_event(&placed.event),
                ServerLine::Watch(_) => {}
                ServerLine::Response(response) if response.id == json!(id) => {
                    return match response.outcome {
                        Outcome::Result(value) => Ok(value),
                        Outcome::Error(error) => Err(ClientError::Rpc(error)),
                    };
                }
                ServerLine::Response(response) => {
                    return Err(unnumbered(&response).unwrap_or_else(|| {
                        transport(format!(
                            "grusmid answered request {} while waiting for {id}",
                            response.id
                        ))
                    }));
                }
            }
        }
    }

    pub async fn call(&mut self, call: Call) -> Result<Value, ClientError> {
        self.exchange(call, |_| {}).await
    }

    pub async fn subscribe(&mut self) -> Result<(), ClientError> {
        self.send(Call::Watch).await.map(|_| ())
    }

    pub async fn next_event(&mut self) -> Result<Option<WatchEvent>, ClientError> {
        loop {
            let Some(line) = self
                .lines
                .next_line()
                .await
                .map_err(|error| transport(format!("cannot read from grusmid: {error}")))?
            else {
                return Ok(None);
            };
            match ServerLine::parse(&line).map_err(transport)? {
                ServerLine::Watch(event) => return Ok(Some(event)),
                ServerLine::Response(response) => {
                    if let Outcome::Error(error) = response.outcome {
                        return Err(ClientError::Rpc(error));
                    }
                }
                ServerLine::Event(_) => {}
            }
        }
    }

    pub async fn watch(
        &mut self,
        mut on_event: impl FnMut(&WatchEvent) -> bool,
    ) -> Result<(), ClientError> {
        self.subscribe().await?;
        while let Some(event) = self.next_event().await? {
            if !on_event(&event) {
                break;
            }
        }
        Ok(())
    }

    pub async fn start_attach(&mut self, job: JobId) -> Result<u64, ClientError> {
        self.send(Call::Attach { job }).await
    }

    pub async fn next_attached(&mut self, id: u64) -> Result<Attached, ClientError> {
        loop {
            match self.receive().await? {
                ServerLine::Event(event) => return Ok(Attached::Event(event)),
                ServerLine::Watch(_) => {}
                ServerLine::Response(response) if response.id == json!(id) => {
                    return match response.outcome {
                        Outcome::Result(value) => Ok(Attached::Done(value)),
                        Outcome::Error(error) => Err(ClientError::Rpc(error)),
                    };
                }
                ServerLine::Response(response) => {
                    return Err(unnumbered(&response).unwrap_or_else(|| {
                        transport(format!(
                            "grusmid answered request {} while waiting for {id}",
                            response.id
                        ))
                    }));
                }
            }
        }
    }

    pub async fn attach(
        &mut self,
        job: JobId,
        mut on_event: impl FnMut(&JobEvent),
    ) -> Result<Value, ClientError> {
        let id = self.start_attach(job).await?;
        loop {
            match self.next_attached(id).await? {
                Attached::Event(placed) => on_event(&placed.event),
                Attached::Done(value) => return Ok(value),
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Attached {
    Event(PlacedEvent),
    Done(Value),
}
