use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::session::{BrowserAnswer, CALLBACK_PATH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;
use tokio::time::timeout;

const LONGEST_HEAD: usize = 16 * 1024;
const TIME_TO_ASK: Duration = Duration::from_secs(5);
const VISITORS: usize = 8;
const RECEIVED: &str = "Grusmi has the answer. Go back to the terminal.";
const NOTHING: &str = "There is nothing here.";

pub struct Door {
    port: u16,
    listeners: Vec<TcpListener>,
}

pub struct Doorman {
    answers: mpsc::Receiver<String>,
    _listening: JoinSet<()>,
}

fn page(status: &str, text: &str) -> String {
    let body = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>Grusmi</title><p>{text}</p></html>\n"
    );
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

async fn head_of(stream: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut chunk = [0; 2048];
    while !head.windows(4).any(|end| end == b"\r\n\r\n") {
        let size = stream.read(&mut chunk).await.ok()?;
        if size == 0 || head.len() + size > LONGEST_HEAD {
            return None;
        }
        head.extend_from_slice(&chunk[..size]);
    }
    String::from_utf8(head).ok()
}

fn answer_in(head: &str, state: &str) -> Option<String> {
    let target = head.strip_prefix("GET ")?.split(' ').next()?;
    let (path, query) = target.split_once('?')?;
    let answer = BrowserAnswer::read(query)?;
    (path == CALLBACK_PATH && answer.state == state).then(|| query.to_owned())
}

async fn attend(mut stream: TcpStream, state: Arc<str>, answers: mpsc::Sender<String>) {
    let Ok(Some(head)) = timeout(TIME_TO_ASK, head_of(&mut stream)).await else {
        return;
    };
    let answer = answer_in(&head, &state);
    let text = match answer {
        Some(_) => page("200 OK", RECEIVED),
        None => page("404 Not Found", NOTHING),
    };
    let _ = timeout(TIME_TO_ASK, async {
        stream.write_all(text.as_bytes()).await?;
        stream.shutdown().await
    })
    .await;
    if let Some(answer) = answer {
        let _ = answers.try_send(answer);
    }
}

async fn listen(listener: TcpListener, state: Arc<str>, answers: mpsc::Sender<String>) {
    let places = Arc::new(Semaphore::new(VISITORS));
    while let Ok(place) = Arc::clone(&places).acquire_owned().await {
        let Ok((stream, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let (state, answers) = (Arc::clone(&state), answers.clone());
        tokio::spawn(async move {
            attend(stream, state, answers).await;
            drop(place);
        });
    }
}

async fn listeners_at(port: u16) -> std::io::Result<Vec<TcpListener>> {
    let at = |address: IpAddr, port: u16| SocketAddr::new(address, port);
    let first = TcpListener::bind(at(Ipv4Addr::LOCALHOST.into(), port)).await?;
    let port = first.local_addr()?.port();
    match TcpListener::bind(at(Ipv6Addr::LOCALHOST.into(), port)).await {
        Ok(second) => Ok(vec![first, second]),
        Err(error) if error.kind() == ErrorKind::AddrInUse => Err(error),
        Err(_) => Ok(vec![first]),
    }
}

impl Door {
    pub async fn open(ports: &[u16]) -> Option<Door> {
        for port in ports {
            if let Ok(listeners) = listeners_at(*port).await {
                let port = listeners.first()?.local_addr().ok()?.port();
                return Some(Door { port, listeners });
            }
        }
        None
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn wait_for(self, state: &str) -> Doorman {
        let (sender, answers) = mpsc::channel(1);
        let state: Arc<str> = state.into();
        let mut listening = JoinSet::new();
        for listener in self.listeners {
            listening.spawn(listen(listener, Arc::clone(&state), sender.clone()));
        }
        Doorman {
            answers,
            _listening: listening,
        }
    }
}

impl Doorman {
    pub async fn answer(&mut self) -> Option<String> {
        self.answers.recv().await
    }
}
