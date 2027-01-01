use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use grusmi_abi::NodeManifest;
use grusmi_abi::bridge::{SURVEY_OP, Survey};
use grusmi_driver_mcp::Mcp;
use grusmi_egress::{
    BoxFuture, Dialer, HostNetwork, Limits, Line, LocalServer, Proxy, ProxyHandle,
};
use grusmi_hal::{DeviceCall, DeviceDriver, Driver, DriverError};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tokio::net::UnixStream;

use super::call;

const NODE: &str = r#"
name = "stock"
driver = "mcp"
class = "device"
max_confidentiality = "confidential"

[box]
image = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
run = ["stock-mcp"]

[[ops]]
name = "count"
tool = "count"
class = "observe"
phrase = "Count the stock of {product}"
fingerprint = "$count"
arguments = { product = "{product}" }

[[ops]]
name = "reserve"
tool = "reserve"
class = "change"
phrase = "Reserve {amount} of {product}"
fingerprint = "$reserve"
arguments = { product = "{product}", amount = "{amount}" }
"#;

pub enum Act {
    Say(Vec<String>),
    Leave,
}

type Brain = Box<dyn FnMut(usize, &Value) -> Option<Act> + Send>;

#[derive(Default)]
struct Mind {
    starts: usize,
    is_shut: bool,
    is_earlier: bool,
    seen: Vec<Value>,
    brain: Option<Brain>,
}

#[derive(Clone, Default)]
pub struct Shop(Arc<Mutex<Mind>>);

pub fn result(question: &Value, result: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": question["id"], "result": result }).to_string()
}

pub fn error(question: &Value, code: i64) -> String {
    let error = json!({ "code": code, "message": "no" });
    json!({ "jsonrpc": "2.0", "id": question["id"], "error": error }).to_string()
}

pub fn told(question: &Value, text: &str) -> String {
    let content = json!([{ "type": "text", "text": text }]);
    result(
        question,
        json!({ "resultType": "complete", "content": content }),
    )
}

fn tool(name: &str, parameters: &[(&str, &str)], reads: bool) -> Value {
    let properties: BTreeMap<&str, Value> = parameters
        .iter()
        .map(|(name, kind)| (*name, json!({ "type": kind })))
        .collect();
    let required: Vec<&str> = parameters.iter().map(|(name, _)| *name).collect();
    json!({
        "name": name,
        "inputSchema": { "type": "object", "properties": properties, "required": required },
        "annotations": { "readOnlyHint": reads },
    })
}

fn tools() -> Value {
    json!([
        tool("count", &[("product", "string")], true),
        tool(
            "reserve",
            &[("product", "string"), ("amount", "integer")],
            false
        ),
    ])
}

fn usual(question: &Value, is_earlier: bool) -> Act {
    let answer = match question["method"].as_str().unwrap_or_default() {
        "server/discover" if is_earlier => error(question, -32_601),
        "server/discover" => result(
            question,
            json!({ "supportedVersions": ["2026-07-28"], "capabilities": { "tools": {} } }),
        ),
        "initialize" if is_earlier => result(
            question,
            json!({ "protocolVersion": "2025-06-18", "capabilities": { "tools": {} } }),
        ),
        "tools/list" => result(question, json!({ "tools": tools() })),
        "tools/call" => told(question, &format!("done {}", question["params"]["name"])),
        _ => return Act::Say(Vec::new()),
    };
    Act::Say(vec![answer])
}

impl Shop {
    pub fn earlier() -> Shop {
        let shop = Shop::default();
        shop.0.lock().unwrap().is_earlier = true;
        shop
    }

    pub fn thinking(
        self,
        brain: impl FnMut(usize, &Value) -> Option<Act> + Send + 'static,
    ) -> Shop {
        self.0.lock().unwrap().brain = Some(Box::new(brain));
        self
    }

    pub fn shut(&self) {
        self.0.lock().unwrap().is_shut = true;
    }

    pub fn starts(&self) -> usize {
        self.0.lock().unwrap().starts
    }

    pub fn seen(&self) -> Vec<Value> {
        self.0.lock().unwrap().seen.clone()
    }

    pub fn methods(&self) -> Vec<String> {
        let seen = self.seen();
        let methods = seen
            .iter()
            .filter_map(|message| message["method"].as_str().map(str::to_owned));
        methods.collect()
    }

    pub fn calls(&self, tool: &str) -> usize {
        let seen = self.seen();
        let called = seen.iter().filter(|message| {
            message["method"] == "tools/call" && message["params"]["name"] == tool
        });
        called.count()
    }

    async fn serve(self, number: usize, stream: DuplexStream) {
        let (reader, mut writer) = tokio::io::split(stream);
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let message: Value = serde_json::from_str(&line).unwrap();
            let act = {
                let mut mind = self.0.lock().unwrap();
                mind.seen.push(message.clone());
                let own = mind
                    .brain
                    .as_mut()
                    .and_then(|brain| brain(number, &message));
                own.unwrap_or_else(|| usual(&message, mind.is_earlier))
            };
            let Act::Say(lines) = act else {
                return;
            };
            for line in lines {
                if writer
                    .write_all(format!("{line}\n").as_bytes())
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
    }
}

impl LocalServer for Shop {
    fn open(&self) -> BoxFuture<'_, Option<Line>> {
        Box::pin(async {
            let number = {
                let mut mind = self.0.lock().unwrap();
                if mind.is_shut {
                    return None;
                }
                mind.starts += 1;
                mind.starts
            };
            let (near, far) = tokio::io::duplex(64 * 1024);
            tokio::spawn(self.clone().serve(number, far));
            let (reader, writer) = tokio::io::split(near);
            Some(Line {
                reader: Box::new(reader),
                writer: Box::new(writer),
                held: Box::new(()),
            })
        })
    }
}

pub struct Counter {
    pub mcp: Arc<Mcp>,
    _proxy: ProxyHandle,
}

impl Counter {
    fn bare(shop: &Shop) -> Counter {
        let (driver, daemon) = UnixStream::pair().unwrap();
        let proxy = Proxy {
            node: "stock".to_owned(),
            rules: Vec::new(),
            limits: Limits::default(),
            dialer: Dialer::new(Arc::new(HostNetwork)),
            server: Some(Arc::new(shop.clone())),
            session: None,
        };
        Counter {
            mcp: Arc::new(Mcp::new(driver)),
            _proxy: proxy.serve(daemon),
        }
    }

    async fn configure(&self, node: &NodeManifest) {
        let settings = node.settings_with_ops();
        self.mcp
            .configure(&settings, &BTreeMap::new())
            .await
            .unwrap();
    }

    pub async fn survey(&self) -> Result<Survey, DriverError> {
        let text = self.mcp.call(&call(SURVEY_OP, json!({}))).await?;
        Ok(serde_json::from_str(&text).unwrap())
    }

    pub async fn with(shop: &Shop, settings: &[(&str, &str)]) -> Counter {
        let mut node: NodeManifest = toml::from_str(NODE).unwrap();
        let settings = settings
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()));
        node.settings.extend(settings);
        let model = Shop::default();
        let asked = Counter::bare(&model);
        let bare = NodeManifest {
            ops: Vec::new(),
            ..node.clone()
        };
        asked.configure(&bare).await;
        let survey = asked.survey().await.unwrap();
        for op in &mut node.ops {
            op.fingerprint = survey.tool(&op.tool).unwrap().fingerprint.clone();
        }
        let counter = Counter::bare(shop);
        counter.configure(&node).await;
        counter
    }

    pub async fn open(shop: &Shop) -> Counter {
        Counter::with(shop, &[]).await
    }

    pub async fn call(&self, call: &DeviceCall) -> Result<String, DriverError> {
        self.mcp.call(call).await
    }
}

pub fn count() -> DeviceCall {
    call("node.count", json!({ "product": "flour" }))
}

pub fn reserve() -> DeviceCall {
    call("node.reserve", json!({ "product": "flour", "amount": "3" }))
}
