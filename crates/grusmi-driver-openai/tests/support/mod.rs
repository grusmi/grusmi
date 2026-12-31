#![allow(dead_code)]

#[path = "../../../grusmi-egress/tests/support/mod.rs"]
pub mod egress;
pub mod strict;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egress::{FakeNetwork, PUBLIC, listen, serve};
use grusmi_abi::{CpuRequest, Message};
use grusmi_driver_openai::OpenAi;
use grusmi_egress::{Limits, ProxyHandle};
use grusmi_hal::Driver;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::watch;

pub const PATIENCE: Duration = Duration::from_secs(5);
pub const MODEL: &str = "qwen3:4b-instruct";

pub fn request() -> CpuRequest {
    CpuRequest {
        messages: vec![Message::system("agent"), Message::user("fix it")],
        tools: Vec::new(),
        max_tokens: None,
        temperature: None,
        seed: None,
        cache_hints: Vec::new(),
        output: None,
    }
}

pub fn settings(base_url: &str) -> BTreeMap<String, String> {
    [("base_url", base_url), ("model", MODEL)]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .into()
}

pub fn secret(value: &str) -> BTreeMap<String, Vec<u8>> {
    [("provider".to_owned(), value.as_bytes().to_vec())].into()
}

pub fn unconfigured(network: FakeNetwork, rules: &[&str]) -> (Arc<OpenAi>, ProxyHandle) {
    let (stream, proxy) = serve(rules, Limits::default(), &Arc::new(network));
    (Arc::new(OpenAi::new(stream)), proxy)
}

pub async fn configured(server: SocketAddr) -> (Arc<OpenAi>, ProxyHandle) {
    let network = FakeNetwork::to(server).answering(&[PUBLIC]);
    let (driver, proxy) = unconfigured(network, &["model.test:80"]);
    driver
        .configure(&settings("http://model.test/v1/"), &secret("hunter2"))
        .await
        .unwrap();
    (driver, proxy)
}

#[derive(Clone)]
pub struct Provider {
    pub address: SocketAddr,
    pub heads: Arc<Mutex<Vec<String>>>,
    pub closed: Arc<AtomicBool>,
    said: Arc<watch::Sender<Vec<Option<String>>>>,
}

impl Provider {
    pub async fn start(head: &'static str) -> Provider {
        let (heads, closed) = (Arc::default(), Arc::<AtomicBool>::default());
        let said = Arc::new(watch::Sender::default());
        let shared = (Arc::clone(&heads), Arc::clone(&closed), Arc::clone(&said));
        let address = listen(move |stream| {
            let (heads, closed, said) = shared.clone();
            async move { answer(stream, head, &heads, &closed, said.subscribe()).await }
        })
        .await;
        Provider {
            address,
            heads,
            closed,
            said,
        }
    }

    pub async fn streaming() -> Provider {
        Provider::start("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream; charset=utf-8\r\n")
            .await
    }

    pub fn say(&self, text: &str) {
        self.said
            .send_modify(|said| said.push(Some(text.to_owned())));
    }

    pub fn finish(&self) {
        self.said.send_modify(|said| said.push(Some(String::new())));
    }

    pub fn hang_up(&self) {
        self.said.send_modify(|said| said.push(None));
    }

    pub fn was_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }
}

async fn answer(
    stream: TcpStream,
    head: &str,
    heads: &Mutex<Vec<String>>,
    closed: &AtomicBool,
    mut said: watch::Receiver<Vec<Option<String>>>,
) {
    let mut stream = BufReader::new(stream);
    let mut asked = String::new();
    while !asked.ends_with("\r\n\r\n") {
        if stream.read_line(&mut asked).await.unwrap_or(0) == 0 {
            return;
        }
    }
    let size = asked
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map_or(0, |size| size.parse().unwrap());
    stream.read_exact(&mut vec![0; size]).await.unwrap();
    heads.lock().unwrap().push(asked);
    let start = format!("{head}transfer-encoding: chunked\r\n\r\n");
    stream.write_all(start.as_bytes()).await.unwrap();
    let mut told = 0;
    loop {
        let pieces = said.borrow_and_update()[told..].to_vec();
        told += pieces.len();
        for piece in pieces {
            let Some(piece) = piece else { return };
            let chunk = format!("{:x}\r\n{piece}\r\n", piece.len());
            let _ = stream.write_all(chunk.as_bytes()).await;
        }
        let _ = stream.flush().await;
        tokio::select! {
            changed = said.changed() => if changed.is_err() { return },
            _ = stream.read_u8() => {
                closed.store(true, Ordering::SeqCst);
                return;
            }
        }
    }
}

pub fn text_event(text: &str) -> String {
    format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}}}}]}}\n\n")
}

pub fn end_events() -> String {
    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n".to_owned()
}
