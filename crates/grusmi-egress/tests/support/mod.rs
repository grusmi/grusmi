#![allow(dead_code)]

pub mod web;

use std::collections::VecDeque;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use grusmi_egress::{BoxFuture, Dialer, Limits, Network, Proxy, ProxyHandle};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream, UnixStream};
use tokio::sync::watch;
use tracing::subscriber::DefaultGuard;
use tracing_subscriber::fmt::MakeWriter;

pub const PATIENCE: Duration = Duration::from_secs(5);
pub const PUBLIC: &str = "8.8.8.8";

#[derive(Default)]
pub struct Journal {
    pub queries: Vec<String>,
    pub dialed: Vec<SocketAddr>,
}

pub struct FakeNetwork {
    server: SocketAddr,
    routes: Vec<(u16, SocketAddr)>,
    answers: Mutex<VecDeque<Vec<IpAddr>>>,
    failing: Vec<IpAddr>,
    silent: Vec<IpAddr>,
    mute: bool,
    held: Option<String>,
    send_buffer: Option<u32>,
    released: watch::Sender<Vec<String>>,
    journal: Mutex<Journal>,
}

impl FakeNetwork {
    pub fn to(server: SocketAddr) -> FakeNetwork {
        FakeNetwork {
            server,
            routes: Vec::new(),
            answers: Mutex::default(),
            failing: Vec::new(),
            silent: Vec::new(),
            mute: false,
            held: None,
            send_buffer: None,
            released: watch::Sender::default(),
            journal: Mutex::default(),
        }
    }

    pub fn route(mut self, port: u16, server: SocketAddr) -> FakeNetwork {
        self.routes.push((port, server));
        self
    }

    pub fn answering(self, addresses: &[&str]) -> FakeNetwork {
        let answer = addresses.iter().map(|text| text.parse().unwrap()).collect();
        self.answers.lock().unwrap().push_back(answer);
        self
    }

    pub fn failing(mut self, address: &str) -> FakeNetwork {
        self.failing.push(address.parse().unwrap());
        self
    }

    pub fn silent(mut self, address: &str) -> FakeNetwork {
        self.silent.push(address.parse().unwrap());
        self
    }

    pub fn never_answering(mut self) -> FakeNetwork {
        self.mute = true;
        self
    }

    pub fn with_send_buffer(mut self, bytes: u32) -> FakeNetwork {
        self.send_buffer = Some(bytes);
        self
    }

    pub fn holding(mut self, prefix: &str) -> FakeNetwork {
        self.held = Some(prefix.to_owned());
        self
    }

    pub fn release(&self, prefix: &str) {
        self.released
            .send_modify(|released| released.push(prefix.to_owned()));
    }

    pub fn queries(&self) -> Vec<String> {
        self.journal.lock().unwrap().queries.clone()
    }

    pub fn dialed(&self) -> Vec<String> {
        let journal = self.journal.lock().unwrap();
        journal.dialed.iter().map(SocketAddr::to_string).collect()
    }
}

impl Network for FakeNetwork {
    fn resolve<'a>(&'a self, name: &'a str) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
        self.journal.lock().unwrap().queries.push(name.to_owned());
        let mut answers = self.answers.lock().unwrap();
        let answer = match answers.len() {
            0 => None,
            1 => answers.front().cloned(),
            _ => answers.pop_front(),
        };
        let mute = self.mute;
        let held = self
            .held
            .as_ref()
            .is_some_and(|prefix| name.starts_with(prefix));
        let mut released = self.released.subscribe();
        Box::pin(async move {
            if mute {
                std::future::pending::<()>().await;
            }
            if held {
                let _ = released
                    .wait_for(|released| released.iter().any(|prefix| name.starts_with(prefix)))
                    .await;
            }
            answer.ok_or_else(|| io::Error::other("no such name"))
        })
    }

    fn connect(&self, address: SocketAddr) -> BoxFuture<'_, io::Result<TcpStream>> {
        self.journal.lock().unwrap().dialed.push(address);
        let failing = self.failing.contains(&address.ip());
        let silent = self.silent.contains(&address.ip());
        let server = self
            .routes
            .iter()
            .find(|(port, _)| *port == address.port())
            .map_or(self.server, |(_, server)| *server);
        let send_buffer = self.send_buffer;
        Box::pin(async move {
            if silent {
                std::future::pending::<()>().await;
            }
            if failing {
                return Err(io::ErrorKind::ConnectionRefused.into());
            }
            let Some(bytes) = send_buffer else {
                return TcpStream::connect(server).await;
            };
            let socket = TcpSocket::new_v4()?;
            socket.set_send_buffer_size(bytes)?;
            socket.connect(server).await
        })
    }
}

pub fn serve(
    rules: &[&str],
    limits: Limits,
    network: &Arc<FakeNetwork>,
) -> (UnixStream, ProxyHandle) {
    serve_with(rules, limits, &Dialer::new(network.clone()))
}

pub fn serve_with(
    rules: &[&str],
    limits: Limits,
    dialer: &Arc<Dialer>,
) -> (UnixStream, ProxyHandle) {
    let (driver, daemon) = UnixStream::pair().unwrap();
    let proxy = Proxy {
        node: "cloud".to_owned(),
        rules: rules.iter().map(|rule| rule.parse().unwrap()).collect(),
        limits,
        dialer: Arc::clone(dialer),
        server: None,
        session: None,
    };
    (driver, proxy.serve(daemon))
}

pub async fn listen<F, S>(serve: S) -> SocketAddr
where
    F: Future<Output = ()> + Send + 'static,
    S: Fn(TcpStream) -> F + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve(stream));
        }
    });
    address
}

pub async fn echo_server() -> SocketAddr {
    listen(|mut stream| async move {
        let (mut reader, mut writer) = stream.split();
        let _ = tokio::io::copy(&mut reader, &mut writer).await;
    })
    .await
}

pub async fn answers_after_the_end() -> SocketAddr {
    listen(|mut stream| async move {
        let mut received = Vec::new();
        stream.read_to_end(&mut received).await.unwrap();
        stream.write_all(b"got ").await.unwrap();
        stream.write_all(&received).await.unwrap();
    })
    .await
}

#[derive(Clone, Default)]
pub struct Capture(Arc<Mutex<Vec<u8>>>);

impl io::Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Capture {
    type Writer = Capture;

    fn make_writer(&'a self) -> Capture {
        self.clone()
    }
}

impl Capture {
    pub fn start() -> (Capture, DefaultGuard) {
        let capture = Capture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .without_time()
            .with_writer(capture.clone())
            .finish();
        (capture, tracing::subscriber::set_default(subscriber))
    }

    pub fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    pub fn lines(&self) -> Vec<String> {
        self.text()
            .lines()
            .filter(|line| line.contains(" egress: "))
            .map(str::to_owned)
            .collect()
    }

    pub async fn wait_for(&self, wanted: &str) -> String {
        let found = async {
            loop {
                if let Some(line) = self.lines().into_iter().find(|line| line.contains(wanted)) {
                    return line;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(PATIENCE, found)
            .await
            .unwrap_or_else(|_| panic!("no line has {wanted:?}:\n{}", self.text()))
    }
}
