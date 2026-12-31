#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

const HEAD: &str =
    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
const PATIENCE: Duration = Duration::from_secs(60);

pub enum Turn {
    Exit(&'static str),
    Call(&'static str, Value),
    Hang(&'static str),
}

#[derive(Default)]
struct Seen {
    turns: VecDeque<Turn>,
    heads: Vec<String>,
    bodies: Vec<Value>,
}

pub struct Provider {
    pub port: u16,
    seen: Arc<Mutex<Seen>>,
    hanging: Arc<Semaphore>,
}

fn locked(seen: &Mutex<Seen>) -> std::sync::MutexGuard<'_, Seen> {
    seen.lock().unwrap_or_else(PoisonError::into_inner)
}

fn event(value: &Value) -> String {
    format!("data: {value}\n\n")
}

fn tool_call(name: &str, arguments: &Value) -> String {
    let call = json!({
        "index": 0, "id": format!("call_{name}"), "type": "function",
        "function": { "name": name, "arguments": arguments.to_string() }
    });
    let delta = json!({ "choices": [{ "index": 0, "delta": { "tool_calls": [call] } }] });
    let ended = json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }] });
    format!("{}{}data: [DONE]\n\n", event(&delta), event(&ended))
}

async fn serve(stream: TcpStream, seen: Arc<Mutex<Seen>>, hanging: Arc<Semaphore>) {
    let mut stream = BufReader::new(stream);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        if stream.read_line(&mut head).await.unwrap_or(0) == 0 {
            return;
        }
    }
    let length = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map_or(0, |(_, value)| value.trim().parse().unwrap());
    let mut body = vec![0; length];
    if stream.read_exact(&mut body).await.is_err() {
        return;
    }
    let turn = {
        let mut seen = locked(&seen);
        seen.heads.push(head);
        if length == 0 {
            None
        } else {
            seen.bodies.push(serde_json::from_slice(&body).unwrap());
            seen.turns.pop_front()
        }
    };
    let (answer, hangs) = match turn {
        Some(Turn::Exit(result)) => (
            tool_call("sys_exit", &json!({ "outcome": "done", "result": result })),
            false,
        ),
        Some(Turn::Call(name, arguments)) => (tool_call(name, &arguments), false),
        Some(Turn::Hang(text)) => {
            let delta = json!({ "choices": [{ "index": 0, "delta": { "content": text } }] });
            (event(&delta), true)
        }
        None => (String::new(), false),
    };
    let _ = stream.write_all(format!("{HEAD}{answer}").as_bytes()).await;
    let _ = stream.flush().await;
    if hangs {
        hanging.add_permits(1);
        let _ = stream.read_to_end(&mut Vec::new()).await;
    }
}

impl Provider {
    pub async fn start(turns: impl IntoIterator<Item = Turn>) -> Provider {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Seen {
            turns: turns.into_iter().collect(),
            ..Seen::default()
        }));
        let hanging = Arc::new(Semaphore::new(0));
        let (shared, held) = (Arc::clone(&seen), Arc::clone(&hanging));
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, Arc::clone(&shared), Arc::clone(&held)));
            }
        });
        Provider {
            port,
            seen,
            hanging,
        }
    }

    pub fn then(&self, turn: Turn) {
        locked(&self.seen).turns.push_back(turn);
    }

    pub async fn hangs(&self) {
        let waiting = tokio::time::timeout(PATIENCE, self.hanging.acquire()).await;
        waiting.expect("no turn is hanging").unwrap().forget();
    }

    pub fn heads(&self) -> Vec<String> {
        locked(&self.seen).heads.clone()
    }

    pub fn bodies(&self) -> Vec<Value> {
        locked(&self.seen).bodies.clone()
    }

    pub fn asked(&self) -> usize {
        locked(&self.seen).bodies.len()
    }
}
