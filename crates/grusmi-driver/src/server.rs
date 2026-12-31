use std::collections::BTreeMap;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock};

use grusmi_abi::exe::Scope;
use grusmi_abi::{CpuRequest, LARGEST_IMAGE};
use grusmi_hal::{
    ARGUMENTS_LIMIT, ARGUMENTS_MESSAGE, AcceleratorDriver, CoreDriver, DeviceCall, DeviceDriver,
    Driver, DriverError, REQUEST_MESSAGE, within_message,
};
use grusmi_proto::driver as wire;
use grusmi_proto::driver::accelerator_server::{Accelerator, AcceleratorServer};
use grusmi_proto::driver::core_server::{Core, CoreServer};
use grusmi_proto::driver::device_server::{Device, DeviceServer};
use grusmi_proto::driver::identity_server::{Identity, IdentityServer};
use grusmi_proto::{confidentiality_from_wire, driver_interface_hash};
use serde_json::Value;
use tokio::net::UnixStream;
use tokio_stream::{Stream, StreamExt};
use tonic::transport::Server;
use tonic::transport::server::Router;
use tonic::{Request, Response, Status};

use crate::announced::Announced;
use crate::error::{invalid, status_of};
use crate::events::Outgoing;
use crate::redact::Redactor;

#[derive(Clone, Default)]
struct Known(Arc<RwLock<Redactor>>);

impl Known {
    fn learn(&self, secrets: &BTreeMap<String, Vec<u8>>) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Redactor::new(secrets);
    }

    fn status(&self, error: DriverError) -> Status {
        let redactor = self.0.read().unwrap_or_else(PoisonError::into_inner);
        status_of(&redactor.outgoing(error))
    }

    fn check_size(&self, output: &str) -> Result<(), Status> {
        within_message("the output", output.len(), ARGUMENTS_LIMIT)
            .map_err(|error| self.status(error))
    }
}

struct IdentityService {
    driver: Arc<dyn Driver>,
    known: Known,
}

#[tonic::async_trait]
impl Identity for IdentityService {
    async fn describe(
        &self,
        _request: Request<wire::DescribeRequest>,
    ) -> Result<Response<wire::Description>, Status> {
        Ok(Response::new(wire::Description {
            manifest: Some(self.driver.describe().into()),
            interface_hash: driver_interface_hash(),
        }))
    }

    async fn configure(
        &self,
        request: Request<wire::ConfigureRequest>,
    ) -> Result<Response<wire::ConfigureReply>, Status> {
        let request = request.into_inner();
        let settings: BTreeMap<String, String> = request.settings.into_iter().collect();
        let secrets: BTreeMap<String, Vec<u8>> = request.secrets.into_iter().collect();
        self.known.learn(&secrets);
        self.driver
            .configure(&settings, &secrets)
            .await
            .map_err(|error| self.known.status(error))?;
        Ok(Response::new(wire::ConfigureReply {}))
    }

    async fn probe(
        &self,
        _request: Request<wire::ProbeRequest>,
    ) -> Result<Response<wire::ProbeReply>, Status> {
        Ok(Response::new(wire::ProbeReply {
            healthy: self.driver.probe().await,
        }))
    }

    async fn shutdown(
        &self,
        _request: Request<wire::ShutdownRequest>,
    ) -> Result<Response<wire::ShutdownReply>, Status> {
        self.driver.shutdown().await;
        Ok(Response::new(wire::ShutdownReply {}))
    }
}

struct CoreService {
    driver: Arc<dyn CoreDriver>,
    known: Known,
}

#[tonic::async_trait]
impl Core for CoreService {
    type GenerateStream = Pin<Box<dyn Stream<Item = Result<wire::CoreEvent, Status>> + Send>>;

    async fn generate(
        &self,
        request: Request<wire::GenerateRequest>,
    ) -> Result<Response<Self::GenerateStream>, Status> {
        let request = CpuRequest::try_from(request.into_inner())
            .map_err(|error| invalid(error.to_string()))?;
        let known = self.known.clone();
        let events = Outgoing::new(self.driver.generate(request))
            .map(move |event| event.map_err(|error| known.status(error)));
        Ok(Response::new(Box::pin(events)))
    }
}

struct AcceleratorService {
    driver: Arc<dyn AcceleratorDriver>,
    known: Known,
}

#[tonic::async_trait]
impl Accelerator for AcceleratorService {
    async fn run(
        &self,
        request: Request<wire::RunRequest>,
    ) -> Result<Response<wire::RunReply>, Status> {
        let request = request.into_inner();
        let input: Value = serde_json::from_str(&request.input_json)
            .map_err(|error| invalid(format!("invalid JSON in the input: {error}")))?;
        let output = self
            .driver
            .run(&request.op, &input)
            .await
            .map_err(|error| self.known.status(error))?;
        let output_json = serde_json::to_string(&output).expect("a JSON value always serializes");
        self.known.check_size(&output_json)?;
        Ok(Response::new(wire::RunReply { output_json }))
    }
}

fn arguments_of(text: &str) -> Result<Value, Status> {
    serde_json::from_str(text)
        .map_err(|error| invalid(format!("invalid JSON in the arguments: {error}")))
}

fn call_from_wire(request: wire::CallRequest) -> Result<DeviceCall, Status> {
    let arguments = arguments_of(&request.arguments_json)?;
    let scope = request
        .scope
        .iter()
        .map(|text| text.parse::<Scope>())
        .collect::<Result<Vec<Scope>, String>>()
        .map_err(|error| invalid(format!("invalid scope: {error}")))?;
    Ok(DeviceCall {
        op: request.op,
        arguments,
        idempotency_key: request.idempotency_key,
        confidentiality: confidentiality_from_wire(request.confidentiality),
        scope,
        resolved: request.resolved,
    })
}

struct DeviceService {
    driver: Arc<dyn DeviceDriver>,
    known: Known,
}

#[tonic::async_trait]
impl Device for DeviceService {
    async fn call(
        &self,
        request: Request<wire::CallRequest>,
    ) -> Result<Response<wire::CallReply>, Status> {
        let call = call_from_wire(request.into_inner())?;
        let output = self
            .driver
            .call(&call)
            .await
            .map_err(|error| self.known.status(error))?;
        self.known.check_size(&output)?;
        Ok(Response::new(wire::CallReply { output }))
    }

    async fn look(
        &self,
        request: Request<wire::CallRequest>,
    ) -> Result<Response<wire::LookReply>, Status> {
        let call = call_from_wire(request.into_inner())?;
        let image = self
            .driver
            .look(&call)
            .await
            .map_err(|error| self.known.status(error))?;
        within_message("the image", image.len(), LARGEST_IMAGE + 1)
            .map_err(|error| self.known.status(error))?;
        Ok(Response::new(wire::LookReply { image }))
    }

    async fn resolve(
        &self,
        request: Request<wire::ResolveRequest>,
    ) -> Result<Response<wire::ResolveReply>, Status> {
        let request = request.into_inner();
        let arguments = arguments_of(&request.arguments_json)?;
        let path = self
            .driver
            .resolve(&request.op, &arguments)
            .await
            .map_err(|error| self.known.status(error))?;
        Ok(Response::new(wire::ResolveReply { path }))
    }
}

fn identity_server(driver: Arc<dyn Driver>, known: &Known) -> IdentityServer<IdentityService> {
    let known = known.clone();
    IdentityServer::new(IdentityService { driver, known })
        .max_decoding_message_size(ARGUMENTS_MESSAGE)
}

async fn serve(services: Router, stream: UnixStream) -> Result<(), String> {
    let (only, gone) = Announced::new(stream);
    let incoming = tokio_stream::once(Ok::<_, io::Error>(only)).chain(tokio_stream::pending());
    services
        .serve_with_incoming_shutdown(incoming, async {
            let _ = gone.await;
        })
        .await
        .map_err(|error| error.to_string())
}

pub async fn serve_core(driver: Arc<dyn CoreDriver>, stream: UnixStream) -> Result<(), String> {
    let identity: Arc<dyn Driver> = driver.clone();
    let known = Known::default();
    let services = Server::builder()
        .add_service(identity_server(identity, &known))
        .add_service(
            CoreServer::new(CoreService { driver, known })
                .max_decoding_message_size(REQUEST_MESSAGE),
        );
    serve(services, stream).await
}

pub async fn serve_device(driver: Arc<dyn DeviceDriver>, stream: UnixStream) -> Result<(), String> {
    let identity: Arc<dyn Driver> = driver.clone();
    let known = Known::default();
    let services = Server::builder()
        .add_service(identity_server(identity, &known))
        .add_service(
            DeviceServer::new(DeviceService { driver, known })
                .max_decoding_message_size(ARGUMENTS_MESSAGE),
        );
    serve(services, stream).await
}

pub async fn serve_accelerator(
    driver: Arc<dyn AcceleratorDriver>,
    stream: UnixStream,
) -> Result<(), String> {
    let identity: Arc<dyn Driver> = driver.clone();
    let known = Known::default();
    let services = Server::builder()
        .add_service(identity_server(identity, &known))
        .add_service(
            AcceleratorServer::new(AcceleratorService { driver, known })
                .max_decoding_message_size(ARGUMENTS_MESSAGE),
        );
    serve(services, stream).await
}
