#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use grusmi_abi::device::{DriverClass, Manifest, OpClass, OpSpec};
use grusmi_abi::{CacheHint, Confidentiality, CpuRequest, Dur, Finish, Message, ToolSpec, Usage};
use grusmi_devices::FileDriver;
use grusmi_driver::{
    RemoteAccelerator, RemoteCore, RemoteDevice, connect, serve_accelerator, serve_core,
    serve_device,
};
use grusmi_hal::{
    AcceleratorDriver, BoxFuture, CoreDriver, CoreEvent, CoreStream, DeviceCall, DeviceDriver,
    Driver, DriverError, core_manifest,
};
use grusmi_proto::driver::identity_server::{Identity, IdentityServer};
use grusmi_proto::driver::{
    ConfigureReply, ConfigureRequest, DescribeRequest, Description, ProbeReply, ProbeRequest,
    ShutdownReply, ShutdownRequest,
};
use serde_json::{Value, json};
use tokio::net::UnixStream;
use tokio_stream::{Stream, StreamExt};
use tonic::transport::Server;
use tonic::{Request, Response, Status};

#[derive(Clone, Copy, Debug)]
pub enum Transport {
    InProcess,
    Grpc,
}

pub fn socketpair() -> (UnixStream, UnixStream) {
    UnixStream::pair().unwrap()
}

pub async fn core(transport: Transport, driver: Arc<dyn CoreDriver>) -> Arc<dyn CoreDriver> {
    match transport {
        Transport::InProcess => driver,
        Transport::Grpc => {
            let (server, client) = socketpair();
            tokio::spawn(serve_core(driver, server));
            let channel = connect(client).await.unwrap();
            Arc::new(RemoteCore::open(channel).await.unwrap())
        }
    }
}

pub async fn device(transport: Transport, driver: Arc<dyn DeviceDriver>) -> Arc<dyn DeviceDriver> {
    match transport {
        Transport::InProcess => driver,
        Transport::Grpc => {
            let (server, client) = socketpair();
            tokio::spawn(serve_device(driver, server));
            let channel = connect(client).await.unwrap();
            Arc::new(RemoteDevice::open(channel).await.unwrap())
        }
    }
}

pub async fn accelerator(
    transport: Transport,
    driver: Arc<dyn AcceleratorDriver>,
) -> Arc<dyn AcceleratorDriver> {
    match transport {
        Transport::InProcess => driver,
        Transport::Grpc => {
            let (server, client) = socketpair();
            tokio::spawn(serve_accelerator(driver, server));
            let channel = connect(client).await.unwrap();
            Arc::new(RemoteAccelerator::open(channel).await.unwrap())
        }
    }
}

pub fn request() -> CpuRequest {
    CpuRequest {
        messages: vec![
            Message::system("Eres un agente — sé breve ✓"),
            Message::user("¿Qué tal? 🙂 日本語"),
            Message::assistant(
                Some("Voy".to_owned()),
                vec![grusmi_abi::ToolCall {
                    id: "c1".to_owned(),
                    name: "fs.read".to_owned(),
                    arguments: json!(["a", 1]),
                }],
            ),
            Message::tool("c1", "resultado"),
        ],
        tools: vec![ToolSpec {
            name: "fs.read".to_owned(),
            description: "Lee".to_owned(),
            parameters: json!({ "type": "object" }),
        }],
        max_tokens: Some(64),
        temperature: Some(0.25),
        seed: Some(9),
        cache_hints: vec![CacheHint { message_index: 1 }], output: Some(grusmi_abi::OutputSchema {
            name: "diagnosis".to_owned(),
            schema: serde_json::from_value(json!({
                "type": "object",
                "title": "diagnosis",
                "properties": { "severity": { "type": "integer", "minimum": 1, "maximum": 5 }, "cause": { "type": "string" } },
                "required": ["severity", "cause"],
                "additionalProperties": false
            }))
            .unwrap(),
        }),
    }
}

pub fn every_error() -> Vec<DriverError> {
    vec![
        DriverError::Transient { retry_after: None },
        DriverError::Transient {
            retry_after: Some(Dur::from_millis(1_500)),
        },
        DriverError::Permanent {
            reason: "no ñ ✓ 🙂\nsecond line\ttab \u{7f}".to_owned(),
        },
        DriverError::Unavailable,
        DriverError::AbiMismatch {
            ours: vec![1],
            theirs: vec![2, 3],
        },
        DriverError::InterfaceMismatch {
            ours: "aa".to_owned(),
            theirs: "bb".to_owned(),
        },
        DriverError::UnknownOperation {
            op: "x.y".to_owned(),
        },
        DriverError::OutOfScope {
            op: "fs.write".to_owned(),
            target: "información/✓.txt".to_owned(),
        },
    ]
}

struct Watched {
    inner: CoreStream,
    cancelled: Arc<AtomicBool>,
    finished: bool,
}

impl Stream for Watched {
    type Item = Result<CoreEvent, DriverError>;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let polled = this.inner.as_mut().poll_next(context);
        if let Poll::Ready(Some(Ok(CoreEvent::Finish(_)))) = &polled {
            this.finished = true;
        }
        polled
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        if !self.finished {
            self.cancelled.store(true, Ordering::SeqCst);
        }
    }
}

pub struct FakeCore {
    script: Vec<CoreEvent>,
    cancelled: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<CpuRequest>>>,
}

impl FakeCore {
    pub fn new() -> Arc<FakeCore> {
        FakeCore::scripted(vec![
            CoreEvent::Text("a".to_owned()),
            CoreEvent::Text("b".to_owned()),
            CoreEvent::Text("c".to_owned()),
            CoreEvent::Usage(Usage {
                input: 3,
                output: 3,
                cached_input: None,
                cache_written: None,
            }),
            CoreEvent::Finish(Finish::Stop),
        ])
    }

    pub fn scripted(script: Vec<CoreEvent>) -> Arc<FakeCore> {
        Arc::new(FakeCore {
            script,
            cancelled: Arc::new(AtomicBool::new(false)),
            requests: Arc::new(Mutex::new(Vec::new())),
        })
    }

    pub fn cancelled_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancelled)
    }

    pub fn requests(&self) -> Arc<Mutex<Vec<CpuRequest>>> {
        Arc::clone(&self.requests)
    }
}

impl Driver for FakeCore {
    fn describe(&self) -> Manifest {
        core_manifest("fake-core")
    }
}

impl CoreDriver for FakeCore {
    fn generate(&self, request: CpuRequest) -> CoreStream {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request);
        self.cancelled.store(false, Ordering::SeqCst);
        let events =
            tokio_stream::iter(self.script.clone().into_iter().map(Ok)).then(|event| async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                event
            });
        Box::pin(Watched {
            inner: Box::pin(events),
            cancelled: Arc::clone(&self.cancelled),
            finished: false,
        })
    }
}

pub struct Failing {
    error: DriverError,
}

impl Failing {
    pub fn new(error: DriverError) -> Arc<Failing> {
        Arc::new(Failing { error })
    }
}

fn manifest(class: DriverClass) -> Manifest {
    Manifest {
        driver: "failing".to_owned(),
        version: 1,
        class,
        abi: vec![1],
        flags: Vec::new(),
        ops: Vec::new(),
    }
}

impl Driver for Failing {
    fn describe(&self) -> Manifest {
        manifest(DriverClass::Device)
    }

    fn configure<'a>(
        &'a self,
        _settings: &'a BTreeMap<String, String>,
        _secrets: &'a BTreeMap<String, Vec<u8>>,
    ) -> BoxFuture<'a, Result<(), DriverError>> {
        Box::pin(async move { Err(self.error.clone()) })
    }
}

impl CoreDriver for Failing {
    fn generate(&self, _request: CpuRequest) -> CoreStream {
        Box::pin(tokio_stream::iter(vec![Err(self.error.clone())]))
    }
}

impl DeviceDriver for Failing {
    fn call<'a>(&'a self, _call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move { Err(self.error.clone()) })
    }
}

impl AcceleratorDriver for Failing {
    fn run<'a>(
        &'a self,
        _op: &'a str,
        _input: &'a Value,
    ) -> BoxFuture<'a, Result<Value, DriverError>> {
        Box::pin(async move { Err(self.error.clone()) })
    }
}

pub struct FailsOnce {
    error: DriverError,
    failed: AtomicBool,
}

impl FailsOnce {
    pub fn new(error: DriverError) -> Arc<FailsOnce> {
        Arc::new(FailsOnce {
            error,
            failed: AtomicBool::new(false),
        })
    }
}

impl Driver for FailsOnce {
    fn describe(&self) -> Manifest {
        manifest(DriverClass::Device)
    }
}

impl DeviceDriver for FailsOnce {
    fn call<'a>(&'a self, _call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move {
            if self.failed.swap(true, Ordering::SeqCst) {
                Ok("fine".to_owned())
            } else {
                Err(self.error.clone())
            }
        })
    }
}

type Configured = (BTreeMap<String, String>, BTreeMap<String, Vec<u8>>);

pub struct Recorder {
    calls: Mutex<Vec<DeviceCall>>,
    configured: Mutex<Vec<Configured>>,
    healthy: AtomicBool,
    shut_down: AtomicBool,
}

impl Recorder {
    pub fn new() -> Arc<Recorder> {
        Arc::new(Recorder {
            calls: Mutex::new(Vec::new()),
            configured: Mutex::new(Vec::new()),
            healthy: AtomicBool::new(true),
            shut_down: AtomicBool::new(false),
        })
    }

    pub fn calls(&self) -> Vec<DeviceCall> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn last(&self) -> DeviceCall {
        self.calls().pop().expect("the device was never called")
    }

    pub fn configured(&self) -> Vec<Configured> {
        self.configured
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set_healthy(&self, healthy: bool) {
        self.healthy.store(healthy, Ordering::SeqCst);
    }

    pub fn was_shut_down(&self) -> bool {
        self.shut_down.load(Ordering::SeqCst)
    }
}

impl Driver for Recorder {
    fn describe(&self) -> Manifest {
        Manifest {
            ops: vec![OpSpec {
                name: "t.write".to_owned(),
                description: "Writes".to_owned(),
                parameters: json!({ "type": "object" }),
                confidentiality: Confidentiality::Public,
                exports: false,
                effects: true,
                class: OpClass::Change,
                mode: None,
                destinations: Vec::new(),
                phrases: Vec::new(),
                returns: None,
            }],
            ..manifest(DriverClass::Device)
        }
    }

    fn configure<'a>(
        &'a self,
        settings: &'a BTreeMap<String, String>,
        secrets: &'a BTreeMap<String, Vec<u8>>,
    ) -> BoxFuture<'a, Result<(), DriverError>> {
        self.configured
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((settings.clone(), secrets.clone()));
        Box::pin(async { Ok(()) })
    }

    fn probe(&self) -> BoxFuture<'_, bool> {
        Box::pin(async move { self.healthy.load(Ordering::SeqCst) })
    }

    fn shutdown(&self) -> BoxFuture<'_, ()> {
        self.shut_down.store(true, Ordering::SeqCst);
        Box::pin(async {})
    }
}

impl DeviceDriver for Recorder {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call.clone());
        Box::pin(async { Ok("done".to_owned()) })
    }
}

pub struct ResolvingFiles {
    files: FileDriver,
    flags: Vec<String>,
    asked: AtomicBool,
}

impl ResolvingFiles {
    pub fn new(root: &Path, flags: &[&str]) -> Arc<ResolvingFiles> {
        Arc::new(ResolvingFiles {
            files: FileDriver::new(root, false).unwrap(),
            flags: flags.iter().map(|flag| (*flag).to_owned()).collect(),
            asked: AtomicBool::new(false),
        })
    }

    pub fn was_asked(&self) -> bool {
        self.asked.load(Ordering::SeqCst)
    }
}

impl Driver for ResolvingFiles {
    fn describe(&self) -> Manifest {
        Manifest {
            flags: self.flags.clone(),
            ..self.files.describe()
        }
    }
}

impl DeviceDriver for ResolvingFiles {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        self.files.call(call)
    }

    fn resolve<'a>(
        &'a self,
        op: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<Option<String>, DriverError>> {
        self.asked.store(true, Ordering::SeqCst);
        self.files.resolve(op, arguments)
    }
}

pub struct FakeAccelerator;

impl Driver for FakeAccelerator {
    fn describe(&self) -> Manifest {
        manifest(DriverClass::Accelerator)
    }
}

impl AcceleratorDriver for FakeAccelerator {
    fn run<'a>(
        &'a self,
        op: &'a str,
        input: &'a Value,
    ) -> BoxFuture<'a, Result<Value, DriverError>> {
        Box::pin(async move {
            match op {
                "decide" => {
                    let choice = input
                        .get("options")
                        .and_then(|options| options.get(0))
                        .cloned()
                        .unwrap_or(Value::Null);
                    Ok(json!({ "choice": choice }))
                }
                "echo" => Ok(input.clone()),
                other => Err(DriverError::UnknownOperation {
                    op: other.to_owned(),
                }),
            }
        })
    }
}

pub struct Sloppy;

impl Driver for Sloppy {
    fn describe(&self) -> Manifest {
        manifest(DriverClass::Device)
    }
}

impl DeviceDriver for Sloppy {
    fn call<'a>(&'a self, _call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async {
            Err(DriverError::Permanent {
                reason: "no such operation".to_owned(),
            })
        })
    }
}

struct Rogue {
    abi: Vec<u32>,
    hash: Option<String>,
}

#[tonic::async_trait]
impl Identity for Rogue {
    async fn describe(
        &self,
        _request: Request<DescribeRequest>,
    ) -> Result<Response<Description>, Status> {
        let mut manifest = core_manifest("rogue");
        manifest.abi = self.abi.clone();
        Ok(Response::new(Description {
            manifest: Some(manifest.into()),
            interface_hash: self
                .hash
                .clone()
                .unwrap_or_else(grusmi_proto::driver_interface_hash),
        }))
    }

    async fn configure(
        &self,
        _request: Request<ConfigureRequest>,
    ) -> Result<Response<ConfigureReply>, Status> {
        Ok(Response::new(ConfigureReply {}))
    }

    async fn probe(&self, _request: Request<ProbeRequest>) -> Result<Response<ProbeReply>, Status> {
        Ok(Response::new(ProbeReply { healthy: true }))
    }

    async fn shutdown(
        &self,
        _request: Request<ShutdownRequest>,
    ) -> Result<Response<ShutdownReply>, Status> {
        Ok(Response::new(ShutdownReply {}))
    }
}

pub async fn rogue(abi: Vec<u32>, hash: Option<String>, stream: UnixStream) {
    let incoming =
        tokio_stream::once(Ok::<_, std::io::Error>(stream)).chain(tokio_stream::pending());
    let _ = Server::builder()
        .add_service(IdentityServer::new(Rogue { abi, hash }))
        .serve_with_incoming(incoming)
        .await;
}
