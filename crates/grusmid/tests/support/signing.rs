#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::Arc;

use grusmi_abi::bridge::Survey;
use grusmi_abi::control::{Call, JobSummary, RpcError};
use grusmi_abi::registry::{NodeEntry, Status};
use grusmi_abi::session::{
    SessionBegun, SessionGranted, SessionKept, SessionLook, SessionOffer, SessionRow, Wanted,
};
use grusmi_abi::{JobId, NodeManifest};
use grusmi_runtime::DaemonFile;
use grusmid::{Handle, Started, start};
use serde::de::DeserializeOwned;
use serde_json::{Value, from_value};
use tempfile::TempDir;

use crate::nodes::{entry, stopped};
use crate::office::Office;
use crate::server::Server;
use crate::support::{
    FakeClock, crash, driver_pool, finished, install_driver, operator, options, packaged,
};

pub const PORT: u16 = 47_631;
pub const START: &str = "2027-01-01T12:00:00Z";
pub const GUIDE: &str =
    "Program guide\n\nLook up \"a printer\" in docs.example, into found\nReturn found\n";
pub const ANSWER: &str =
    "Program answer\n\nComment \"Which printer?\" on issue \"12\" of acme/shop\nReturn \"told\"\n";

pub struct Bench {
    pub daemon: Started,
    pub office: Office,
    pub server: Server,
    pub clock: Arc<FakeClock>,
    pub state: TempDir,
    pub file: String,
}

pub async fn ask<T: DeserializeOwned>(handle: &Handle, call: Call) -> Result<T, String> {
    let answer: Result<Value, RpcError> = handle.registry(operator(), call).await;
    answer
        .map(|answer| from_value(answer).unwrap())
        .map_err(|error| error.message)
}

async fn launched(state: &TempDir, file: &str, clock: &Arc<FakeClock>) -> Started {
    let mut options = options(state.path());
    options.file = DaemonFile::parse(file).unwrap();
    options.clock = clock.clone();
    start(options, driver_pool(state)).await.unwrap()
}

impl Bench {
    pub async fn open() -> Bench {
        Bench::with("").await
    }

    pub async fn with(file: &str) -> Bench {
        let server = Server::open().await;
        let office = Office::before(server.address).await;
        let state = TempDir::new().unwrap();
        let clock = Arc::new(FakeClock::at(START));
        let daemon = launched(&state, file, &clock).await;
        install_driver(&daemon.handle, packaged("grusmi-driver-mcp", "mcp")).await;
        Bench {
            daemon,
            office,
            server,
            clock,
            state,
            file: file.to_owned(),
        }
    }

    pub async fn ready() -> Bench {
        let bench = Bench::open().await;
        bench.sign_in().await;
        bench.add_node().await;
        bench
    }

    pub fn handle(&self) -> &Handle {
        &self.daemon.handle
    }

    pub async fn again(self) -> Bench {
        let file = self.file.clone();
        self.again_with(&file).await
    }

    pub async fn again_with(self, file: &str) -> Bench {
        crash(self.daemon).await;
        Bench {
            daemon: launched(&self.state, file, &self.clock).await,
            file: file.to_owned(),
            ..self
        }
    }

    pub async fn close(self) {
        stopped(self.daemon).await;
    }

    pub fn place(&self) -> String {
        format!("localhost:{}", self.office.address.port())
    }

    pub fn wanted(&self) -> Wanted {
        Wanted {
            name: "shop".to_owned(),
            url: Some(self.office.url()),
            network: vec![format!("{}/private", self.place())],
            ca_file: Some(self.office.root.display().to_string()),
            ..Wanted::default()
        }
    }

    pub async fn look(&self, wanted: &Wanted, accepted: &[String]) -> Result<SessionLook, String> {
        let call = Call::SessionLook {
            wanted: Box::new(wanted.clone()),
            accepted: accepted.to_vec(),
        };
        ask(self.handle(), call).await
    }

    pub async fn offered(&self, wanted: &Wanted) -> Result<SessionOffer, String> {
        match self.look(wanted, &[self.place()]).await? {
            SessionLook::Offer(offer) => Ok(*offer),
            SessionLook::Leave { address, .. } => Err(format!("it asks to go to {address}")),
        }
    }

    pub async fn begin(&self, offer: &SessionOffer) -> Result<SessionBegun, String> {
        let call = Call::SessionBegin {
            name: offer.name.clone(),
            digest: offer.digest.clone(),
            port: PORT,
        };
        ask(self.handle(), call).await
    }

    pub async fn finish(&self, name: &str, answer: &str) -> Result<SessionGranted, String> {
        let call = Call::SessionFinish {
            name: name.to_owned(),
            answer: answer.to_owned(),
        };
        ask(self.handle(), call).await
    }

    pub async fn granted(&self, wanted: &Wanted) -> Result<SessionGranted, String> {
        let offer = self.offered(wanted).await?;
        let begun = self.begin(&offer).await?;
        let answer = self.office.consent(&begun.url);
        self.finish(&wanted.name, &answer).await
    }

    pub async fn keep(&self, name: &str, digest: &str) -> Result<SessionKept, String> {
        let call = Call::SessionKeep {
            name: name.to_owned(),
            digest: digest.to_owned(),
            keep: true,
        };
        ask(self.handle(), call).await
    }

    pub async fn sign_in_as(&self, wanted: &Wanted) -> SessionKept {
        let granted = self.granted(wanted).await.unwrap();
        self.keep(&wanted.name, &granted.digest).await.unwrap()
    }

    pub async fn sign_in(&self) -> SessionKept {
        self.sign_in_as(&self.wanted()).await
    }

    pub async fn rows(&self) -> Vec<SessionRow> {
        ask(self.handle(), Call::Sessions).await.unwrap()
    }

    pub async fn row(&self) -> SessionRow {
        self.rows().await.remove(0)
    }

    pub fn node_text(&self) -> String {
        let (url, place) = (self.office.url(), self.place());
        let root = self.office.root.display().to_string();
        format!(
            r#"
name = "tracker"
driver = "mcp"
class = "device"
max_confidentiality = "public"
session = "shop"
network = ["{place}/private"]
paths = [{root:?}]

[settings]
url = "{url}"
ca_file = {root:?}
site = "docs.example"
repo = "acme/shop"
confidential = "false"

[[ops]]
name = "search"
tool = "docs_search"
class = "observe"
mode = "search"
phrase = "Look up {{query}} in {{site}}"
to = "site"
fingerprint = ""
arguments = {{ query = "{{query}}" }}

[[ops]]
name = "comment"
tool = "add_comment"
class = "emit"
mode = "comment"
phrase = "Comment {{body}} on issue {{number}} of {{repo}}"
to = "repo"
fingerprint = ""
split = {{ repo = "{{owner}}/{{name}}" }}
arguments = {{ owner = "{{owner}}", repo = "{{name}}", number = "{{number}}", body = "{{body}}" }}
"#
        )
    }

    pub async fn survey(&self, node: &NodeManifest) -> Result<Survey, String> {
        let bare = NodeManifest {
            ops: Vec::new(),
            ..node.clone()
        };
        let call = Call::NodeSurvey {
            approve: Some(bare.digest()),
            manifest: Box::new(bare),
        };
        ask(self.handle(), call).await
    }

    pub async fn node(&self) -> NodeManifest {
        let mut node: NodeManifest = toml::from_str(&self.node_text()).unwrap();
        let survey = self.survey(&node).await.unwrap();
        for op in &mut node.ops {
            op.fingerprint = survey.tool(&op.tool).unwrap().fingerprint.clone();
        }
        node
    }

    pub async fn add(&self, node: &NodeManifest) -> Result<NodeEntry, String> {
        let call = Call::NodeAdd {
            manifest: Box::new(node.clone()),
            approve: None,
        };
        ask(self.handle(), call).await
    }

    pub async fn approve_node(&self, name: &str) {
        let entry = entry(self.handle(), name).await;
        assert_eq!(entry.state, Status::Pending);
        let call = Call::NodeAdd {
            manifest: Box::new(entry.manifest),
            approve: Some(entry.digest),
        };
        let _: Value = ask(self.handle(), call).await.unwrap();
    }

    pub async fn add_node(&self) -> NodeManifest {
        let node = self.node().await;
        self.add(&node).await.unwrap();
        self.approve_node(&node.name).await;
        node
    }

    pub async fn started(&self, name: &str) -> Result<JobId, String> {
        let call = Call::RunProgram {
            name: name.to_owned(),
            digest: None,
            arguments: BTreeMap::new(),
            confidential: Vec::new(),
            request_id: None,
        };
        let launched: Value = ask(self.handle(), call).await?;
        Ok(from_value(launched["job"].clone()).unwrap())
    }

    pub async fn ended(&self, name: &str) -> JobSummary {
        let job = self.started(name).await.unwrap();
        finished(self.handle().attach(job).await.unwrap()).await
    }
}
