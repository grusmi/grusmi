use std::fmt::Display;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::network::{Host, is_public};
use grusmi_egress::tls_config;
use http::header::{ACCEPT, CONTENT_LENGTH, HOST, LOCATION, USER_AGENT};
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Empty};
use hyper::body::{Bytes, Incoming};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use tokio::net::{TcpStream, lookup_host};
use tokio::time::{Instant, timeout, timeout_at};
use tokio_rustls::TlsConnector;

use super::address::Address;
use crate::context::Downloads;
use crate::error::{ErrorCode, Failure};

const MOST_REDIRECTIONS: usize = 5;
const LARGEST_HEAD: usize = 64 * 1024;
const WHOLE_DOWNLOAD: u32 = 20;
const AGENT: &str = concat!("grusmi/", env!("CARGO_PKG_VERSION"));

#[derive(Clone, Copy, Debug)]
pub(crate) enum Size {
    AtMost(u64),
    Exactly(u64),
}

impl Size {
    fn limit(self) -> u64 {
        match self {
            Size::AtMost(size) | Size::Exactly(size) => size,
        }
    }

    fn check(self, found: u64) -> Result<(), String> {
        match self {
            Size::AtMost(limit) if found > limit => {
                Err(format!("it has more than the {limit} bytes allowed"))
            }
            Size::Exactly(size) if found != size => Err(format!(
                "it does not have the {size} bytes that the release says"
            )),
            _ => Ok(()),
        }
    }
}

pub(crate) struct Fetched {
    pub(crate) bytes: Vec<u8>,
    pub(crate) hops: Vec<Address>,
}

pub(crate) struct Fetcher<'d> {
    downloads: &'d Downloads,
    tls: TlsConnector,
    deadline: Instant,
}

struct Answer {
    response: Response<Incoming>,
    from: IpAddr,
}

fn failed(address: &Address, reason: impl Display) -> Failure {
    Failure::package(format!("cannot download {address}: {reason}"))
}

fn may_go(from: Option<IpAddr>, to: IpAddr) -> bool {
    !from.is_some_and(is_public) || is_public(to)
}

fn is_a_redirection(status: StatusCode) -> bool {
    matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
}

impl<'d> Fetcher<'d> {
    pub(crate) fn new(downloads: &'d Downloads) -> Result<Fetcher<'d>, Failure> {
        let tls = tls_config(downloads.certificates.as_deref()).map_err(Failure::usage)?;
        Ok(Fetcher {
            downloads,
            tls: TlsConnector::from(Arc::new(tls)),
            deadline: Instant::now() + downloads.patience * WHOLE_DOWNLOAD,
        })
    }

    pub(crate) async fn get(&self, address: &Address, size: Size) -> Result<Fetched, Failure> {
        timeout_at(self.deadline, self.follow(address, size))
            .await
            .unwrap_or_else(|_| Err(failed(address, "it takes too long")))
    }

    async fn follow(&self, address: &Address, size: Size) -> Result<Fetched, Failure> {
        let mut hops: Vec<Address> = Vec::new();
        let mut from = None;
        loop {
            let here = hops.last().unwrap_or(address);
            let answer = self
                .ask(here, from)
                .await
                .map_err(|reason| failed(here, reason))?;
            let status = answer.response.status();
            if is_a_redirection(status) {
                if hops.len() == MOST_REDIRECTIONS {
                    return Err(failed(address, "it redirects too many times"));
                }
                let location = answer.response.headers().get(LOCATION);
                let next = location
                    .and_then(|location| location.to_str().ok())
                    .ok_or_else(|| "it does not say where".to_owned())
                    .and_then(|location| here.redirected(location))
                    .map_err(|reason| {
                        failed(
                            here,
                            format!("it redirects and cannot be followed: {reason}"),
                        )
                    })?;
                from = Some(answer.from);
                hops.push(next);
                continue;
            }
            if status == StatusCode::NOT_FOUND {
                return Err(Failure::new(
                    ErrorCode::NotFound,
                    format!("there is nothing at {address}"),
                ));
            }
            if status != StatusCode::OK {
                return Err(failed(here, format!("it answered {}", status.as_u16())));
            }
            let bytes = self
                .read(answer.response, size)
                .await
                .map_err(|reason| failed(here, reason))?;
            return Ok(Fetched { bytes, hops });
        }
    }

    fn patience(&self) -> Duration {
        self.downloads.patience
    }

    async fn find(&self, address: &Address) -> Result<Vec<SocketAddr>, String> {
        if let Some(known) = self.downloads.addresses.get(&address.host.to_string()) {
            return Ok(vec![*known]);
        }
        match &address.host {
            Host::Address(ip) => Ok(vec![SocketAddr::new(*ip, address.port)]),
            Host::Name(name) => lookup_host((name.as_str(), address.port))
                .await
                .map(Iterator::collect)
                .map_err(|error| format!("its name cannot be resolved: {error}")),
        }
    }

    async fn connect(
        &self,
        address: &Address,
        from: Option<IpAddr>,
    ) -> Result<(TcpStream, IpAddr), String> {
        let mut problem = "its name has no address".to_owned();
        for found in self.find(address).await? {
            if !may_go(from, found.ip()) {
                problem = "a public site redirects to a private address".to_owned();
                continue;
            }
            match timeout(self.patience(), TcpStream::connect(found)).await {
                Ok(Ok(stream)) => return Ok((stream, found.ip())),
                Ok(Err(error)) => problem = error.to_string(),
                Err(_) => problem = "it does not answer".to_owned(),
            }
        }
        Err(problem)
    }

    async fn ask(&self, address: &Address, from: Option<IpAddr>) -> Result<Answer, String> {
        let (stream, from) = self.connect(address, from).await?;
        let response = timeout(self.patience(), self.request(address, stream))
            .await
            .map_err(|_| "it does not answer".to_owned())??;
        Ok(Answer { response, from })
    }

    async fn request(
        &self,
        address: &Address,
        stream: TcpStream,
    ) -> Result<Response<Incoming>, String> {
        let name = match &address.host {
            Host::Name(name) => ServerName::try_from(name.clone()).map_err(|e| e.to_string())?,
            Host::Address(ip) => ServerName::IpAddress((*ip).into()),
        };
        let stream = self
            .tls
            .connect(name, stream)
            .await
            .map_err(|error| format!("the connection is not secure: {error}"))?;
        let (mut sender, connection) = http1::Builder::new()
            .max_buf_size(LARGEST_HEAD)
            .handshake(TokioIo::new(stream))
            .await
            .map_err(|error| error.to_string())?;
        tokio::spawn(connection);
        let request = Request::get(address.target())
            .header(HOST, address.authority())
            .header(USER_AGENT, AGENT)
            .header(ACCEPT, "*/*")
            .body(Empty::<Bytes>::new())
            .map_err(|error| error.to_string())?;
        sender
            .send_request(request)
            .await
            .map_err(|error| error.to_string())
    }

    async fn read(&self, response: Response<Incoming>, size: Size) -> Result<Vec<u8>, String> {
        let declared = response.headers().get(CONTENT_LENGTH);
        let declared = declared
            .and_then(|length| length.to_str().ok())
            .and_then(|length| length.parse().ok());
        declared.map_or(Ok(()), |declared| size.check(declared))?;
        let mut body = response.into_body();
        let mut bytes = Vec::new();
        loop {
            let frame = timeout(self.patience(), body.frame())
                .await
                .map_err(|_| "it stopped answering".to_owned())?;
            let Some(frame) = frame else {
                break;
            };
            let frame = frame.map_err(|error| format!("it was cut: {error}"))?;
            let Ok(data) = frame.into_data() else {
                continue;
            };
            let total = (bytes.len() + data.len()) as u64;
            if total > size.limit() {
                size.check(total)?;
            }
            bytes.extend_from_slice(&data);
        }
        size.check(bytes.len() as u64)?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_public_site_does_not_open_the_way_to_a_private_one() {
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        let public = Some(ip("140.82.121.4"));
        assert!(may_go(None, ip("10.0.0.1")));
        assert!(may_go(Some(ip("10.0.0.1")), ip("10.0.0.2")));
        assert!(may_go(public, ip("185.199.108.133")));
        for private in ["10.0.0.1", "127.0.0.1", "169.254.169.254", "::1", "fd00::1"] {
            assert!(!may_go(public, ip(private)), "{private}");
        }
    }
}
