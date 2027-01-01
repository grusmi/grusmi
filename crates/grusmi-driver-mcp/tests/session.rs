mod support;

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use grusmi_abi::NodeManifest;
use grusmi_abi::bridge::SURVEY_OP;
use grusmi_abi::session::{KeyAnswer, KeyRequest};
use grusmi_driver_mcp::Mcp;
use grusmi_egress::{BoxFuture, Dialer, Limits, Line, LocalServer, Proxy, ProxyHandle};
use grusmi_hal::{DeviceCall, DeviceDriver, Driver, DriverError};
use serde_json::{Value, json};
use support::egress::{FakeNetwork, PUBLIC};
use support::server::{Say, Server, failed, search, text};
use support::{approved, call, comment, look, reason};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

const FIRST: &str = "at-hunter2-one-Zq9";
const SECOND: &str = "at-hunter2-two-Zq9";

#[derive(Clone)]
struct Drawer {
    answers: Arc<Mutex<VecDeque<KeyAnswer>>>,
    asked: Arc<Mutex<Vec<KeyRequest>>>,
}

fn key(text: &str) -> KeyAnswer {
    KeyAnswer::Key(text.to_owned())
}

impl Drawer {
    fn with(answers: &[KeyAnswer]) -> Drawer {
        Drawer {
            answers: Arc::new(Mutex::new(answers.iter().cloned().collect())),
            asked: Arc::default(),
        }
    }

    fn refusals(&self) -> Vec<bool> {
        let asked = self.asked.lock().unwrap();
        asked
            .iter()
            .map(|request| request.refused.is_some())
            .collect()
    }
}

impl LocalServer for Drawer {
    fn open(&self) -> BoxFuture<'_, Option<Line>> {
        let drawer = self.clone();
        let (near, far) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(far);
            let mut line = String::new();
            BufReader::new(reader).read_line(&mut line).await.unwrap();
            drawer
                .asked
                .lock()
                .unwrap()
                .push(serde_json::from_str(&line).unwrap());
            let answer = {
                let mut answers = drawer.answers.lock().unwrap();
                match answers.len() {
                    1 => answers[0].clone(),
                    _ => answers.pop_front().unwrap(),
                }
            };
            let text = format!("{}\n", serde_json::to_string(&answer).unwrap());
            writer.write_all(text.as_bytes()).await.unwrap();
        });
        let (reader, writer) = tokio::io::split(near);
        Box::pin(async move {
            Some(Line {
                reader: Box::new(reader),
                writer: Box::new(writer),
                held: Box::new(()),
            })
        })
    }
}

struct Signed {
    mcp: Mcp,
    _proxy: ProxyHandle,
}

impl Signed {
    async fn open(server: &Server, drawer: &Drawer) -> Signed {
        let node = NodeManifest {
            session: Some("shop".to_owned()),
            ..approved(server).await
        };
        let network = Arc::new(FakeNetwork::to(server.address).answering(&[PUBLIC]));
        let (driver, daemon) = UnixStream::pair().unwrap();
        let proxy = Proxy {
            node: "tracker".to_owned(),
            rules: vec!["mcp.test:80".parse().unwrap()],
            limits: Limits::default(),
            dialer: Dialer::new(network),
            server: None,
            session: Some(Arc::new(drawer.clone())),
        };
        let proxy = proxy.serve(daemon);
        let mcp = Mcp::new(driver);
        let settings = node.settings_with_ops();
        mcp.configure(&settings, &BTreeMap::new()).await.unwrap();
        Signed { mcp, _proxy: proxy }
    }

    async fn call(&self, call: &DeviceCall) -> Result<String, DriverError> {
        self.mcp.call(call).await
    }
}

fn bearer(seen: &support::server::Seen) -> String {
    seen.headers
        .get("authorization")
        .cloned()
        .unwrap_or_default()
}

fn unauthorized(challenge: &str) -> Say {
    let header = ("WWW-Authenticate".to_owned(), challenge.to_owned());
    Say::Status(401, vec![header], String::new())
}

#[tokio::test]
async fn every_request_carries_the_key_of_the_moment() {
    let server = Server::open().await;
    let drawer = Drawer::with(&[key(FIRST)]);
    let signed = Signed::open(&server, &drawer).await;
    signed.call(&look()).await.unwrap();
    for method in ["server/discover", "tools/list", "tools/call"] {
        let seen = server.seen(method);
        assert_eq!(
            bearer(seen.last().unwrap()),
            format!("Bearer {FIRST}"),
            "{method}"
        );
    }
    drawer.answers.lock().unwrap()[0] = key(SECOND);
    signed.call(&look()).await.unwrap();
    let seen = server.calls();
    assert_eq!(bearer(seen.last().unwrap()), format!("Bearer {SECOND}"));
}

#[tokio::test]
async fn a_refused_key_is_changed_once_and_the_call_repeated() {
    for asked in [look(), comment("7", "hello")] {
        let server = Server::open().await;
        let answers = [FIRST, FIRST, FIRST, SECOND].map(key);
        let drawer = Drawer::with(&answers);
        let signed = Signed::open(&server, &drawer).await;
        server.answering(|seen| {
            let is_old = seen.method() == "tools/call" && bearer(seen).ends_with(FIRST);
            is_old.then(|| unauthorized("Bearer error=\"invalid_token\""))
        });
        assert_eq!(signed.call(&asked).await.unwrap(), "found it");
        assert_eq!(server.calls().len(), 2);
        assert_eq!(drawer.refusals(), [false, false, false, true]);
    }
}

#[tokio::test]
async fn a_server_that_keeps_refusing_ends_the_line_without_doubt() {
    let server = Server::open().await;
    let drawer = Drawer::with(&[key(FIRST)]);
    let signed = Signed::open(&server, &drawer).await;
    server.on_call(|_| unauthorized("Bearer"));
    let told = reason(signed.call(&comment("7", "hello")).await);
    assert!(told.contains("does not accept your session shop"), "{told}");
    assert!(!told.contains("may have taken effect"), "{told}");
    assert_eq!(server.calls().len(), 2);
}

#[tokio::test]
async fn a_session_that_ended_is_told_before_anything_is_sent() {
    let server = Server::open().await;
    let ended = "your session shop ended: sign in again with grusmi session start shop";
    let drawer = Drawer::with(&[KeyAnswer::Unable(ended.to_owned())]);
    let signed = Signed::open(&server, &drawer).await;
    let before = server.seen("tools/list").len();
    assert_eq!(reason(signed.call(&comment("7", "hello")).await), ended);
    assert_eq!(server.seen("tools/list").len(), before);
    assert!(server.calls().is_empty());
}

#[tokio::test]
async fn a_permission_that_is_missing_is_named_with_its_command() {
    let server = Server::open().await;
    let drawer = Drawer::with(&[key(FIRST)]);
    let signed = Signed::open(&server, &drawer).await;
    let forbidden = |challenge: &'static str| {
        server.on_call(move |_| {
            let header = ("WWW-Authenticate".to_owned(), challenge.to_owned());
            Say::Status(403, vec![header], String::new())
        });
    };
    forbidden("Bearer error=\"insufficient_scope\", scope=\"chat:write files:read\"");
    let told = reason(signed.call(&comment("7", "hello")).await);
    assert!(
        told.contains("the permission chat:write and files:read"),
        "{told}"
    );
    let command = "grusmi session start shop --add-scope chat:write --add-scope files:read";
    assert!(told.ends_with(command), "{told}");
    assert_eq!(server.calls().len(), 1);
    for challenge in [
        "Bearer error=\"insufficient_scope\", scope=\"a\\\"; rm -rf /\"",
        "Bearer error=\"insufficient_scope\"",
        "Bearer scope=\"chat:write\"",
    ] {
        forbidden(challenge);
        let told = reason(signed.call(&comment("7", "hello")).await);
        assert!(
            told.contains("HTTP 403") && !told.contains("rm -rf"),
            "{told}"
        );
    }
}

#[tokio::test]
async fn a_server_cannot_make_the_bridge_repeat_its_key() {
    let echo = format!("you sent {FIRST}");
    let server = Server::open().await;
    let drawer = Drawer::with(&[key(FIRST)]);
    let signed = Signed::open(&server, &drawer).await;
    let hidden = "you sent [secret]";
    let said = echo.clone();
    server.on_call(move |_| text(&said));
    assert_eq!(signed.call(&look()).await.unwrap(), hidden);
    let said = echo.clone();
    server.on_call(move |_| failed(&said));
    assert!(reason(signed.call(&look()).await).contains(hidden));
    let said = echo.clone();
    server.on_call(move |_| Say::Error(200, -32_000, said.clone()));
    assert!(reason(signed.call(&look()).await).contains(hidden));
    let mut tool = search();
    tool["description"] = Value::String(echo);
    server.offer(vec![tool]);
    let survey = signed.call(&call(SURVEY_OP, json!({}))).await.unwrap();
    assert!(
        survey.contains(hidden) && !survey.contains("hunter2"),
        "{survey}"
    );
}
