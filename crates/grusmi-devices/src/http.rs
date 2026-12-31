use std::sync::Arc;

use grusmi_abi::device::{DriverClass, Manifest, OpClass, OpSpec};
use grusmi_abi::exe::Scope;
use grusmi_abi::network::{Host, split_authority};
use grusmi_abi::{Confidentiality, LARGEST_IMAGE};
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError, IMAGES_FLAG};
use http::StatusCode;
use serde_json::{Value, json};
use url::Url;

use crate::table::{SCOPE_FLAG, SOURCE_LIMIT, whole_text};

const GET: &str = "http.get";
const DEFAULT_PORTS: [u16; 2] = [80, 443];

fn permanent(reason: impl Into<String>) -> DriverError {
    DriverError::Permanent {
        reason: reason.into(),
    }
}

fn refused(target: impl Into<String>) -> DriverError {
    DriverError::OutOfScope {
        op: GET.to_owned(),
        target: target.into(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Allowed {
    host: Host,
    port: Option<u16>,
}

impl Allowed {
    fn parse(entry: &str) -> Result<Allowed, String> {
        let entry = entry.trim();
        let (host, port) =
            split_authority(entry).map_err(|reason| format!("allowed host {entry:?}: {reason}"))?;
        Ok(Allowed { host, port })
    }

    fn admits_port(&self, port: u16) -> bool {
        match self.port {
            Some(allowed) => allowed == port,
            None => DEFAULT_PORTS.contains(&port),
        }
    }
}

fn parse(arguments: &Value) -> Result<Url, DriverError> {
    if arguments.get("_raw").is_some() {
        return Err(permanent("the arguments are malformed JSON"));
    }
    let text = arguments
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| permanent("missing argument `url`"))?;
    let url = Url::parse(text).map_err(|error| permanent(format!("invalid url: {error}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(permanent(
            "the scheme of the url is not allowed, only http and https",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(permanent("a url with user information is not allowed"));
    }
    Ok(url)
}

fn admit(arguments: &Value, scope: &[Scope], hosts: &[Allowed]) -> Result<Url, DriverError> {
    let url = parse(arguments)?;
    let host = url
        .host_str()
        .ok_or_else(|| permanent("invalid url: it has no host"))?
        .to_lowercase();
    let in_scope = scope.is_empty()
        || scope
            .iter()
            .any(|scope| matches!(scope, Scope::Host(allowed) if *allowed == host));
    if !in_scope {
        return Err(refused(host));
    }
    let destination = Host::parse(&host).ok();
    let mut listed = hosts
        .iter()
        .filter(|allowed| Some(&allowed.host) == destination.as_ref())
        .peekable();
    if listed.peek().is_none() {
        return Err(refused(host));
    }
    let port = url
        .port_or_known_default()
        .ok_or_else(|| permanent("invalid url: it has no port"))?;
    if !listed.any(|allowed| allowed.admits_port(port)) {
        return Err(refused(format!("{host}:{port}")));
    }
    Ok(url)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fetched {
    pub status: u16,
    pub body: Vec<u8>,
}

pub trait Fetch: Send + Sync {
    fn fetch<'a>(&'a self, url: Url, limit: usize) -> BoxFuture<'a, Result<Fetched, DriverError>>;
}

struct Offline;

impl Fetch for Offline {
    fn fetch<'a>(&'a self, _: Url, _: usize) -> BoxFuture<'a, Result<Fetched, DriverError>> {
        Box::pin(async { Err(DriverError::Unavailable) })
    }
}

pub struct HttpDriver {
    hosts: Vec<Allowed>,
    fetch: Arc<dyn Fetch>,
}

impl HttpDriver {
    pub const BODY_LIMIT: usize = SOURCE_LIMIT;

    pub fn with_fetch<'h>(
        hosts: impl IntoIterator<Item = &'h str>,
        fetch: Arc<dyn Fetch>,
    ) -> Result<HttpDriver, String> {
        let hosts = hosts
            .into_iter()
            .map(Allowed::parse)
            .collect::<Result<Vec<Allowed>, String>>()?;
        Ok(HttpDriver { hosts, fetch })
    }

    pub fn without_network() -> HttpDriver {
        HttpDriver {
            hosts: Vec::new(),
            fetch: Arc::new(Offline),
        }
    }

    pub fn refused(target: impl Into<String>) -> DriverError {
        refused(target)
    }

    async fn body(&self, call: &DeviceCall, limit: usize) -> Result<Vec<u8>, DriverError> {
        if call.op != GET {
            return Err(DriverError::UnknownOperation {
                op: call.op.clone(),
            });
        }
        let url = admit(&call.arguments, &call.scope, &self.hosts)?;
        let Fetched { status, body } = self.fetch.fetch(url, limit).await?;
        let status = StatusCode::from_u16(status).map_err(|error| permanent(error.to_string()))?;
        if !status.is_success() {
            return Err(permanent(format!("the server answered {status}")));
        }
        Ok(body)
    }
}

pub fn http_manifest() -> Manifest {
    Manifest {
        driver: "http".to_owned(),
        version: 1,
        class: DriverClass::Device,
        abi: vec![1],
        flags: vec![SCOPE_FLAG.to_owned(), IMAGES_FLAG.to_owned()],
        ops: vec![OpSpec {
            name: GET.to_owned(),
            description: "Fetch a URL with GET; only http and https on allowed hosts".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": { "url": { "type": "string" } },
                "required": ["url"]
            }),
            confidentiality: Confidentiality::Public,
            exports: true,
            effects: false,
            class: OpClass::Observe,
            mode: None,
            destinations: vec!["url".to_owned()],
            phrases: vec!["Fetch {url}".to_owned()],
            returns: None,
        }],
    }
}

impl Driver for HttpDriver {
    fn describe(&self) -> Manifest {
        http_manifest()
    }
}

impl DeviceDriver for HttpDriver {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move {
            let body = self.body(call, HttpDriver::BODY_LIMIT).await?;
            whole_text(body).map_err(|problem| permanent(format!("the answer {problem}")))
        })
    }

    fn look<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<Vec<u8>, DriverError>> {
        Box::pin(self.body(call, LARGEST_IMAGE))
    }
}
