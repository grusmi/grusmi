#![allow(dead_code)]

#[path = "../../../grusmi-egress/tests/support/mod.rs"]
pub mod egress;
pub mod local;
pub mod office;
pub mod server;

use std::collections::BTreeMap;
use std::sync::Arc;

use egress::{FakeNetwork, PUBLIC, serve};
use grusmi_abi::Confidentiality;
use grusmi_abi::NodeManifest;
use grusmi_abi::bridge::{SURVEY_OP, Survey};
use grusmi_driver_mcp::Mcp;
use grusmi_egress::{Limits, ProxyHandle};
use grusmi_hal::{DeviceCall, DeviceDriver, Driver, DriverError};
use serde_json::{Value, json};
use server::Server;

pub const KEY: &str = "ghp-hunter2-hunter2";

const NODE: &str = r#"
name = "tracker"
driver = "mcp"
class = "device"
max_confidentiality = "confidential"

[settings]
url = "http://mcp.test/mcp"
site = "mcp.test"
repo = "acme/shop"

[[ops]]
name = "search"
tool = "docs_search"
class = "observe"
phrase = "Look up {query} in {site}"
to = "site"
fingerprint = "$docs_search"
arguments = { query = "{query}", limit = "5" }

[[ops]]
name = "comment"
tool = "add_comment"
class = "emit"
phrase = "Comment {body} on issue {number} of {repo}"
to = "repo"
fingerprint = "$add_comment"
split = { repo = "{owner}/{name}" }
arguments = { owner = "{owner}", repo = "{name}", number = "{number}", body = "{body}" }
"#;

pub struct Desk {
    pub mcp: Arc<Mcp>,
    pub network: Arc<FakeNetwork>,
    _proxy: ProxyHandle,
}

pub fn call(op: &str, arguments: Value) -> DeviceCall {
    DeviceCall {
        op: op.to_owned(),
        arguments,
        idempotency_key: None,
        confidentiality: Confidentiality::Public,
        scope: Vec::new(),
        resolved: None,
    }
}

pub fn look() -> DeviceCall {
    call(
        "node.search",
        json!({ "query": "a printer", "site": "mcp.test" }),
    )
}

pub fn comment(number: &str, body: &str) -> DeviceCall {
    call(
        "node.comment",
        json!({ "body": body, "number": number, "repo": "acme/shop" }),
    )
}

pub fn reason<T: std::fmt::Debug>(answer: Result<T, DriverError>) -> String {
    match answer {
        Err(DriverError::Permanent { reason }) => reason,
        other => panic!("not a permanent failure: {other:?}"),
    }
}

impl Desk {
    pub fn closed(server: &Server) -> Desk {
        let network = Arc::new(FakeNetwork::to(server.address).answering(&[PUBLIC]));
        let (stream, proxy) = serve(&["mcp.test:80"], Limits::default(), &network);
        Desk {
            mcp: Arc::new(Mcp::new(stream)),
            network,
            _proxy: proxy,
        }
    }

    pub async fn configure(&self, node: &NodeManifest, key: Option<&str>) {
        let secrets: BTreeMap<String, Vec<u8>> = key
            .map(|key| ("key".to_owned(), key.as_bytes().to_vec()))
            .into_iter()
            .collect();
        self.mcp
            .configure(&node.settings_with_ops(), &secrets)
            .await
            .unwrap();
    }

    pub async fn survey(&self) -> Result<Survey, DriverError> {
        let text = self.mcp.call(&call(SURVEY_OP, json!({}))).await?;
        Ok(serde_json::from_str(&text).unwrap())
    }

    pub async fn with(
        server: &Server,
        key: Option<&str>,
        change: impl FnOnce(&mut NodeManifest),
    ) -> Desk {
        let mut node = approved(server).await;
        change(&mut node);
        let desk = Desk::closed(server);
        desk.configure(&node, key).await;
        desk
    }

    pub async fn open(server: &Server) -> Desk {
        Desk::with(server, None, |_| {}).await
    }

    pub async fn call(&self, call: &DeviceCall) -> Result<String, DriverError> {
        self.mcp.call(call).await
    }
}

pub fn draft() -> NodeManifest {
    toml::from_str(NODE).unwrap()
}

pub async fn approved(server: &Server) -> NodeManifest {
    let mut node = draft();
    let desk = Desk::closed(server);
    let bare = NodeManifest {
        ops: Vec::new(),
        ..node.clone()
    };
    desk.configure(&bare, None).await;
    let survey = desk.survey().await.unwrap();
    for op in &mut node.ops {
        let tool = survey.tool(&op.tool).unwrap();
        op.fingerprint = tool.fingerprint.clone();
    }
    node
}
