use std::future::poll_fn;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use grusmi_abi::network::{Host, NetworkRule, split_authority};
use grusmi_abi::server_box::{BOX_HOST, BOX_PORT};
use grusmi_abi::session::{SESSION_HOST, SESSION_PORT};
use h2::server::{Builder, SendResponse};
use http::{HeaderValue, Method, Request, Response, StatusCode};
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot, watch};
use tokio::time::{Instant, timeout};
use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;

use crate::decision::{REFUSAL_HEADER, Refusal, decide, reachable};
use crate::dialer::{Budget, Dialer};
use crate::line::{Line, LocalServer};
use crate::tunnel::{Ending, Inlet, Traffic, copy};
use crate::unread::{Counted, Ledger};

const HEADER_LIMIT: u32 = 4 * 1024;
const STREAM_WINDOW: u32 = 64 * 1024;
const LOOPBACK: [IpAddr; 2] = [
    IpAddr::V4(Ipv4Addr::LOCALHOST),
    IpAddr::V6(Ipv6Addr::LOCALHOST),
];
const PLACE_GRACE: Duration = Duration::from_millis(500);
const IDLE_MARGIN: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub tunnels: usize,
    pub resolve: Duration,
    pub connect: Duration,
    pub idle: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            tunnels: 32,
            resolve: Duration::from_secs(5),
            connect: Duration::from_secs(10),
            idle: Duration::from_secs(10 * 60),
        }
    }
}

pub struct Proxy {
    pub node: String,
    pub rules: Vec<NetworkRule>,
    pub limits: Limits,
    pub dialer: Arc<Dialer>,
    pub server: Option<Arc<dyn LocalServer>>,
    pub session: Option<Arc<dyn LocalServer>>,
}

#[must_use = "dropping the handle closes every tunnel"]
#[derive(Debug)]
pub struct ProxyHandle {
    _open: oneshot::Sender<()>,
}

impl Proxy {
    pub fn new(
        node: String,
        rules: Vec<NetworkRule>,
        deadline: Duration,
        dialer: Arc<Dialer>,
    ) -> Proxy {
        let limits = Limits::default();
        Proxy {
            node,
            rules,
            limits: Limits {
                idle: limits.idle.max(deadline.saturating_add(IDLE_MARGIN)),
                ..limits
            },
            dialer,
            server: None,
            session: None,
        }
    }

    pub fn with_server(self, server: Option<Arc<dyn LocalServer>>) -> Proxy {
        Proxy { server, ..self }
    }

    pub fn with_session(self, session: Option<Arc<dyn LocalServer>>) -> Proxy {
        Proxy { session, ..self }
    }

    fn inner(&self, host: &Host, port: u16) -> Option<(NetworkRule, Arc<dyn LocalServer>)> {
        let ways = [
            (BOX_HOST, BOX_PORT, &self.server),
            (SESSION_HOST, SESSION_PORT, &self.session),
        ];
        ways.into_iter().find_map(|(name, at, server)| {
            let own = NetworkRule {
                host: Host::Name(name.to_owned()),
                port: at,
                private: true,
            };
            let server = server.clone().filter(|_| own.admits(host, port))?;
            Some((own, server))
        })
    }

    pub fn serve(self, stream: UnixStream) -> ProxyHandle {
        let (open, closing) = oneshot::channel();
        let gate = Gate {
            permits: Arc::new(Semaphore::new(self.limits.tunnels)),
            budget: self.dialer.budget(&self.node),
            proxy: self,
        };
        tokio::spawn(run(Arc::new(gate), stream, closing));
        ProxyHandle { _open: open }
    }
}

struct Gate {
    proxy: Proxy,
    permits: Arc<Semaphore>,
    budget: Arc<Budget>,
}

type Way = (NetworkRule, Option<Arc<dyn LocalServer>>);

struct Refused<'r> {
    refusal: Refusal,
    status: u16,
    rule: Option<&'r NetworkRule>,
}

impl<'r> Refused<'r> {
    fn new(refusal: Refusal, rule: Option<&'r NetworkRule>) -> Refused<'r> {
        Refused {
            refusal,
            status: refusal.status(),
            rule,
        }
    }
}

struct Opening {
    rule: NetworkRule,
    server: Option<Arc<dyn LocalServer>>,
    inlet: Inlet,
    respond: SendResponse<Bytes>,
}

async fn run(gate: Arc<Gate>, stream: UnixStream, mut closing: oneshot::Receiver<()>) {
    let limits = gate.proxy.limits;
    let streams = u32::try_from(limits.tunnels.saturating_mul(2)).unwrap_or(u32::MAX);
    let mut builder = Builder::new();
    builder
        .max_concurrent_streams(streams)
        .max_header_list_size(HEADER_LIMIT)
        .initial_window_size(STREAM_WINDOW)
        .initial_connection_window_size(STREAM_WINDOW.saturating_mul(streams).min(i32::MAX as u32))
        .max_send_buffer_size(STREAM_WINDOW as usize);
    let ledger = Ledger::default();
    let handshake = builder
        .handshake::<_, Bytes>(Counted::new(stream, ledger.clone()))
        .with_subscriber(NoSubscriber::new());
    let mut connection = tokio::select! {
        _ = &mut closing => return,
        connection = handshake => match connection {
            Ok(connection) => connection,
            Err(_) => return,
        },
    };
    let (alive, stopped) = watch::channel(());
    loop {
        let next = poll_fn(|context| {
            let accepted = connection.poll_accept(context);
            if accepted.is_pending() {
                ledger.forget_unclaimed();
            }
            accepted
        });
        let accepted = tokio::select! {
            biased;
            _ = &mut closing => break,
            accepted = next.with_subscriber(NoSubscriber::new()) => accepted,
        };
        let Some(Ok((request, respond))) = accepted else {
            break;
        };
        let (head, body) = request.into_parts();
        let inlet = Inlet::new(body, &ledger);
        gate.receive(&Request::from_parts(head, ()), inlet, respond, &stopped);
    }
    drop((connection, stopped));
    alive.send_replace(());
    alive.closed().await;
    gate.report_suppressed();
}

impl Gate {
    fn admit(&self, request: &Request<()>) -> Result<Way, Refused<'_>> {
        if request.method() != Method::CONNECT {
            return Err(Refused {
                refusal: Refusal::Malformed,
                status: StatusCode::METHOD_NOT_ALLOWED.as_u16(),
                rule: None,
            });
        }
        let (host, port) = target(request).ok_or_else(|| Refused::new(Refusal::Malformed, None))?;
        if let Some((own, server)) = self.proxy.inner(&host, port) {
            return Ok((own, Some(server)));
        }
        decide(&self.proxy.rules, &host, port)
            .map(|rule| (rule.clone(), None))
            .map_err(|refusal| Refused::new(refusal, None))
    }

    fn receive(
        self: &Arc<Self>,
        request: &Request<()>,
        inlet: Inlet,
        respond: SendResponse<Bytes>,
        stopped: &watch::Receiver<()>,
    ) {
        let start = Instant::now();
        match self.admit(request) {
            Err(refused) => self.refuse(respond, &refused, start),
            Ok((rule, server)) => {
                let opening = Opening {
                    rule,
                    server,
                    inlet,
                    respond,
                };
                tokio::spawn(Arc::clone(self).tunnel(opening, start, stopped.clone()));
            }
        }
    }

    async fn tunnel(
        self: Arc<Self>,
        opening: Opening,
        start: Instant,
        mut stopped: watch::Receiver<()>,
    ) {
        let Opening {
            rule,
            server,
            mut inlet,
            mut respond,
        } = opening;
        let dialed = tokio::select! {
            biased;
            _ = stopped.changed() => Err(Ending::Stopped),
            _ = poll_fn(|context| respond.poll_reset(context)) => Err(Ending::Cancelled),
            ending = inlet.collect() => Err(ending),
            dialed = self.open(&rule, server.as_deref()) => Ok(dialed),
        };
        let (line, permit) = match dialed {
            Err(ending) => return self.abandon(&rule, ending, start),
            Ok(Err(refusal)) => {
                return self.refuse(respond, &Refused::new(refusal, Some(&rule)), start);
            }
            Ok(Ok(opened)) => opened,
        };
        let Ok(response) = respond.send_response(Response::new(()), false) else {
            return self.abandon(&rule, Ending::Cancelled, start);
        };
        let closing = async {
            let _ = stopped.changed().await;
        };
        let idle = match server {
            Some(_) => Duration::MAX,
            None => self.proxy.limits.idle,
        };
        let Line {
            reader,
            writer,
            held,
        } = line;
        let (traffic, ending) = copy(inlet, response, (reader, writer), idle, closing).await;
        drop((held, permit));
        let admitted = self.budget.tunnels().admit(Instant::now());
        if let Some(suppressed) = admitted {
            self.report(&rule, ending, traffic, start, suppressed);
        }
    }

    fn abandon(&self, rule: &NetworkRule, ending: Ending, start: Instant) {
        let admitted = self.budget.refusals().admit(Instant::now());
        if let Some(suppressed) = admitted {
            self.report(rule, ending, Traffic::default(), start, suppressed);
        }
    }

    fn report(
        &self,
        rule: &NetworkRule,
        ending: Ending,
        traffic: Traffic,
        start: Instant,
        suppressed: u64,
    ) {
        tracing::info!(
            target: "egress",
            node = self.proxy.node,
            host = %rule.host,
            port = rule.port,
            outcome = ending.label(),
            elapsed_ms = elapsed_ms(start),
            sent = traffic.sent,
            received = traffic.received,
            suppressed = (suppressed > 0).then_some(suppressed),
        );
    }

    async fn look_up(&self, name: &str, port: u16) -> Vec<SocketAddr> {
        let Proxy {
            node,
            limits,
            dialer,
            ..
        } = &self.proxy;
        let addresses = timeout(limits.resolve, dialer.resolve(node, name))
            .await
            .unwrap_or_default();
        at_port(addresses, port)
    }

    async fn open(
        &self,
        rule: &NetworkRule,
        server: Option<&dyn LocalServer>,
    ) -> Result<(Line, OwnedSemaphorePermit), Refusal> {
        let place = Arc::clone(&self.permits).acquire_owned();
        let Ok(Ok(permit)) = timeout(PLACE_GRACE, place).await else {
            return Err(Refusal::TooMany);
        };
        let line = match server {
            Some(server) => server.open().await.ok_or(Refusal::NoServer)?,
            None => self.dial(rule).await?.into(),
        };
        Ok((line, permit))
    }

    async fn dial(&self, rule: &NetworkRule) -> Result<TcpStream, Refusal> {
        let Proxy {
            node,
            dialer,
            limits,
            ..
        } = &self.proxy;
        dialer.turn(node).await;
        let resolved = match &rule.host {
            Host::Address(address) => at_port([*address], rule.port),
            host if host.is_localhost() => at_port(LOOPBACK, rule.port),
            Host::Name(name) => self.look_up(name, rule.port).await,
        };
        let allowed = reachable(rule, &resolved)?;
        let start = Instant::now();
        let mut waiting = u32::try_from(allowed.len()).unwrap_or(u32::MAX);
        for address in allowed {
            let left = limits.connect.saturating_sub(start.elapsed());
            if let Ok(Ok(stream)) = timeout(left / waiting, dialer.connect(address)).await {
                return Ok(stream);
            }
            waiting = waiting.saturating_sub(1).max(1);
        }
        Err(Refusal::Unreachable)
    }

    fn refuse(&self, mut respond: SendResponse<Bytes>, refused: &Refused<'_>, start: Instant) {
        let label = refused.refusal.label();
        let mut response = Response::new(());
        *response.status_mut() =
            StatusCode::from_u16(refused.status).unwrap_or(StatusCode::FORBIDDEN);
        response
            .headers_mut()
            .insert(REFUSAL_HEADER, HeaderValue::from_static(label));
        let _ = respond.send_response(response, true);
        let admitted = self.budget.refusals().admit(Instant::now());
        let Some(suppressed) = admitted else {
            return;
        };
        tracing::warn!(
            target: "egress",
            node = self.proxy.node,
            host = refused.rule.map(|rule| tracing::field::display(&rule.host)),
            port = refused.rule.map(|rule| rule.port),
            outcome = "refused",
            refused = label,
            elapsed_ms = elapsed_ms(start),
            suppressed = (suppressed > 0).then_some(suppressed),
        );
    }

    fn report_suppressed(&self) {
        let refusals = self.budget.refusals().take_suppressed();
        if refusals > 0 {
            tracing::warn!(
                target: "egress",
                node = self.proxy.node,
                outcome = "refused",
                suppressed = refusals,
            );
        }
        let tunnels = self.budget.tunnels().take_suppressed();
        if tunnels > 0 {
            tracing::info!(
                target: "egress",
                node = self.proxy.node,
                outcome = "finished",
                suppressed = tunnels,
            );
        }
    }
}

fn target(request: &Request<()>) -> Option<(Host, u16)> {
    let authority = request.uri().authority()?;
    let (host, port) = split_authority(authority.as_str()).ok()?;
    Some((host, port?))
}

fn at_port(addresses: impl IntoIterator<Item = IpAddr>, port: u16) -> Vec<SocketAddr> {
    addresses
        .into_iter()
        .map(|address| SocketAddr::new(address, port))
        .collect()
}

fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}
