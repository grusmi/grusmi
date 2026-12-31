use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, PoisonError, RwLock};

use bytes::Bytes;
use grusmi_abi::CpuRequest;
use grusmi_abi::device::Manifest;
use grusmi_driver::redact::Redactor;
use grusmi_driver::{Produced, produce};
use grusmi_egress::{
    EgressError, EgressSlot, Failure, HttpsClient, Refusal, Trouble, cause, https_client, trouble,
};
use grusmi_hal::{
    ARGUMENTS_LIMIT, BoxFuture, CoreDriver, CoreEvent, CoreStream, Driver, DriverError, TEXT_LIMIT,
};
use http::header::{ACCEPT, CONTENT_TYPE, RETRY_AFTER};
use http::uri::Scheme;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, Uri};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use serde_json::Value;
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use crate::sse::Decoder;
use crate::wire::classify_status;
use crate::{Answer, Outgoing, Provider, Refused, permanent_driver as permanent};

const ANSWER_LIMIT: usize = 2 * (TEXT_LIMIT + ARGUMENTS_LIMIT);
const LAST_EVENT: &str = "[DONE]";
const TRANSIENT: DriverError = DriverError::Transient { retry_after: None };

struct Session<P> {
    provider: P,
    base_url: String,
    credential: Option<(HeaderName, HeaderValue)>,
    client: HttpsClient,
    redactor: Redactor,
}

pub struct RemoteModel<P> {
    egress: EgressSlot,
    session: RwLock<Option<Arc<Session<P>>>>,
}

fn credential<P: Provider>(
    secrets: &BTreeMap<String, Vec<u8>>,
) -> Result<Option<(HeaderName, HeaderValue)>, DriverError> {
    let mut values = secrets.values();
    let (first, None) = (values.next(), values.next()) else {
        return Err(permanent("the driver takes one secret at most"));
    };
    first
        .map(|secret| {
            let (name, mut value) = P::credential(secret)
                .map_err(|_| permanent("the secret cannot travel in a header"))?;
            value.set_sensitive(true);
            Ok((name, value))
        })
        .transpose()
}

impl<P: Provider> RemoteModel<P> {
    pub fn new(egress: UnixStream) -> RemoteModel<P> {
        RemoteModel {
            egress: EgressSlot::new(egress),
            session: RwLock::default(),
        }
    }

    fn session(&self) -> Option<Arc<Session<P>>> {
        self.session
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn prepare(
        &self,
        settings: &BTreeMap<String, String>,
        secrets: &BTreeMap<String, Vec<u8>>,
    ) -> Result<(), DriverError> {
        let required = |name: &str| {
            settings
                .get(name)
                .map(|value| value.trim())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| permanent(format!("the setting `{name}` is missing")))
        };
        let base_url = required("base_url")?.trim_end_matches('/').to_owned();
        let provider = P::configure(&base_url, required("model")?, settings).map_err(permanent)?;
        let credential = credential::<P>(secrets)?;
        let egress = self.egress.open().await.map_err(permanent)?;
        let roots = settings.get("ca_file").map(Path::new);
        let client = https_client(egress, roots).map_err(permanent)?;
        let session = Arc::new(Session {
            provider,
            base_url,
            credential,
            client,
            redactor: Redactor::new(secrets),
        });
        *self.session.write().unwrap_or_else(PoisonError::into_inner) = Some(session);
        Ok(())
    }
}

impl<P: Provider> Driver for RemoteModel<P> {
    fn describe(&self) -> Manifest {
        P::manifest()
    }

    fn configure<'a>(
        &'a self,
        settings: &'a BTreeMap<String, String>,
        secrets: &'a BTreeMap<String, Vec<u8>>,
    ) -> BoxFuture<'a, Result<(), DriverError>> {
        Box::pin(self.prepare(settings, secrets))
    }

    fn probe(&self) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            match self.session() {
                Some(session) => session.can_be_asked().await,
                None => false,
            }
        })
    }
}

impl<P: Provider> CoreDriver for RemoteModel<P> {
    fn generate(&self, request: CpuRequest) -> CoreStream {
        let session = self.session();
        produce(|sender| async move {
            match session {
                Some(session) => session.generate(&request, &sender).await,
                None => Err(permanent("the driver is not configured")),
            }
        })
    }
}

fn private_address(base_url: &str) -> DriverError {
    let url = base_url.parse::<Uri>().unwrap_or_default();
    let host = url.host().unwrap_or_default();
    let default_port = if url.scheme() == Some(&Scheme::HTTPS) {
        443
    } else {
        80
    };
    let port = url.port_u16().unwrap_or(default_port);
    permanent(format!(
        "the address of {host} is private and the node does not allow it; if it is the right \
         one, add network = [\"{host}:{port}/private\"] to the node; if not, check the DNS of \
         this machine"
    ))
}

fn classify(failure: &Failure, base_url: &str) -> DriverError {
    if cause(&**failure) == Some(&EgressError::Refused(Refusal::Private)) {
        return private_address(base_url);
    }
    match trouble(&**failure) {
        Trouble::Permanent => permanent(failure.to_string()),
        Trouble::Unavailable => DriverError::Unavailable,
        Trouble::Transient => TRANSIENT,
    }
}

fn header<'h>(headers: &'h HeaderMap, name: &http::HeaderName) -> Option<&'h str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

async fn whole(body: Incoming) -> Result<Bytes, DriverError> {
    match Limited::new(body, ANSWER_LIMIT).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(error) if error.is::<http_body_util::LengthLimitError>() => Err(permanent(format!(
            "the answer is larger than {ANSWER_LIMIT} bytes"
        ))),
        Err(_) => Err(TRANSIENT),
    }
}

async fn deliver(
    events: impl IntoIterator<Item = CoreEvent>,
    sender: &mpsc::Sender<Produced>,
) -> Result<(), DriverError> {
    for event in events {
        sender
            .send(Ok(event))
            .await
            .map_err(|_| DriverError::Unavailable)?;
    }
    Ok(())
}

async fn stream<A: Answer>(
    mut body: Incoming,
    mut assembler: A,
    sender: &mpsc::Sender<Produced>,
) -> Result<(), DriverError> {
    let mut decoder = Decoder::default();
    while !assembler.is_done() {
        let frame = match body.frame().await {
            Some(Ok(frame)) => frame,
            Some(Err(_)) if assembler.is_finished() => break,
            Some(Err(error)) => return Err(broken(error)),
            None => {
                if let Some(chunk) = decoder.finish().and_then(|event| chunk_of(&event).ok()) {
                    absorb(&mut assembler, chunk, sender).await?;
                }
                break;
            }
        };
        let Ok(bytes) = frame.into_data() else {
            continue;
        };
        for event in decoder.push(&bytes).map_err(permanent)? {
            absorb(&mut assembler, chunk_of(&event)?, sender).await?;
        }
    }
    deliver(assembler.finish()?, sender).await
}

enum Chunk {
    Nothing,
    Last,
    Piece(Value),
}

fn chunk_of(event: &str) -> Result<Chunk, DriverError> {
    match event.trim() {
        "" => Ok(Chunk::Nothing),
        LAST_EVENT => Ok(Chunk::Last),
        text => serde_json::from_str(text)
            .map(Chunk::Piece)
            .map_err(|error| permanent(format!("invalid event: {error}"))),
    }
}

async fn absorb<A: Answer>(
    assembler: &mut A,
    chunk: Chunk,
    sender: &mpsc::Sender<Produced>,
) -> Result<(), DriverError> {
    match chunk {
        Chunk::Nothing => Ok(()),
        Chunk::Last => {
            assembler.done();
            Ok(())
        }
        Chunk::Piece(_) if assembler.is_done() => Ok(()),
        Chunk::Piece(chunk) => {
            let mut events = assembler.apply(&chunk)?;
            if events.is_empty() && A::shows_progress(&chunk) {
                events.push(CoreEvent::Text(String::new()));
            }
            deliver(events, sender).await
        }
    }
}

fn broken(error: hyper::Error) -> DriverError {
    match cause(&error) {
        Some(EgressError::Closed) => DriverError::Unavailable,
        _ => TRANSIENT,
    }
}

fn is_event_stream(kind: &str) -> bool {
    let kind = kind.split(';').next().unwrap_or_default();
    kind.trim().eq_ignore_ascii_case("text/event-stream")
}

impl<P: Provider> Session<P> {
    async fn send(
        &self,
        method: Method,
        route: &str,
        body: Bytes,
        headers: Vec<(HeaderName, HeaderValue)>,
    ) -> Result<Response<Incoming>, DriverError> {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("{}/{route}", self.base_url))
            .header(ACCEPT, "*/*")
            .header(CONTENT_TYPE, "application/json")
            .body(Full::new(body))
            .map_err(|error| permanent(format!("invalid base_url: {error}")))?;
        let common = self.provider.headers().into_iter();
        for (name, value) in common.chain(headers).chain(self.credential.clone()) {
            request.headers_mut().insert(name, value);
        }
        self.client
            .request(request)
            .await
            .map_err(|failure| classify(&failure, &self.base_url))
    }

    async fn can_be_asked(&self) -> bool {
        let sent = self.send(Method::GET, "models", Bytes::new(), Vec::new());
        match sent.await {
            Ok(_) => true,
            Err(error) => error == private_address(&self.base_url),
        }
    }

    async fn accepted(&self, request: &CpuRequest) -> Result<Response<Incoming>, DriverError> {
        let mut can_adapt = true;
        loop {
            let Outgoing { body, headers } = self.provider.request(request)?;
            let response = self
                .send(Method::POST, P::ROUTE, body.to_string().into(), headers)
                .await?;
            if response.status().is_success() {
                return Ok(response);
            }
            let (head, answer) = response.into_parts();
            let text = whole(answer).await.unwrap_or_default();
            let refused = Refused {
                status: head.status.as_u16(),
                body: String::from_utf8_lossy(&text).into_owned(),
            };
            if can_adapt && self.provider.adapts(&refused, &body) {
                can_adapt = false;
                continue;
            }
            return Err(classify_status(
                refused.status,
                header(&head.headers, &RETRY_AFTER),
                &refused.body,
                &self.redactor,
            )
            .into());
        }
    }

    async fn generate(
        &self,
        request: &CpuRequest,
        sender: &mpsc::Sender<Produced>,
    ) -> Result<(), DriverError> {
        let (head, body) = self.accepted(request).await?.into_parts();
        let kind = header(&head.headers, &CONTENT_TYPE).unwrap_or_default();
        let mut answer = self.provider.answer(request, &self.redactor);
        if is_event_stream(kind) {
            return stream(body, answer, sender).await;
        }
        let body: Value = serde_json::from_slice(&whole(body).await?)
            .map_err(|error| permanent(format!("invalid response body: {error}")))?;
        deliver(answer.apply_whole(&body)?, sender).await?;
        deliver(answer.finish()?, sender).await
    }
}
