use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use grusmi_abi::CpuRequest;
use grusmi_abi::device::Manifest;
use grusmi_hal::{
    ARGUMENTS_MESSAGE, AcceleratorDriver, BoxFuture, CoreDriver, CoreEvent, CoreStream, DeviceCall,
    DeviceDriver, Driver, DriverError, IMAGE_MESSAGE, REQUEST_MESSAGE, RESOLVE_FLAG, lexical_path,
    within_message,
};
use grusmi_proto::driver as wire;
use grusmi_proto::driver::accelerator_client::AcceleratorClient;
use grusmi_proto::driver::core_client::CoreClient;
use grusmi_proto::driver::device_client::DeviceClient;
use grusmi_proto::driver::identity_client::IdentityClient;
use grusmi_proto::{Message, driver_interface_hash};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::net::UnixStream;
use tokio::sync::oneshot;
use tokio::time::timeout;
use tokio_stream::{Stream, StreamExt};
use tonic::transport::{Channel, Endpoint, Uri};
use tonic::{Response, Status};
use tower::service_fn;

use crate::announced::Announced;
use crate::error::{Failure, error_of, failure_of, status_of};
use crate::events::event_from_wire;

const OURS: &[u32] = &[1];
const MANIFEST_LIMIT: usize = 1024 * 1024;
pub const OPEN_DEADLINE: Duration = Duration::from_secs(5);

fn sized(what: &str, message: &impl Message, limit: usize) -> Result<(), Status> {
    within_message(what, message.encoded_len(), limit).map_err(|error| status_of(&error))
}

pub async fn connect(stream: UnixStream) -> Result<Channel, String> {
    connect_announced(stream).0.await
}

pub(crate) fn connect_announced(
    stream: UnixStream,
) -> (
    impl Future<Output = Result<Channel, String>>,
    oneshot::Receiver<()>,
) {
    let (stream, gone) = Announced::new(stream);
    (connect_over(stream), gone)
}

async fn connect_over(stream: Announced) -> Result<Channel, String> {
    let slot = Arc::new(Mutex::new(Some(stream)));
    let endpoint = Endpoint::try_from("http://grusmi.driver")
        .map_err(|error| format!("cannot build the driver endpoint: {error}"))?;
    endpoint
        .connect_with_connector(service_fn(move |_: Uri| {
            let slot = Arc::clone(&slot);
            async move {
                slot.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take()
                    .map(TokioIo::new)
                    .ok_or_else(|| io::Error::other("the driver channel is already in use"))
            }
        }))
        .await
        .map_err(|error| format!("cannot reach the driver: {error}"))
}

pub(crate) async fn handshake(channel: &Channel) -> Result<Manifest, DriverError> {
    timeout(OPEN_DEADLINE, identify(channel))
        .await
        .unwrap_or(Err(DriverError::Unavailable))
}

async fn identify(channel: &Channel) -> Result<Manifest, DriverError> {
    let description = IdentityClient::new(channel.clone())
        .max_decoding_message_size(MANIFEST_LIMIT)
        .describe(wire::DescribeRequest {})
        .await
        .map_err(|status| error_of(&status))?
        .into_inner();
    let permanent = |reason: String| DriverError::Permanent { reason };
    let manifest = description
        .manifest
        .ok_or_else(|| permanent("the driver sent no manifest".to_owned()))
        .and_then(|manifest| {
            Manifest::try_from(manifest).map_err(|error| permanent(error.to_string()))
        })?;
    if !manifest.abi.iter().any(|revision| OURS.contains(revision)) {
        return Err(DriverError::AbiMismatch {
            ours: OURS.to_vec(),
            theirs: manifest.abi,
        });
    }
    let ours = driver_interface_hash();
    if description.interface_hash != ours {
        return Err(DriverError::InterfaceMismatch {
            ours,
            theirs: description.interface_hash,
        });
    }
    Ok(manifest)
}

macro_rules! remote_identity {
    ($name:ident) => {
        impl Driver for $name {
            fn describe(&self) -> Manifest {
                self.manifest.clone()
            }

            fn configure<'a>(
                &'a self,
                settings: &'a BTreeMap<String, String>,
                secrets: &'a BTreeMap<String, Vec<u8>>,
            ) -> BoxFuture<'a, Result<(), DriverError>> {
                let channel = self.channel.clone();
                let request = wire::ConfigureRequest {
                    settings: settings.clone().into_iter().collect(),
                    secrets: secrets.clone().into_iter().collect(),
                };
                Box::pin(async move {
                    let sent = async {
                        sized("the configuration", &request, ARGUMENTS_MESSAGE)?;
                        IdentityClient::new(channel).configure(request).await
                    };
                    sent.await.map(|_| ()).map_err(|status| error_of(&status))
                })
            }

            fn probe(&self) -> BoxFuture<'_, bool> {
                let channel = self.channel.clone();
                Box::pin(async move {
                    IdentityClient::new(channel)
                        .probe(wire::ProbeRequest {})
                        .await
                        .is_ok_and(|reply| reply.into_inner().healthy)
                })
            }

            fn shutdown(&self) -> BoxFuture<'_, ()> {
                let channel = self.channel.clone();
                Box::pin(async move {
                    let _ = IdentityClient::new(channel)
                        .shutdown(wire::ShutdownRequest {})
                        .await;
                })
            }
        }
    };
}

pub struct RemoteCore {
    channel: Channel,
    manifest: Manifest,
}

impl RemoteCore {
    pub async fn open(channel: Channel) -> Result<RemoteCore, DriverError> {
        let manifest = handshake(&channel).await?;
        Ok(RemoteCore { channel, manifest })
    }

    pub(crate) fn events(&self, request: CpuRequest) -> RemoteStream {
        let channel = self.channel.clone();
        let request = wire::GenerateRequest::from(request);
        RemoteStream {
            phase: Phase::Opening(Box::pin(async move {
                sized("the request", &request, REQUEST_MESSAGE)?;
                CoreClient::new(channel)
                    .max_decoding_message_size(ARGUMENTS_MESSAGE)
                    .generate(request)
                    .await
                    .map(Response::into_inner)
            })),
        }
    }
}

remote_identity!(RemoteCore);

type Opening =
    Pin<Box<dyn Future<Output = Result<tonic::Streaming<wire::CoreEvent>, Status>> + Send>>;

enum Phase {
    Opening(Opening),
    Open(Box<tonic::Streaming<wire::CoreEvent>>),
    Done,
}

pub(crate) struct RemoteStream {
    phase: Phase,
}

impl Stream for RemoteStream {
    type Item = Result<CoreEvent, Failure>;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            match &mut this.phase {
                Phase::Opening(future) => match future.as_mut().poll(context) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Ok(stream)) => this.phase = Phase::Open(Box::new(stream)),
                    Poll::Ready(Err(status)) => {
                        this.phase = Phase::Done;
                        return Poll::Ready(Some(Err(failure_of(&status))));
                    }
                },
                Phase::Open(stream) => match Pin::new(&mut **stream).poll_next(context) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Some(Ok(event))) => {
                        return Poll::Ready(Some(event_from_wire(event).map_err(Failure::from)));
                    }
                    Poll::Ready(Some(Err(status))) => {
                        this.phase = Phase::Done;
                        return Poll::Ready(Some(Err(failure_of(&status))));
                    }
                    Poll::Ready(None) => {
                        this.phase = Phase::Done;
                        return Poll::Ready(None);
                    }
                },
                Phase::Done => return Poll::Ready(None),
            }
        }
    }
}

impl CoreDriver for RemoteCore {
    fn generate(&self, request: CpuRequest) -> CoreStream {
        Box::pin(
            self.events(request)
                .map(|event| event.map_err(DriverError::from)),
        )
    }
}

fn call_to_wire(call: &DeviceCall) -> wire::CallRequest {
    wire::CallRequest {
        op: call.op.clone(),
        arguments_json: serde_json::to_string(&call.arguments)
            .expect("a JSON value always serializes"),
        idempotency_key: call.idempotency_key.clone(),
        confidentiality: wire::Confidentiality::from(call.confidentiality) as i32,
        scope: call.scope.iter().map(ToString::to_string).collect(),
        resolved: call.resolved.clone(),
    }
}

pub struct RemoteDevice {
    channel: Channel,
    manifest: Manifest,
}

impl RemoteDevice {
    pub async fn open(channel: Channel) -> Result<RemoteDevice, DriverError> {
        let manifest = handshake(&channel).await?;
        Ok(RemoteDevice { channel, manifest })
    }

    pub(crate) async fn put_look(&self, call: &DeviceCall) -> Result<Vec<u8>, Failure> {
        let request = call_to_wire(call);
        let sent = async {
            sized("the call", &request, ARGUMENTS_MESSAGE)?;
            DeviceClient::new(self.channel.clone())
                .max_decoding_message_size(IMAGE_MESSAGE)
                .look(request)
                .await
        };
        sent.await
            .map(|reply| reply.into_inner().image)
            .map_err(|status| failure_of(&status))
    }

    pub(crate) async fn put_call(&self, call: &DeviceCall) -> Result<String, Failure> {
        let request = call_to_wire(call);
        let sent = async {
            sized("the call", &request, ARGUMENTS_MESSAGE)?;
            DeviceClient::new(self.channel.clone())
                .max_decoding_message_size(ARGUMENTS_MESSAGE)
                .call(request)
                .await
        };
        sent.await
            .map(|reply| reply.into_inner().output)
            .map_err(|status| failure_of(&status))
    }

    pub(crate) async fn put_resolve(
        &self,
        op: &str,
        arguments: &Value,
    ) -> Result<Option<String>, Failure> {
        if !self.manifest.flags.iter().any(|flag| flag == RESOLVE_FLAG) {
            return Ok(lexical_path(arguments));
        }
        let request = wire::ResolveRequest {
            op: op.to_owned(),
            arguments_json: arguments.to_string(),
        };
        DeviceClient::new(self.channel.clone())
            .max_decoding_message_size(ARGUMENTS_MESSAGE)
            .resolve(request)
            .await
            .map(|reply| reply.into_inner().path)
            .map_err(|status| failure_of(&status))
    }
}

remote_identity!(RemoteDevice);

impl DeviceDriver for RemoteDevice {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move { self.put_call(call).await.map_err(DriverError::from) })
    }

    fn look<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<Vec<u8>, DriverError>> {
        Box::pin(async move { self.put_look(call).await.map_err(DriverError::from) })
    }

    fn resolve<'a>(
        &'a self,
        op: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<Option<String>, DriverError>> {
        Box::pin(async move {
            self.put_resolve(op, arguments)
                .await
                .map_err(DriverError::from)
        })
    }
}

pub struct RemoteAccelerator {
    channel: Channel,
    manifest: Manifest,
}

impl RemoteAccelerator {
    pub async fn open(channel: Channel) -> Result<RemoteAccelerator, DriverError> {
        let manifest = handshake(&channel).await?;
        Ok(RemoteAccelerator { channel, manifest })
    }
}

remote_identity!(RemoteAccelerator);

impl AcceleratorDriver for RemoteAccelerator {
    fn run<'a>(
        &'a self,
        op: &'a str,
        input: &'a Value,
    ) -> BoxFuture<'a, Result<Value, DriverError>> {
        let channel = self.channel.clone();
        let request = wire::RunRequest {
            op: op.to_owned(),
            input_json: serde_json::to_string(input).expect("a JSON value always serializes"),
        };
        Box::pin(async move {
            let sent = async {
                sized("the input", &request, ARGUMENTS_MESSAGE)?;
                AcceleratorClient::new(channel)
                    .max_decoding_message_size(ARGUMENTS_MESSAGE)
                    .run(request)
                    .await
            };
            let reply = sent.await.map_err(|status| error_of(&status))?.into_inner();
            serde_json::from_str(&reply.output_json).map_err(|error| DriverError::Permanent {
                reason: format!("invalid JSON in the output: {error}"),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use grusmi_abi::Message as Turn;

    use super::*;

    #[test]
    fn a_request_over_the_limit_is_refused_with_its_size_and_not_as_a_death() {
        let request = wire::GenerateRequest::from(CpuRequest {
            messages: vec![Turn::user("x".repeat(100))],
            tools: Vec::new(),
            max_tokens: None,
            temperature: None,
            seed: None,
            cache_hints: Vec::new(),
            output: None,
        });
        let size = request.encoded_len();
        assert!(sized("the request", &request, size).is_ok());
        let refused = sized("the request", &request, size - 1).unwrap_err();
        let reason = format!(
            "EMSGSIZE: the request has {size} bytes, and a message carries {} at most",
            size - 1
        );
        let expected = DriverError::Permanent { reason };
        assert_eq!(failure_of(&refused), Failure::Answered(expected));
    }
}
