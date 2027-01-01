use std::collections::BTreeMap;
use std::future::pending;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use grusmi_abi::server_box::LOCAL_SERVER;
use grusmi_egress::{Egress, EgressError, Refusal};
use http::HeaderMap;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::wire::{MESSAGE_LIMIT, PING, Reply, Trouble, lost, settled};

const MOST_NOISE: usize = 8 * 1024 * 1024;
const QUEUED_MESSAGES: usize = 16;
const NOT_OFFERED: i64 = -32_601;
const DISCOVER: &str = "server/discover";
const INITIALIZE: &str = "initialize";

type Answer = Result<(Value, usize), Trouble>;

#[derive(Default)]
struct Waiting {
    open: BTreeMap<u64, oneshot::Sender<Answer>>,
    is_closed: bool,
}

#[derive(Clone, Default)]
struct Desk(Arc<Mutex<Waiting>>);

impl Desk {
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn expect(&self, id: u64) -> Result<oneshot::Receiver<Answer>, Trouble> {
        let mut waiting = self.lock();
        if waiting.is_closed {
            return Err(Trouble::Ended);
        }
        let (answer, answered) = oneshot::channel();
        waiting.open.insert(id, answer);
        Ok(answered)
    }

    fn take(&self, id: &Value) -> Option<oneshot::Sender<Answer>> {
        let id = id.as_u64()?;
        self.lock().open.remove(&id)
    }

    fn close(&self, reason: &str) {
        let mut waiting = self.lock();
        waiting.is_closed = true;
        for (_, answer) in std::mem::take(&mut waiting.open) {
            let _ = answer.send(Err(lost(format!("{LOCAL_SERVER} {reason}"))));
        }
    }
}

fn written(message: &Value) -> Vec<u8> {
    let mut text = message.to_string().into_bytes();
    text.push(b'\n');
    text
}

fn refused(question: &Value) -> Value {
    let id = question.get("id").cloned().unwrap_or_default();
    if question.get("method").and_then(Value::as_str) == Some(PING) {
        return json!({ "jsonrpc": "2.0", "id": id, "result": {} });
    }
    let error = json!({ "code": NOT_OFFERED, "message": "Grusmi does not offer this" });
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}

async fn speak(mut writer: impl AsyncWrite + Unpin, mut outbox: mpsc::Receiver<Vec<u8>>) {
    while let Some(text) = outbox.recv().await {
        let sent = async {
            writer.write_all(&text).await?;
            writer.flush().await
        };
        if sent.await.is_err() {
            return;
        }
    }
}

async fn listen(reader: impl AsyncRead + Unpin, desk: Desk, replies: mpsc::WeakSender<Vec<u8>>) {
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let mut noise = 0;
    loop {
        line.clear();
        let mut one = (&mut reader).take(MESSAGE_LIMIT as u64 + 1);
        let read = one.read_until(b'\n', &mut line).await;
        if line.len() > MESSAGE_LIMIT {
            return desk.close(&format!(
                "wrote a message of more than {MESSAGE_LIMIT} bytes"
            ));
        }
        if read.is_err() || line.last() != Some(&b'\n') {
            return desk.close("ended before it answered");
        }
        let message: Value = serde_json::from_slice(&line).unwrap_or_default();
        let id = message.get("id").filter(|id| !id.is_null());
        match (message.get("method"), id) {
            (None, Some(id)) => {
                if let Some(answer) = desk.take(id) {
                    noise = 0;
                    let _ = answer.send(Ok((message, line.len())));
                    continue;
                }
            }
            (Some(_), Some(_)) => {
                if let Some(replies) = replies.upgrade() {
                    let _ = replies.try_send(written(&refused(&message)));
                }
            }
            _ => {}
        }
        noise += line.len();
        if noise > MOST_NOISE {
            return desk.close("writes without being asked");
        }
    }
}

pub(crate) struct Line {
    outbox: mpsc::Sender<Vec<u8>>,
    desk: Desk,
    talking: JoinHandle<()>,
}

struct Asked<'l> {
    line: &'l Line,
    id: u64,
    can_be_cancelled: bool,
}

impl Drop for Asked<'_> {
    fn drop(&mut self) {
        let is_open = self.line.desk.lock().open.remove(&self.id).is_some();
        if is_open && self.can_be_cancelled {
            let message = json!({
                "jsonrpc": "2.0",
                "method": "notifications/cancelled",
                "params": { "requestId": self.id, "reason": "it took too long" },
            });
            let _ = self.line.outbox.try_send(written(&message));
        }
    }
}

impl Line {
    pub(crate) async fn open(egress: &Egress) -> Result<Line, Trouble> {
        let stream = egress.local_server().await.map_err(|error| {
            Trouble::Unsent(match error {
                EgressError::Refused(Refusal::NoServer) => format!("{LOCAL_SERVER} did not start"),
                error => format!("{LOCAL_SERVER} cannot be reached: {error}"),
            })
        })?;
        Ok(Line::over(stream))
    }

    fn over(stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static) -> Line {
        let (reader, writer) = tokio::io::split(stream);
        let (outbox, queued) = mpsc::channel(QUEUED_MESSAGES);
        let desk = Desk::default();
        let heard = listen(reader, desk.clone(), outbox.downgrade());
        let talking = tokio::spawn(async move {
            tokio::select! {
                () = heard => {}
                () = async { speak(writer, queued).await; pending().await } => {}
            }
        });
        Line {
            outbox,
            desk,
            talking,
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        !self.desk.lock().is_closed
    }

    pub(crate) async fn notify(&self, message: &Value) -> Result<(), Trouble> {
        let sent = self.outbox.send(written(message)).await;
        sent.map_err(|_| Trouble::Ended)
    }

    pub(crate) async fn ask(&self, message: &Value, limit: usize) -> Result<Reply, Trouble> {
        let id = message
            .get("id")
            .and_then(Value::as_u64)
            .unwrap_or_default();
        let method = message.get("method").and_then(Value::as_str);
        let answered = self.desk.expect(id)?;
        let asked = Asked {
            line: self,
            id,
            can_be_cancelled: !matches!(method, Some(DISCOVER | INITIALIZE)),
        };
        self.notify(message).await?;
        let (answer, size) = answered
            .await
            .unwrap_or_else(|_| Err(lost(format!("{LOCAL_SERVER} ended before it answered"))))?;
        drop(asked);
        if size > limit {
            return Err(lost(format!("the answer has more than {limit} bytes")));
        }
        Ok(Reply {
            headers: HeaderMap::new(),
            result: settled(answer)?,
            size,
        })
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        self.talking.abort();
    }
}
