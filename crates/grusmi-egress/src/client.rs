use std::error::Error;
use std::fmt;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream as Channel;
use std::pin::Pin;
use std::sync::{Mutex, PoisonError};
use std::task::{Context, Poll};

use bytes::Bytes;
use grusmi_abi::network::Host;
use grusmi_abi::server_box::{BOX_HOST, BOX_PORT};
use grusmi_abi::session::{SESSION_HOST, SESSION_PORT};
use http::{Method, Request, Response, Uri};
use http_body_util::Empty;
use hyper::body::Incoming;
use hyper::client::conn::http2::{Builder, SendRequest};
use hyper::rt::{Executor, Read, ReadBufCursor, Write};
use hyper::upgrade::Upgraded;
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::rt::TokioIo;
use rustix::net::{AddressFamily, SocketType, sockopt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::sync::OnceCell;
use tower::Service;
use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;

use crate::decision::{REFUSAL_HEADER, Refusal};
use crate::network::BoxFuture;

const STREAM_WINDOW: u32 = 256 * 1024;
const CONNECTION_WINDOW: u32 = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EgressError {
    Refused(Refusal),
    Closed,
    Tunnel(String),
}

impl EgressError {
    pub fn is_permanent(&self) -> bool {
        matches!(
            self,
            EgressError::Refused(Refusal::NotListed | Refusal::Private | Refusal::Malformed)
        )
    }
}

impl fmt::Display for EgressError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EgressError::Refused(refusal) => write!(
                formatter,
                "the egress proxy refused the connection: {}",
                refusal.label()
            ),
            EgressError::Closed => formatter.write_str("the egress proxy is closed"),
            EgressError::Tunnel(reason) => write!(formatter, "the tunnel failed: {reason}"),
        }
    }
}

impl Error for EgressError {}

pub fn cause<'e>(error: &'e (dyn Error + 'static)) -> Option<&'e EgressError> {
    chain(error).find_map(|error| error.downcast_ref())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    Permanent,
    Unavailable,
    Transient,
}

fn chain<'e>(error: &'e (dyn Error + 'static)) -> impl Iterator<Item = &'e (dyn Error + 'static)> {
    std::iter::successors(Some(error), |error| {
        let error: &'e (dyn Error + 'static) = *error;
        error
            .downcast_ref::<io::Error>()
            .and_then(io::Error::get_ref)
            .map(|inner| inner as &(dyn Error + 'static))
            .or_else(|| error.source())
    })
}

pub fn trouble(error: &(dyn Error + 'static)) -> Trouble {
    if let Some(found) = cause(error) {
        return match found {
            found if found.is_permanent() => Trouble::Permanent,
            EgressError::Refused(Refusal::TooMany) => Trouble::Transient,
            _ => Trouble::Unavailable,
        };
    }
    let certificate = |error: &(dyn Error + 'static)| {
        matches!(
            error.downcast_ref(),
            Some(rustls::Error::InvalidCertificate(_))
        )
    };
    if chain(error).any(certificate) {
        Trouble::Permanent
    } else if error.is::<hyper::Error>() {
        Trouble::Transient
    } else {
        Trouble::Unavailable
    }
}

#[derive(Clone, Copy, Debug)]
struct Unlogged;

impl<F> Executor<F> for Unlogged
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    fn execute(&self, future: F) {
        tokio::spawn(future.with_subscriber(NoSubscriber::new()));
    }
}

#[derive(Clone, Debug)]
pub struct Egress {
    proxy: SendRequest<Empty<Bytes>>,
}

pub struct EgressSlot {
    stream: Mutex<Option<UnixStream>>,
    egress: OnceCell<Egress>,
}

impl EgressSlot {
    pub fn new(stream: UnixStream) -> EgressSlot {
        EgressSlot {
            stream: Mutex::new(Some(stream)),
            egress: OnceCell::new(),
        }
    }

    pub async fn open(&self) -> Result<Egress, String> {
        let open = || async {
            let stream = self
                .stream
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            Egress::over(stream.ok_or("the egress channel could not be opened")?).await
        };
        self.egress.get_or_try_init(open).await.cloned()
    }
}

#[derive(Debug)]
pub struct Tunnel {
    stream: Upgraded,
    proxy: SendRequest<Empty<Bytes>>,
}

impl Tunnel {
    fn explain(&self, error: io::Error) -> io::Error {
        let lost = matches!(
            error.kind(),
            ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::UnexpectedEof
        );
        if lost || self.proxy.is_closed() {
            io::Error::other(EgressError::Closed)
        } else {
            error
        }
    }
}

pub(crate) fn target(uri: &Uri) -> Result<Uri, EgressError> {
    let malformed = || EgressError::Refused(Refusal::Malformed);
    let host = uri
        .host()
        .and_then(|host| Host::parse(host).ok())
        .ok_or_else(malformed)?;
    let port = match (uri.port_u16(), uri.scheme_str()) {
        (Some(port), _) => port,
        (None, Some("http")) => 80,
        (None, Some("https")) => 443,
        (None, _) => return Err(malformed()),
    };
    format!("{host}:{port}").parse().map_err(|_| malformed())
}

fn refusal(response: &Response<Incoming>) -> EgressError {
    response
        .headers()
        .get(REFUSAL_HEADER)
        .and_then(|label| label.to_str().ok())
        .and_then(Refusal::from_label)
        .map_or_else(
            || EgressError::Tunnel(format!("the proxy answered {}", response.status())),
            EgressError::Refused,
        )
}

impl Egress {
    pub fn from_stdout() -> Result<UnixStream, String> {
        let stdout = io::stdout();
        let family = sockopt::socket_domain(&stdout);
        let kind = sockopt::socket_type(&stdout);
        if family != Ok(AddressFamily::UNIX) || kind != Ok(SocketType::STREAM) {
            return Err("descriptor 1 is not the egress socket".to_owned());
        }
        let failed = |error: io::Error| format!("cannot take the egress socket: {error}");
        let socket: OwnedFd = stdout.as_fd().try_clone_to_owned().map_err(failed)?;
        rustix::stdio::dup2_stdout(io::stderr()).map_err(|error| failed(error.into()))?;
        let channel = Channel::from(socket);
        channel.set_nonblocking(true).map_err(failed)?;
        UnixStream::from_std(channel).map_err(failed)
    }

    pub async fn over(stream: UnixStream) -> Result<Egress, String> {
        let (proxy, connection) = Builder::new(Unlogged)
            .initial_stream_window_size(STREAM_WINDOW)
            .initial_connection_window_size(CONNECTION_WINDOW)
            .handshake(TokioIo::new(stream))
            .with_subscriber(NoSubscriber::new())
            .await
            .map_err(|error| format!("cannot open the egress channel: {error}"))?;
        tokio::spawn(connection.with_subscriber(NoSubscriber::new()));
        Ok(Egress { proxy })
    }

    pub async fn local_server(
        &self,
    ) -> Result<impl AsyncRead + AsyncWrite + Send + Unpin + use<>, EgressError> {
        self.inner(BOX_HOST, BOX_PORT).await
    }

    pub async fn session(
        &self,
    ) -> Result<impl AsyncRead + AsyncWrite + Send + Unpin + use<>, EgressError> {
        self.inner(SESSION_HOST, SESSION_PORT).await
    }

    async fn inner(&self, host: &str, port: u16) -> Result<TokioIo<Tunnel>, EgressError> {
        let uri = Uri::builder()
            .scheme("http")
            .authority(format!("{host}:{port}"))
            .path_and_query("/")
            .build()
            .map_err(|error| EgressError::Tunnel(error.to_string()))?;
        self.clone().open(uri).await.map(TokioIo::new)
    }

    async fn open(mut self, uri: Uri) -> Result<Tunnel, EgressError> {
        let mut request = Request::new(Empty::new());
        *request.method_mut() = Method::CONNECT;
        *request.uri_mut() = target(&uri)?;
        self.proxy.ready().await.map_err(|_| EgressError::Closed)?;
        let response = match self.proxy.send_request(request).await {
            Ok(response) => response,
            Err(error) if error.is_canceled() || error.is_closed() || self.proxy.is_closed() => {
                return Err(EgressError::Closed);
            }
            Err(error) => return Err(EgressError::Tunnel(error.to_string())),
        };
        if !response.status().is_success() {
            return Err(refusal(&response));
        }
        let stream = hyper::upgrade::on(response)
            .await
            .map_err(|error| EgressError::Tunnel(error.to_string()))?;
        Ok(Tunnel {
            stream,
            proxy: self.proxy,
        })
    }
}

impl Service<Uri> for Egress {
    type Response = Tunnel;
    type Error = EgressError;
    type Future = BoxFuture<'static, Result<Tunnel, EgressError>>;

    fn poll_ready(&mut self, _context: &mut Context<'_>) -> Poll<Result<(), EgressError>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        Box::pin(self.clone().open(uri))
    }
}

impl Connection for Tunnel {
    fn connected(&self) -> Connected {
        Connected::new()
    }
}

impl Read for Tunnel {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream)
            .poll_read(context, buffer)
            .map_err(|error| self.explain(error))
    }
}

impl Write for Tunnel {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream)
            .poll_write(context, bytes)
            .map_err(|error| self.explain(error))
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}
