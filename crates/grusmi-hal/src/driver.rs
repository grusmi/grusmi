use std::collections::{BTreeMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use grusmi_abi::device::{DriverClass, Manifest};
use grusmi_abi::exe::Scope;
use grusmi_abi::{
    Confidentiality, CpuError, CpuRequest, CpuResponse, Dur, Finish, JobId, ToolCall, Usage,
    normalize_path,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_stream::{Stream, StreamExt};

use crate::allowance::Allowance;

pub const RESOLVE_FLAG: &str = "resolve";
pub const IMAGES_FLAG: &str = "images";

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DriverError {
    Transient { retry_after: Option<Dur> },
    Permanent { reason: String },
    PromptTooLong { reason: String },
    Unavailable,
    AbiMismatch { ours: Vec<u32>, theirs: Vec<u32> },
    InterfaceMismatch { ours: String, theirs: String },
    UnknownOperation { op: String },
    OutOfScope { op: String, target: String },
}

impl From<DriverError> for CpuError {
    fn from(error: DriverError) -> CpuError {
        match error {
            DriverError::Transient { retry_after } => CpuError::Transient { retry_after },
            DriverError::Unavailable => CpuError::Unavailable,
            DriverError::Permanent { reason } => CpuError::Permanent { reason },
            DriverError::PromptTooLong { reason } => CpuError::PromptTooLong { reason },
            DriverError::AbiMismatch { ours, theirs } => CpuError::Permanent {
                reason: format!(
                    "driver ABI revision mismatch: the kernel supports {ours:?} and the driver supports {theirs:?}"
                ),
            },
            DriverError::InterfaceMismatch { ours, theirs } => CpuError::Permanent {
                reason: format!(
                    "driver interface hash mismatch: the kernel has {ours} and the driver has {theirs}"
                ),
            },
            DriverError::UnknownOperation { op } => CpuError::Permanent {
                reason: format!("the driver has no operation `{op}`"),
            },
            DriverError::OutOfScope { op, target } => CpuError::Permanent {
                reason: format!(
                    "EPERM: out of scope: {}",
                    grusmi_abi::operation_label(&op, &target)
                ),
            },
        }
    }
}

impl From<CpuError> for DriverError {
    fn from(error: CpuError) -> DriverError {
        match error {
            CpuError::Transient { retry_after } => DriverError::Transient { retry_after },
            CpuError::Permanent { reason } | CpuError::ImageLost { reason } => {
                DriverError::Permanent { reason }
            }
            CpuError::PromptTooLong { reason } => DriverError::PromptTooLong { reason },
            CpuError::Unavailable => DriverError::Unavailable,
        }
    }
}

pub trait Driver: Send + Sync {
    fn describe(&self) -> Manifest;

    fn configure<'a>(
        &'a self,
        _settings: &'a BTreeMap<String, String>,
        _secrets: &'a BTreeMap<String, Vec<u8>>,
    ) -> BoxFuture<'a, Result<(), DriverError>> {
        Box::pin(async { Ok(()) })
    }

    fn probe(&self) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }

    fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CoreEvent {
    Text(String),
    ToolCall(ToolCall),
    Usage(Usage),
    Quota(u64),
    Finish(Finish),
    Echo(String),
}

pub type CoreStream = Pin<Box<dyn Stream<Item = Result<CoreEvent, DriverError>> + Send>>;

pub trait CoreDriver: Driver {
    fn generate(&self, request: CpuRequest) -> CoreStream;
}

pub trait AcceleratorDriver: Driver {
    fn run<'a>(
        &'a self,
        op: &'a str,
        input: &'a Value,
    ) -> BoxFuture<'a, Result<Value, DriverError>>;
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceCall {
    pub op: String,
    pub arguments: Value,
    pub idempotency_key: Option<String>,
    pub confidentiality: Confidentiality,
    pub scope: Vec<Scope>,
    pub resolved: Option<String>,
}

pub trait DeviceDriver: Driver {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>>;

    fn look<'a>(&'a self, _call: &'a DeviceCall) -> BoxFuture<'a, Result<Vec<u8>, DriverError>> {
        Box::pin(async {
            Err(DriverError::Permanent {
                reason: "the driver does not bring images".to_owned(),
            })
        })
    }

    fn ready(&self) -> BoxFuture<'_, Result<(), DriverError>> {
        Box::pin(async { Ok(()) })
    }

    fn for_job(&self, _job: JobId) -> Option<Arc<dyn DeviceDriver>> {
        None
    }

    fn resolve<'a>(
        &'a self,
        _op: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<Option<String>, DriverError>> {
        Box::pin(async move { Ok(lexical_path(arguments)) })
    }
}

pub fn lexical_path(arguments: &Value) -> Option<String> {
    arguments
        .get("path")
        .and_then(Value::as_str)
        .and_then(normalize_path)
}

fn with_distinct_ids(mut calls: Vec<ToolCall>) -> Vec<ToolCall> {
    let given: HashSet<String> = calls.iter().map(|call| call.id.clone()).collect();
    if given.len() == calls.len() {
        return calls;
    }
    let mut used = HashSet::new();
    for call in &mut calls {
        if used.contains(&call.id) {
            call.id = (2_u64..)
                .map(|number| format!("{}_{number}", call.id))
                .find(|id| !given.contains(id) && !used.contains(id))
                .expect("some number is free");
        }
        used.insert(call.id.clone());
    }
    calls
}

pub async fn fold(mut stream: CoreStream) -> Result<CpuResponse, CpuError> {
    let mut text: Option<String> = None;
    let mut tool_calls = Vec::new();
    let mut usage = Usage::default();
    let mut echo = None;
    let mut allowance = Allowance::default();
    while let Some(event) = stream.next().await {
        let event = event?;
        allowance.admit(&event)?;
        match event {
            CoreEvent::Text(fragment) => text.get_or_insert_with(String::new).push_str(&fragment),
            CoreEvent::ToolCall(call) => tool_calls.push(call),
            CoreEvent::Usage(latest) => usage = latest,
            CoreEvent::Quota(_) => {}
            CoreEvent::Echo(given) => echo = Some(given),
            CoreEvent::Finish(finish) => {
                return Ok(CpuResponse {
                    text,
                    tool_calls: with_distinct_ids(tool_calls),
                    finish,
                    usage,
                    echo,
                });
            }
        }
    }
    Err(CpuError::Transient { retry_after: None })
}

pub fn core_manifest(driver: impl Into<String>) -> Manifest {
    Manifest {
        driver: driver.into(),
        version: 1,
        class: DriverClass::Core,
        abi: vec![1],
        flags: Vec::new(),
        ops: Vec::new(),
    }
}

pub fn events_of(response: CpuResponse) -> Vec<CoreEvent> {
    let text = response.text.map(CoreEvent::Text);
    let calls = response.tool_calls.into_iter().map(CoreEvent::ToolCall);
    let echo = response.echo.map(CoreEvent::Echo);
    let end = [
        CoreEvent::Usage(response.usage),
        CoreEvent::Finish(response.finish),
    ];
    text.into_iter()
        .chain(calls)
        .chain(echo)
        .chain(end)
        .collect()
}

type ResponseFuture = Pin<Box<dyn Future<Output = Result<CpuResponse, CpuError>> + Send>>;

struct ResponseStream {
    pending: Option<ResponseFuture>,
    queued: VecDeque<Result<CoreEvent, DriverError>>,
}

impl Stream for ResponseStream {
    type Item = Result<CoreEvent, DriverError>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(future) = self.pending.as_mut() {
            match future.as_mut().poll(context) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(result) => {
                    self.pending = None;
                    self.queued = match result {
                        Ok(response) => events_of(response).into_iter().map(Ok).collect(),
                        Err(error) => VecDeque::from([Err(DriverError::from(error))]),
                    };
                }
            }
        }
        Poll::Ready(self.queued.pop_front())
    }
}

pub fn stream_from(
    future: impl Future<Output = Result<CpuResponse, CpuError>> + Send + 'static,
) -> CoreStream {
    Box::pin(ResponseStream {
        pending: Some(Box::pin(future)),
        queued: VecDeque::new(),
    })
}

pub fn stream_of(result: Result<CpuResponse, CpuError>) -> CoreStream {
    stream_from(std::future::ready(result))
}
