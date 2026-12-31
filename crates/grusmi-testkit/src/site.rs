use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use rcgen::{CertifiedKey, generate_simple_self_signed};
use rustls::pki_types::PrivateKeyDer;
use rustls::{ServerConfig, ServerConnection, StreamOwned};

pub const HOSTS: [&str; 4] = [
    "github.com",
    "release-assets.githubusercontent.com",
    "example.com",
    "evil.com",
];

#[derive(Clone, Debug)]
pub enum Answer {
    File(Vec<u8>),
    Redirect(String),
    Status(u16),
    Raw(Vec<u8>),
    Endless,
    Silent,
}

type Shared<T> = Arc<Mutex<T>>;

pub struct Site {
    pub certificates: PathBuf,
    address: SocketAddr,
    routes: Shared<HashMap<String, Answer>>,
    asked: Shared<Vec<String>>,
}

fn head(status: u16, rest: &str) -> Vec<u8> {
    format!("HTTP/1.1 {status} Answer\r\n{rest}connection: close\r\n\r\n").into_bytes()
}

fn send(answer: Answer, stream: &mut impl Write) -> std::io::Result<()> {
    match answer {
        Answer::File(bytes) => {
            stream.write_all(&head(200, &format!("content-length: {}\r\n", bytes.len())))?;
            stream.write_all(&bytes)
        }
        Answer::Redirect(to) => stream.write_all(&head(
            302,
            &format!("location: {to}\r\ncontent-length: 0\r\n"),
        )),
        Answer::Status(status) => stream.write_all(&head(status, "content-length: 0\r\n")),
        Answer::Raw(bytes) => stream.write_all(&bytes),
        Answer::Endless => {
            stream.write_all(&head(200, ""))?;
            loop {
                stream.write_all(&[b'x'; 4096])?;
            }
        }
        Answer::Silent => {
            thread::sleep(Duration::from_secs(20));
            Ok(())
        }
    }
}

fn serve(
    stream: TcpStream,
    config: Arc<ServerConfig>,
    routes: &Mutex<HashMap<String, Answer>>,
    asked: &Mutex<Vec<String>>,
) -> Option<()> {
    let mut stream = StreamOwned::new(ServerConnection::new(config).ok()?, stream);
    let mut lines = BufReader::new(&mut stream).lines();
    let first = lines.next()?.ok()?;
    let path = first.split(' ').nth(1)?.to_owned();
    let mut host = String::new();
    let mut whole = first;
    for line in lines {
        let line = line.ok()?;
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("host: ") {
            host = value.to_owned();
        }
        whole.push('\n');
        whole.push_str(&line);
    }
    asked
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(whole);
    let answer = routes
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&format!("https://{host}{path}"))
        .cloned();
    send(answer.unwrap_or(Answer::Status(404)), &mut stream).ok()?;
    stream.conn.send_close_notify();
    stream.flush().ok()
}

impl Site {
    pub fn start(folder: &Path) -> Site {
        let names: Vec<String> = HOSTS.iter().map(ToString::to_string).collect();
        let CertifiedKey { cert, signing_key } = generate_simple_self_signed(names).unwrap();
        let certificates = folder.join("site.pem");
        std::fs::write(&certificates, cert.pem()).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let key = PrivateKeyDer::try_from(signing_key.serialize_der()).unwrap();
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.der().clone()], key)
            .unwrap();
        let config = Arc::new(config);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let routes: Shared<HashMap<String, Answer>> = Arc::default();
        let asked: Shared<Vec<String>> = Arc::default();
        let (known, seen) = (Arc::clone(&routes), Arc::clone(&asked));
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (config, known, seen) =
                    (Arc::clone(&config), Arc::clone(&known), Arc::clone(&seen));
                thread::spawn(move || serve(stream, config, &known, &seen));
            }
        });
        Site {
            certificates,
            address,
            routes,
            asked,
        }
    }

    pub fn addresses(&self) -> BTreeMap<String, SocketAddr> {
        HOSTS
            .iter()
            .map(|host| ((*host).to_owned(), self.address))
            .collect()
    }

    pub fn put(&self, address: &str, answer: Answer) {
        self.routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(address.to_owned(), answer);
    }

    pub fn put_folder(&self, address: &str, folder: &Path) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            let bytes = std::fs::read(entry.path()).unwrap();
            self.put(&format!("{address}/{name}"), Answer::File(bytes));
        }
    }

    pub fn asked(&self) -> Vec<String> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}
