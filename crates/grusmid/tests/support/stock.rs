#![allow(dead_code)]

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use grusmi_abi::bridge::Survey;
use grusmi_abi::control::{Call, JobEvent, JobStatus, JobSummary, Launched, Request, RpcError};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::{JobId, LogLine, NodeManifest, job_events};
use grusmi_testkit::processes::Reaped;
use grusmi_testkit::{Target, static_binary};
use grusmid::{Handle, Started};
use serde::de::DeserializeOwned;
use serde_json::{Value, from_value};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::{Instant, sleep};

use crate::nodes::{add_node, ask, launch, stopped};
use crate::support::{
    crash, finished, install_driver, install_program, installed, operator, packaged, run,
};

pub const ORDERS: &str = "orders.txt";
pub const WAITS: &str = "waits.txt";

const OPS: [(&str, &str, &str, &str, &str); 9] = [
    ("count", "count", "observe", "Count {product}", ""),
    (
        "reserve",
        "reserve",
        "change",
        "Set aside {amount} of {product}",
        "",
    ),
    (
        "discard",
        "discard",
        "commit",
        "Discard {product} of {place}",
        "place",
    ),
    ("look", "look_around", "observe", "Look around", ""),
    ("leave", "leave", "observe", "Leave with {code}", ""),
    ("break_off", "leave", "execute", "Break off with {code}", ""),
    ("watch", "wait_for", "observe", "Watch {file}", ""),
    ("hold", "wait_for", "change", "Hold {file}", ""),
    ("fill", "fill", "change", "Fill {megabytes} of memory", ""),
];

pub fn stock_server() -> PathBuf {
    static_binary("grusmi-driver-mcp", Target::Example("stock"))
}

pub fn bare(image: &str, folder: &Path, words: &[&str]) -> NodeManifest {
    let run: Vec<&str> = ["/stock", "/data"].iter().chain(words).copied().collect();
    toml::from_str(&format!(
        r#"
name = "stock"
driver = "mcp"
class = "device"
max_confidentiality = "confidential"
commit = ["stock.discard"]
[settings]
place = "shelf"
confidential = "false"
[box]
image = "{image}"
run = {run:?}
memory_mb = 64
[[box.folders]]
path = {folder:?}
at = "/data"
"#
    ))
    .unwrap()
}

pub async fn survey(
    handle: &Handle,
    node: &NodeManifest,
    approve: bool,
) -> Result<Survey, RpcError> {
    let call = Call::NodeSurvey {
        manifest: Box::new(node.clone()),
        approve: approve.then(|| node.digest()),
    };
    let answer = handle.registry(operator(), call).await?;
    Ok(from_value(answer).unwrap())
}

pub fn signed(bare: &NodeManifest, survey: &Survey) -> NodeManifest {
    let ops = OPS.iter().map(|(name, tool, class, phrase, to)| {
        let surveyed = survey.tool(tool).unwrap();
        let arguments = surveyed.parameters.iter();
        let arguments: BTreeMap<String, String> = arguments
            .map(|parameter| (parameter.name.clone(), format!("{{{}}}", parameter.name)))
            .collect();
        from_value(serde_json::json!({
            "name": name,
            "tool": tool,
            "class": class,
            "mode": name,
            "phrase": phrase,
            "to": to,
            "fingerprint": surveyed.fingerprint,
            "arguments": arguments,
        }))
        .unwrap()
    });
    NodeManifest {
        ops: ops.collect(),
        ..bare.clone()
    }
}

pub struct Shop {
    pub daemon: Started,
    pub node: NodeManifest,
    pub state: TempDir,
    pub shelf: TempDir,
    file: String,
}

pub struct Closed {
    pub node: NodeManifest,
    pub state: TempDir,
    pub shelf: TempDir,
    file: String,
}

impl Closed {
    pub async fn process(&self, through: &[&str]) -> Process {
        let state = self.state.path();
        let config = state.join("daemon.toml");
        fs::write(&config, &self.file).unwrap();
        let (folder, binary) = installed(true);
        let socket = state.join("s");
        let words: Vec<&OsStr> = through
            .iter()
            .map(OsStr::new)
            .chain([binary.as_os_str()])
            .collect();
        let process = Command::new(words[0])
            .args(&words[1..])
            .arg("--config")
            .arg(config)
            .arg("--state-dir")
            .arg(state)
            .arg("--socket")
            .arg(&socket)
            .arg("--api-socket")
            .arg(state.join("a"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let process = Process {
            process: Reaped(process),
            socket,
            _folder: folder,
        };
        let limit = Instant::now() + Duration::from_secs(20);
        while !process.socket.exists() {
            assert!(Instant::now() < limit, "the daemon does not answer");
            sleep(Duration::from_millis(20)).await;
        }
        process
    }

    pub async fn open(self) -> Shop {
        Shop {
            daemon: launch(&self.state, &self.file).await,
            node: self.node,
            state: self.state,
            shelf: self.shelf,
            file: self.file,
        }
    }
}

fn source(name: &str, body: &str) -> String {
    format!("Program {name}\n\n{body}\n")
}

pub struct Process {
    process: Reaped,
    socket: PathBuf,
    _folder: TempDir,
}

impl Process {
    pub async fn ask<T: DeserializeOwned>(&self, call: Call) -> T {
        let request = Request { id: 1, call };
        let mut stream = UnixStream::connect(&self.socket).await.unwrap();
        let line = format!("{}\n", request.to_line());
        stream.write_all(line.as_bytes()).await.unwrap();
        let mut answer = String::new();
        BufReader::new(stream).read_line(&mut answer).await.unwrap();
        let answer: Value = serde_json::from_str(&answer).unwrap();
        from_value(answer["result"].clone()).unwrap_or_else(|_| panic!("{answer}"))
    }
}

pub struct Opening<'o> {
    pub podman: &'o Path,
    pub image: &'o str,
    pub words: &'o [&'o str],
    pub at_once: usize,
}

impl Shop {
    pub async fn unprovided(opening: &Opening<'_>) -> Shop {
        let state = TempDir::new().unwrap();
        let shelf = TempDir::new().unwrap();
        let file = format!(
            "[boxes]\npodman = {:?}\nservers_at_once = {}\n",
            opening.podman, opening.at_once
        );
        let daemon = launch(&state, &file).await;
        install_driver(&daemon.handle, packaged("grusmi-driver-mcp", "mcp")).await;
        let folder = shelf.path().canonicalize().unwrap();
        Shop {
            daemon,
            node: bare(opening.image, &folder, opening.words),
            state,
            shelf,
            file,
        }
    }

    pub async fn open(opening: &Opening<'_>) -> Shop {
        let mut shop = Shop::unprovided(opening).await;
        let survey = survey(shop.handle(), &shop.node, true).await.unwrap();
        shop.node = signed(&shop.node, &survey);
        add_node(shop.handle(), &shop.node).await;
        shop
    }

    pub fn handle(&self) -> &Handle {
        &self.daemon.handle
    }

    pub async fn close(self) -> Closed {
        let (daemon, closed) = self.closed();
        stopped(daemon).await;
        closed
    }

    fn closed(self) -> (Started, Closed) {
        let Shop {
            daemon,
            node,
            state,
            shelf,
            file,
        } = self;
        let closed = Closed {
            node,
            state,
            shelf,
            file,
        };
        (daemon, closed)
    }

    pub async fn again(self) -> Shop {
        let (daemon, closed) = self.closed();
        crash(daemon).await;
        closed.open().await
    }

    pub async fn killed_when(
        self,
        programs: &[(&str, &str)],
        ready: impl AsyncFnOnce(),
    ) -> (Closed, Vec<JobId>) {
        for (name, body) in programs {
            install_program(self.handle(), &source(name, body)).await;
        }
        let closed = self.close().await;
        let mut daemon = closed.process(&[]).await;
        let mut jobs = Vec::new();
        for (name, _) in programs {
            let call = Call::RunProgram {
                name: (*name).to_owned(),
                digest: None,
                arguments: BTreeMap::new(),
                confidential: Vec::new(),
                request_id: None,
            };
            jobs.push(daemon.ask::<Launched>(call).await.job);
        }
        ready().await;
        daemon.process.kill().unwrap();
        daemon.process.wait().unwrap();
        (closed, jobs)
    }

    pub fn bring(&self, file: &str) {
        fs::write(self.shelf.path().join(file), "").unwrap();
    }

    pub async fn run(&self, name: &str, body: &str) -> JobId {
        run(self.handle(), name, &source(name, body)).await
    }

    pub async fn ended(&self, job: JobId) -> JobSummary {
        finished(self.handle().attach(job).await.unwrap()).await
    }

    pub async fn answer(&self, name: &str, body: &str) -> String {
        let job = self.run(name, body).await;
        let ended = self.ended(job).await;
        assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
        ended.output.unwrap()
    }

    pub async fn failure(&self, name: &str, body: &str) -> String {
        let job = self.run(name, body).await;
        let ended = self.ended(job).await;
        assert_eq!(ended.status, JobStatus::Failed, "{ended:?}");
        ended.failure.unwrap()
    }

    pub async fn restarts(&self, job: JobId) -> Vec<String> {
        let lines = self.handle().call(Call::Trace { job }).await.unwrap();
        let lines: Vec<LogLine> = from_value(lines).unwrap();
        let events = job_events(&lines, job).into_iter();
        let nodes = events.filter_map(|event| match event {
            JobEvent::ServerStartedAgain { node, .. } => Some(node),
            _ => None,
        });
        nodes.collect()
    }

    pub async fn approvals(&self) -> Vec<String> {
        let items: Vec<InboxItem> = from_value(ask(self.handle(), Call::Inbox).await).unwrap();
        let requests = items.into_iter().filter_map(|item| match item {
            InboxItem::Approval { request, .. } => Some(request),
            _ => None,
        });
        requests.collect()
    }
}
