use std::error::Error;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use bytes::Bytes;
use http::header::HOST;
use http::uri::PathAndQuery;
use http::{HeaderValue, Request, Response, Uri};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::client::conn::http1::{SendRequest, handshake};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use rustls::{ClientConfig, RootCertStore, version};
use tower::Service;

use crate::client::{Egress, EgressError, cause, target};
use crate::decision::Refusal;

const IDLE_CONNECTIONS: usize = 8;
const IDLE_CONNECTION: Duration = Duration::from_secs(30);

pub type Failure = Box<dyn Error + Send + Sync>;

type Sender = SendRequest<Full<Bytes>>;

struct Parked {
    id: u64,
    origin: String,
    sender: Sender,
}

#[derive(Default)]
struct Shelf {
    parked: Vec<Parked>,
    last: u64,
    evictions: u64,
}

impl Shelf {
    fn take(&mut self, origin: &str) -> Option<Sender> {
        self.parked.retain(|parked| !parked.sender.is_closed());
        let found = self
            .parked
            .iter()
            .rposition(|parked| parked.origin == origin)?;
        Some(self.parked.remove(found).sender)
    }

    fn put(&mut self, origin: String, sender: Sender) -> u64 {
        if self.parked.len() >= IDLE_CONNECTIONS {
            self.parked.remove(0);
        }
        self.last += 1;
        let id = self.last;
        self.parked.push(Parked { id, origin, sender });
        id
    }

    fn expire(&mut self, id: u64) {
        self.parked.retain(|parked| parked.id != id);
    }

    fn evict(&mut self) {
        if !self.parked.is_empty() {
            self.parked.clear();
            self.evictions += 1;
        }
    }
}

fn lock(shelf: &Mutex<Shelf>) -> MutexGuard<'_, Shelf> {
    shelf.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn park(shelf: Weak<Mutex<Shelf>>, origin: String, mut sender: Sender) {
    if sender.ready().await.is_err() {
        return;
    }
    let Some(id) = shelf
        .upgrade()
        .map(|shelf| lock(&shelf).put(origin, sender))
    else {
        return;
    };
    tokio::time::sleep(IDLE_CONNECTION).await;
    if let Some(shelf) = shelf.upgrade() {
        lock(&shelf).expire(id);
    }
}

#[derive(Clone)]
pub struct HttpsClient {
    connector: HttpsConnector<Egress>,
    shelf: Arc<Mutex<Shelf>>,
}

fn host_header(url: &Uri) -> Option<HeaderValue> {
    let host = url.host()?;
    let port = match (url.scheme_str(), url.port_u16()) {
        (_, None) | (Some("http"), Some(80)) | (Some("https"), Some(443)) => String::new(),
        (_, Some(port)) => format!(":{port}"),
    };
    HeaderValue::from_str(&format!("{host}{port}")).ok()
}

fn addressed(mut request: Request<Full<Bytes>>, url: &Uri) -> Request<Full<Bytes>> {
    if let Some(host) = host_header(url) {
        request.headers_mut().entry(HOST).or_insert(host);
    }
    let path = url.path_and_query().cloned();
    *request.uri_mut() = path
        .unwrap_or_else(|| PathAndQuery::from_static("/"))
        .into();
    request
}

impl HttpsClient {
    pub async fn get(&self, url: Uri) -> Result<Response<Incoming>, Failure> {
        let mut request = Request::new(Full::default());
        *request.uri_mut() = url;
        self.request(request).await
    }

    pub async fn request(
        &self,
        request: Request<Full<Bytes>>,
    ) -> Result<Response<Incoming>, Failure> {
        let url = request.uri().clone();
        let origin = format!(
            "{}://{}",
            url.scheme_str().unwrap_or_default(),
            target(&url)?
        );
        let mut request = addressed(request, &url);
        loop {
            let reused = lock(&self.shelf).take(&origin);
            let Some(mut sender) = reused else {
                break;
            };
            match sender.try_send_request(request).await {
                Ok(response) => return Ok(self.keep(origin, sender, response)),
                Err(mut failed) => match failed.take_message() {
                    Some(unsent) => request = unsent,
                    None => return Err(failed.into_error().into()),
                },
            }
        }
        let mut sender = self.connect(&url).await?;
        let response = sender.send_request(request).await?;
        Ok(self.keep(origin, sender, response))
    }

    fn keep(
        &self,
        origin: String,
        sender: Sender,
        response: Response<Incoming>,
    ) -> Response<Incoming> {
        tokio::spawn(park(Arc::downgrade(&self.shelf), origin, sender));
        response
    }

    async fn connect(&self, url: &Uri) -> Result<Sender, Failure> {
        loop {
            let evictions = lock(&self.shelf).evictions;
            let failed = match self.connector.clone().call(url.clone()).await {
                Ok(stream) => {
                    let (sender, connection) = handshake(stream).await?;
                    tokio::spawn(connection);
                    return Ok(sender);
                }
                Err(failed) => failed,
            };
            if cause(&*failed) != Some(&EgressError::Refused(Refusal::TooMany)) {
                return Err(failed);
            }
            let mut shelf = lock(&self.shelf);
            shelf.evict();
            if shelf.evictions == evictions {
                return Err(failed);
            }
        }
    }
}

fn read_roots(path: &Path, roots: &mut RootCertStore) -> Result<(), String> {
    let failed = |reason: String| {
        format!(
            "cannot use the certificates of {}: {reason}",
            path.display()
        )
    };
    let certificates = CertificateDer::pem_file_iter(path)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|error| failed(error.to_string()))?;
    if certificates.is_empty() {
        return Err(failed("the file has none".to_owned()));
    }
    for certificate in certificates {
        roots
            .add(certificate)
            .map_err(|error| failed(error.to_string()))?;
    }
    Ok(())
}

pub fn tls_config(extra_roots: Option<&Path>) -> Result<ClientConfig, String> {
    let mut roots = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    if let Some(path) = extra_roots {
        read_roots(path, &mut roots)?;
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Ok(ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&version::TLS13, &version::TLS12])
        .map_err(|error| format!("cannot configure TLS: {error}"))?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

pub fn https_client(egress: Egress, extra_roots: Option<&Path>) -> Result<HttpsClient, String> {
    let connector = HttpsConnectorBuilder::new()
        .with_tls_config(tls_config(extra_roots)?)
        .https_or_http()
        .enable_http1()
        .wrap_connector(egress);
    Ok(HttpsClient {
        connector,
        shelf: Arc::default(),
    })
}
