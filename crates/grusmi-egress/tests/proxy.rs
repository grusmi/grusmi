mod support;

use std::io::IoSlice;
use std::net::SocketAddr;
use std::os::fd::AsFd;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use grusmi_egress::{BoxFuture, Dialer, Limits, Line, LocalServer, Proxy, Quotas};
use h2::client::SendRequest;
use h2::{Reason, RecvStream, SendStream};
use http::{Method, Request, Response};
use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
use support::{
    Capture, FakeNetwork, PATIENCE, PUBLIC, answers_after_the_end, echo_server, listen, serve,
    serve_with,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::time::{Instant, timeout};

const BRIEF: Duration = Duration::from_millis(20);
const MINUTE: Duration = Duration::from_secs(60);
const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
const EMPTY_SETTINGS: &[u8] = &[0, 0, 0, 4, 0, 0, 0, 0, 0];

struct Tunnel {
    writer: SendStream<Bytes>,
    reader: RecvStream,
}

impl Tunnel {
    fn send(&mut self, text: &str) {
        self.writer
            .send_data(Bytes::copy_from_slice(text.as_bytes()), false)
            .unwrap();
    }

    async fn receive(&mut self) -> Option<Result<Bytes, h2::Error>> {
        loop {
            let received = timeout(PATIENCE, self.reader.data()).await.unwrap();
            match &received {
                Some(Ok(bytes)) if bytes.is_empty() => {}
                Some(Ok(bytes)) => {
                    let _ = self.reader.flow_control().release_capacity(bytes.len());
                    return received;
                }
                _ => return received,
            }
        }
    }

    async fn echo(&mut self, text: &str) {
        self.send(text);
        let mut heard = Vec::new();
        while heard.len() < text.len() {
            heard.extend_from_slice(&self.receive().await.unwrap().unwrap());
        }
        assert_eq!(heard, text.as_bytes());
    }

    async fn reset_reason(&mut self) -> Option<Reason> {
        self.receive().await.unwrap().unwrap_err().reason()
    }
}

async fn driver(stream: UnixStream) -> SendRequest<Bytes> {
    let (sender, connection) = h2::client::Builder::new()
        .initial_connection_window_size(16 * 1024 * 1024)
        .handshake(stream)
        .await
        .unwrap();
    tokio::spawn(connection);
    sender.ready().await.unwrap()
}

async fn request(
    driver: &SendRequest<Bytes>,
    request: Request<()>,
) -> (Response<RecvStream>, SendStream<Bytes>) {
    let mut driver = driver.clone().ready().await.unwrap();
    let (response, writer) = driver.send_request(request, false).unwrap();
    (timeout(MINUTE, response).await.unwrap().unwrap(), writer)
}

fn connect_to(authority: &str) -> Request<()> {
    Request::builder()
        .method(Method::CONNECT)
        .uri(authority)
        .body(())
        .unwrap()
}

async fn open(driver: &SendRequest<Bytes>, authority: &str) -> Tunnel {
    let (response, writer) = request(driver, connect_to(authority)).await;
    assert_eq!(response.status(), 200, "{authority}");
    assert!(response.headers().is_empty());
    Tunnel {
        writer,
        reader: response.into_body(),
    }
}

async fn refusal(driver: &SendRequest<Bytes>, authority: &str) -> (u16, String) {
    let (response, _writer) = request(driver, connect_to(authority)).await;
    described(&response)
}

fn described(response: &Response<RecvStream>) -> (u16, String) {
    let label = response
        .headers()
        .get("grusmi-refusal")
        .map(|label| label.to_str().unwrap().to_owned())
        .unwrap_or_default();
    assert_eq!(response.headers().len(), usize::from(!label.is_empty()));
    (response.status().as_u16(), label)
}

fn network(server: SocketAddr) -> Arc<FakeNetwork> {
    Arc::new(FakeNetwork::to(server).answering(&[PUBLIC]))
}

async fn skip(time: Duration) {
    tokio::time::pause();
    tokio::time::advance(time).await;
    tokio::time::resume();
}

fn nowhere() -> SocketAddr {
    "127.0.0.1:9".parse().unwrap()
}

#[tokio::test]
async fn a_listed_host_gets_a_tunnel() {
    let (log, _guard) = Capture::start();
    let network = network(echo_server().await);
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    let mut tunnel = open(&driver, "A.test.:443").await;
    tunnel.echo("hello").await;
    tunnel.echo(&"x".repeat(300_000)).await;
    assert_eq!(network.queries(), ["a.test"]);
    assert_eq!(network.dialed(), ["8.8.8.8:443"]);
    assert!(log.lines().is_empty());
    tunnel.writer.send_data(Bytes::new(), true).unwrap();
    assert!(tunnel.receive().await.is_none());
    let line = log.wait_for("outcome").await;
    for field in [
        "INFO egress:",
        "node=\"cloud\"",
        "host=a.test",
        "port=443",
        "outcome=\"closed\"",
        "elapsed_ms=",
        "sent=300005",
        "received=300005",
    ] {
        assert!(line.contains(field), "{field}: {line}");
    }
}

#[tokio::test]
async fn a_literal_address_is_not_resolved() {
    let network = network(echo_server().await);
    let (stream, _proxy) = serve(&["127.0.0.1:8080", "[::1]:80"], Limits::default(), &network);
    let driver = driver(stream).await;
    open(&driver, "127.0.0.1:8080").await.echo("four").await;
    open(&driver, "[::1]:80").await.echo("six").await;
    open(&driver, "[::ffff:127.0.0.1]:8080").await;
    assert!(network.queries().is_empty());
    assert_eq!(
        network.dialed(),
        ["127.0.0.1:8080", "[::1]:80", "127.0.0.1:8080"]
    );
}

#[tokio::test]
async fn localhost_is_not_resolved() {
    let network = Arc::new(
        FakeNetwork::to(echo_server().await)
            .answering(&["169.254.169.254"])
            .failing("127.0.0.1"),
    );
    let (stream, _proxy) = serve(&["localhost:8080"], Limits::default(), &network);
    let driver = driver(stream).await;
    open(&driver, "localhost:8080").await.echo("hello").await;
    assert!(network.queries().is_empty());
    assert_eq!(network.dialed(), ["127.0.0.1:8080", "[::1]:8080"]);
}

#[tokio::test]
async fn an_unlisted_host_is_never_resolved() {
    let network = network(nowhere());
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    for authority in [
        "b.test:443",
        "x.a.test:443",
        "a.test:80",
        "8.8.8.8:443",
        "127.0.0.1:443",
        "[::1]:443",
    ] {
        assert_eq!(
            refusal(&driver, authority).await,
            (403, "not listed".to_owned()),
            "{authority}"
        );
    }
    assert!(network.queries().is_empty());
    assert!(network.dialed().is_empty());
}

#[tokio::test]
async fn the_connection_goes_to_the_checked_address() {
    let network = Arc::new(
        FakeNetwork::to(echo_server().await)
            .answering(&[PUBLIC])
            .answering(&["127.0.0.1"]),
    );
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    open(&driver, "a.test:443").await.echo("hello").await;
    assert_eq!(network.queries(), ["a.test"]);
    assert_eq!(network.dialed(), ["8.8.8.8:443"]);
    assert_eq!(
        refusal(&driver, "a.test:443").await,
        (403, "private address".to_owned())
    );
    assert_eq!(network.dialed(), ["8.8.8.8:443"]);
}

#[tokio::test]
async fn a_private_answer_among_public_ones_is_never_dialed() {
    let network = Arc::new(
        FakeNetwork::to(nowhere())
            .answering(&["10.0.0.1", PUBLIC, "::1"])
            .failing(PUBLIC),
    );
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    assert_eq!(
        refusal(&driver, "a.test:443").await,
        (502, "unreachable".to_owned())
    );
    assert_eq!(network.dialed(), ["8.8.8.8:443"]);
}

#[tokio::test]
async fn the_second_address_is_tried_when_the_first_fails() {
    let network = Arc::new(
        FakeNetwork::to(echo_server().await)
            .answering(&[PUBLIC, "1.1.1.1"])
            .failing(PUBLIC),
    );
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    open(&driver, "a.test:443").await.echo("hello").await;
    assert_eq!(network.dialed(), ["8.8.8.8:443", "1.1.1.1:443"]);
}

#[tokio::test]
async fn a_name_without_an_answer_is_unresolved() {
    let network = Arc::new(FakeNetwork::to(nowhere()));
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    assert_eq!(
        refusal(&driver, "a.test:443").await,
        (502, "unresolved name".to_owned())
    );
}

#[tokio::test]
async fn a_silent_destination_ends_at_the_deadline() {
    let network = Arc::new(
        FakeNetwork::to(nowhere())
            .answering(&[PUBLIC, "1.1.1.1"])
            .silent(PUBLIC)
            .silent("1.1.1.1"),
    );
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    let answer = refusal(&driver, "a.test:443");
    tokio::pin!(answer);
    while network.dialed().is_empty() {
        assert!(timeout(BRIEF, &mut answer).await.is_err());
    }
    for _ in 0..3 {
        skip(Duration::from_secs(3)).await;
        assert!(timeout(BRIEF, &mut answer).await.is_err());
    }
    skip(Duration::from_secs(1)).await;
    assert_eq!(answer.await, (502, "unreachable".to_owned()));
    assert_eq!(network.dialed(), ["8.8.8.8:443", "1.1.1.1:443"]);
}

#[tokio::test]
async fn a_silent_address_leaves_time_for_the_next() {
    let network = Arc::new(
        FakeNetwork::to(echo_server().await)
            .answering(&[PUBLIC, "1.1.1.1"])
            .silent(PUBLIC),
    );
    let limits = Limits {
        connect: 5 * BRIEF,
        ..Limits::default()
    };
    let (stream, _proxy) = serve(&["a.test"], limits, &network);
    let driver = driver(stream).await;
    open(&driver, "a.test:443").await.echo("hello").await;
    assert_eq!(network.dialed(), ["8.8.8.8:443", "1.1.1.1:443"]);
}

#[tokio::test]
async fn a_deadline_without_end_does_not_break_the_tunnel() {
    let network = network(echo_server().await);
    let limits = Limits {
        idle: Duration::MAX,
        ..Limits::default()
    };
    let (stream, _proxy) = serve(&["a.test"], limits, &network);
    let driver = driver(stream).await;
    open(&driver, "a.test:443").await.echo("hello").await;
}

#[tokio::test]
async fn a_name_server_that_never_answers_ends_at_the_deadline() {
    let network = Arc::new(FakeNetwork::to(nowhere()).never_answering());
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    let answer = refusal(&driver, "a.test:443");
    tokio::pin!(answer);
    while network.queries().is_empty() {
        assert!(timeout(BRIEF, &mut answer).await.is_err());
    }
    skip(Duration::from_secs(4)).await;
    assert!(timeout(BRIEF, &mut answer).await.is_err());
    skip(Duration::from_secs(1)).await;
    assert_eq!(answer.await, (502, "unresolved name".to_owned()));
}

#[tokio::test]
async fn a_quiet_tunnel_survives_until_the_idle_limit() {
    let (log, _guard) = Capture::start();
    let network = network(echo_server().await);
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    let mut tunnel = open(&driver, "a.test:443").await;
    tunnel.echo("before").await;
    for _ in 0..2 {
        skip(9 * MINUTE).await;
        tunnel.echo("still here").await;
    }
    skip(11 * MINUTE).await;
    assert_eq!(tunnel.reset_reason().await, Some(Reason::CONNECT_ERROR));
    log.wait_for("outcome=\"idle\"").await;
}

#[test]
fn the_idle_limit_is_never_shorter_than_the_deadline_of_the_core() {
    let idle = |deadline| {
        let network = Arc::new(FakeNetwork::to(nowhere()));
        Proxy::new(
            "cloud".to_owned(),
            Vec::new(),
            deadline,
            Dialer::new(network),
        )
        .limits
        .idle
    };
    assert_eq!(idle(2 * MINUTE), 10 * MINUTE);
    assert_eq!(idle(30 * MINUTE), 31 * MINUTE);
    assert_eq!(idle(Duration::MAX), Duration::MAX);
}

#[tokio::test]
async fn the_thirty_third_tunnel_is_refused_and_frees_up_later() {
    let network = network(echo_server().await);
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    let mut tunnels = Vec::new();
    for _ in 0..32 {
        tunnels.push(open(&driver, "a.test:443").await);
    }
    assert_eq!(
        refusal(&driver, "a.test:443").await,
        (429, "too many tunnels".to_owned())
    );
    assert_eq!(network.dialed().len(), 32);
    tunnels.pop();
    let start = Instant::now();
    let mut opened = loop {
        let (response, writer) = request(&driver, connect_to("a.test:443")).await;
        if response.status() == 200 {
            break Tunnel {
                writer,
                reader: response.into_body(),
            };
        }
        assert!(start.elapsed() < PATIENCE);
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    opened.echo("hello").await;
    tunnels[0].echo("and the others are fine").await;
}

#[tokio::test]
async fn a_place_that_is_about_to_be_free_is_waited_for() {
    let limits = Limits {
        tunnels: 2,
        ..Limits::default()
    };
    let (stream, _proxy) = serve(&["a.test"], limits, &network(echo_server().await));
    let driver = driver(stream).await;
    let held = open(&driver, "a.test:443").await;
    let closing = open(&driver, "a.test:443").await;
    let later = async {
        tokio::time::sleep(5 * BRIEF).await;
        drop(closing);
    };
    let (mut opened, ()) = tokio::join!(open(&driver, "a.test:443"), later);
    opened.echo("hello").await;
    drop(held);
}

#[tokio::test]
async fn an_abandoned_lookup_frees_its_tunnel_and_is_not_repeated() {
    let network = Arc::new(
        FakeNetwork::to(echo_server().await)
            .answering(&[PUBLIC])
            .holding("a."),
    );
    let limits = Limits {
        tunnels: 1,
        ..Limits::default()
    };
    let (stream, _proxy) = serve(&["a.test", "b.test"], limits, &network);
    let mut driver = driver(stream).await;
    let abandoned = driver
        .send_request(connect_to("a.test:443"), false)
        .unwrap();
    while network.queries().is_empty() {
        tokio::task::yield_now().await;
    }
    drop(abandoned);
    tokio::time::sleep(BRIEF).await;
    open(&driver, "b.test:443").await.echo("hello").await;
    tokio::time::sleep(BRIEF).await;
    let (again, _writer) = driver
        .send_request(connect_to("a.test:443"), false)
        .unwrap();
    tokio::time::sleep(BRIEF).await;
    assert_eq!(network.queries(), ["a.test", "b.test"]);
    network.release("a.");
    assert_eq!(
        timeout(PATIENCE, again).await.unwrap().unwrap().status(),
        200
    );
}

#[tokio::test]
async fn refusals_do_not_use_up_the_connection() {
    let network = network(echo_server().await);
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    let mut writers = Vec::new();
    for _ in 0..200 {
        let (response, writer) = request(&driver, connect_to("b.test:443")).await;
        assert_eq!(response.status(), 403);
        writers.push(writer);
    }
    open(&driver, "a.test:443").await.echo("hello").await;
}

#[tokio::test]
async fn a_stalled_tunnel_does_not_hold_the_others() {
    let echo = echo_server().await;
    let deaf = listen(|stream| async move {
        rustix::net::sockopt::set_socket_recv_buffer_size(&stream, 4096).unwrap();
        std::future::pending::<()>().await;
        drop(stream);
    })
    .await;
    let network = Arc::new(FakeNetwork::to(echo).route(9000, deaf).answering(&[PUBLIC]));
    let rules = ["a.test", "deaf.test:9000"];
    let (stream, _proxy) = serve(&rules, Limits::default(), &network);
    let driver = driver(stream).await;
    let mut stalled = Vec::new();
    for _ in 0..4 {
        let mut tunnel = open(&driver, "deaf.test:9000").await;
        tunnel.send(&"x".repeat(16 * 1024 * 1024));
        stalled.push(tunnel);
    }
    tokio::time::sleep(10 * BRIEF).await;
    open(&driver, "a.test:443").await.echo("hello").await;
}

#[tokio::test]
async fn a_get_is_not_a_tunnel() {
    let network = network(nowhere());
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    for method in [Method::GET, Method::POST, Method::OPTIONS] {
        let get = Request::builder()
            .method(method)
            .uri("https://a.test/v1")
            .body(())
            .unwrap();
        let (response, _writer) = request(&driver, get).await;
        assert_eq!(described(&response), (405, "malformed request".to_owned()));
    }
    assert!(network.queries().is_empty());
}

#[tokio::test]
async fn a_target_that_is_not_a_host_and_a_port_is_malformed() {
    let network = network(nowhere());
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    for authority in [
        "a.test",
        "a.test:0",
        "user@a.test:443",
        "127.1:443",
        "0x7f000001:443",
        "2130706433:443",
        "*.a.test:443",
    ] {
        assert_eq!(
            refusal(&driver, authority).await,
            (400, "malformed request".to_owned()),
            "{authority}"
        );
    }
    assert!(network.queries().is_empty());
}

#[tokio::test]
async fn an_oversized_authority_is_refused() {
    let network = network(echo_server().await);
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    let long = format!("{}.a.test:443", "x".repeat(300));
    assert_eq!(
        refusal(&driver, &long).await,
        (400, "malformed request".to_owned())
    );
    let huge = format!("{}.a.test:443", "x".repeat(5_000));
    let (response, _writer) = request(&driver, connect_to(&huge)).await;
    assert_eq!(response.status(), 431);
    let mut headed = connect_to("a.test:443");
    headed
        .headers_mut()
        .insert("padding", "x".repeat(5_000).parse().unwrap());
    let (response, _writer) = request(&driver, headed).await;
    assert_eq!(response.status(), 431);
    assert!(network.queries().is_empty());
    open(&driver, "a.test:443").await.echo("hello").await;
}

#[tokio::test]
async fn dropping_the_proxy_closes_open_tunnels() {
    let (log, _guard) = Capture::start();
    let (closed, mut closes) = tokio::sync::mpsc::unbounded_channel();
    let server = listen(move |mut stream| {
        let closed = closed.clone();
        async move {
            let mut greeting = [0; 5];
            stream.read_exact(&mut greeting).await.unwrap();
            stream.write_all(&greeting).await.unwrap();
            let _ = stream.read_to_end(&mut Vec::new()).await;
            closed.send(()).unwrap();
        }
    })
    .await;
    let network = network(server);
    let (stream, proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    let mut tunnels = [
        open(&driver, "a.test:443").await,
        open(&driver, "a.test:443").await,
    ];
    for tunnel in &mut tunnels {
        tunnel.echo("hello").await;
    }
    drop(proxy);
    for tunnel in &mut tunnels {
        assert!(tunnel.receive().await.unwrap().is_err());
        timeout(PATIENCE, closes.recv()).await.unwrap().unwrap();
    }
    assert!(driver.clone().ready().await.is_err());
    log.wait_for("outcome=\"stopped\"").await;
}

#[tokio::test]
async fn dropping_the_proxy_stops_a_connection_in_progress() {
    let (log, _guard) = Capture::start();
    let network = Arc::new(
        FakeNetwork::to(nowhere())
            .answering(&[PUBLIC])
            .silent(PUBLIC),
    );
    let (stream, proxy) = serve(&["a.test"], Limits::default(), &network);
    let mut driver = driver(stream).await;
    let (_response, _writer) = driver
        .send_request(connect_to("a.test:443"), false)
        .unwrap();
    while network.dialed().is_empty() {
        tokio::task::yield_now().await;
    }
    drop(proxy);
    log.wait_for("outcome=\"stopped\"").await;
}

#[tokio::test]
async fn a_driver_that_goes_away_frees_its_tunnels() {
    let (log, _guard) = Capture::start();
    let network = network(echo_server().await);
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let (sender, connection) = h2::client::handshake::<_>(stream).await.unwrap();
    let connection = tokio::spawn(connection);
    let sender = sender.ready().await.unwrap();
    open(&sender, "a.test:443").await.echo("hello").await;
    connection.abort();
    log.wait_for("outcome").await;
}

#[tokio::test]
async fn a_cancelled_tunnel_ends_while_its_destination_is_silent() {
    let (log, _guard) = Capture::start();
    let server = listen(|stream| async move {
        std::future::pending::<()>().await;
        drop(stream);
    })
    .await;
    let network = network(server);
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    let mut tunnel = open(&driver, "a.test:443").await;
    tunnel.writer.send_data(Bytes::new(), true).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(log.lines().is_empty());
    drop(tunnel);
    log.wait_for("outcome=\"cancelled\"").await;
}

#[tokio::test]
async fn a_broken_destination_is_not_a_clean_end() {
    let (log, _guard) = Capture::start();
    let server = listen(|mut stream| async move {
        stream.read_exact(&mut [0; 5]).await.unwrap();
        stream.write_all(b"half").await.unwrap();
        stream.set_zero_linger().unwrap();
    })
    .await;
    let network = network(server);
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    let mut tunnel = open(&driver, "a.test:443").await;
    tunnel.send("hello");
    let error = loop {
        match tunnel.receive().await {
            Some(Ok(_)) => {}
            Some(Err(error)) => break error,
            None => panic!("the tunnel ended as if the answer were complete"),
        }
    };
    assert_eq!(error.reason(), Some(Reason::CONNECT_ERROR));
    log.wait_for("outcome=\"failed\"").await;
}

#[tokio::test]
async fn a_destination_that_breaks_during_an_upload_is_not_a_clean_end() {
    let server = listen(|mut stream| async move {
        stream.read_exact(&mut [0; 5]).await.unwrap();
        stream.write_all(b"half").await.unwrap();
        stream.set_zero_linger().unwrap();
    })
    .await;
    let network = network(server);
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    for round in 0..50 {
        let mut tunnel = open(&driver, "a.test:443").await;
        for _ in 0..64 {
            tunnel.send(&"x".repeat(16 * 1024));
        }
        let ended = loop {
            match tunnel.receive().await {
                Some(Ok(_)) => {}
                ended => break ended,
            }
        };
        assert!(
            ended.is_some(),
            "round {round} ended as if it were complete"
        );
    }
}

#[tokio::test]
async fn half_closing_keeps_the_answer_coming() {
    let network = network(answers_after_the_end().await);
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    let mut tunnel = open(&driver, "a.test:443").await;
    tunnel.send("question");
    tunnel.writer.send_data(Bytes::new(), true).unwrap();
    let mut answer = Vec::new();
    while let Some(bytes) = tunnel.receive().await {
        answer.extend_from_slice(&bytes.unwrap());
    }
    assert_eq!(answer, b"got question");
}

async fn everything_received(tunnel: &mut Tunnel) -> (Vec<u8>, Option<h2::Error>) {
    let mut heard = Vec::new();
    loop {
        match tunnel.receive().await {
            Some(Ok(bytes)) => heard.extend_from_slice(&bytes),
            Some(Err(error)) => return (heard, Some(error)),
            None => return (heard, None),
        }
    }
}

#[tokio::test]
async fn an_early_answer_survives_a_broken_upload() {
    const ANSWER: &[u8] = b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 2\r\n\r\nno";
    let (log, _guard) = Capture::start();
    let server = listen(|mut stream| async move {
        stream.read_exact(&mut [0; 5]).await.unwrap();
        stream.write_all(ANSWER).await.unwrap();
    })
    .await;
    let network = network(server);
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    for round in 0..50 {
        let mut tunnel = open(&driver, "a.test:443").await;
        for _ in 0..32 {
            tunnel.send(&"x".repeat(16 * 1024));
        }
        let (heard, error) = everything_received(&mut tunnel).await;
        assert_eq!(heard, ANSWER, "round {round}");
        assert_eq!(
            error.and_then(|error| error.reason()),
            Some(Reason::CONNECT_ERROR),
            "round {round}"
        );
    }
    log.wait_for("outcome=\"failed\"").await;
    assert!(!log.text().contains("outcome=\"closed\""));
}

#[tokio::test]
async fn an_upload_that_breaks_after_the_answer_is_not_a_clean_end() {
    let (log, _guard) = Capture::start();
    let (answered, mut answers) = tokio::sync::mpsc::unbounded_channel();
    let server = listen(move |mut stream| {
        let answered = answered.clone();
        async move {
            stream.write_all(b"answer").await.unwrap();
            stream.shutdown().await.unwrap();
            answered.send(()).unwrap();
            tokio::time::sleep(5 * BRIEF).await;
            stream.set_zero_linger().unwrap();
        }
    })
    .await;
    let network = network(server);
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    let mut tunnel = open(&driver, "a.test:443").await;
    tunnel.send(&"x".repeat(16 * 1024 * 1024));
    timeout(PATIENCE, answers.recv()).await.unwrap().unwrap();
    let (heard, error) = everything_received(&mut tunnel).await;
    assert_eq!(heard, b"answer");
    assert!(error.is_none());
    let line = log.wait_for("outcome").await;
    assert!(line.contains("outcome=\"failed\""), "{line}");
}

#[tokio::test]
async fn a_cancelled_upload_ends_after_the_destination_said_everything() {
    let (log, _guard) = Capture::start();
    let server = listen(|mut stream| async move {
        rustix::net::sockopt::set_socket_recv_buffer_size(&stream, 4096).unwrap();
        stream.shutdown().await.unwrap();
        std::future::pending::<()>().await;
    })
    .await;
    let network = network(server);
    let limits = Limits {
        tunnels: 1,
        ..Limits::default()
    };
    let (stream, _proxy) = serve(&["a.test"], limits, &network);
    let driver = driver(stream).await;
    let mut tunnel = open(&driver, "a.test:443").await;
    tunnel.send(&"x".repeat(16 * 1024 * 1024));
    assert!(tunnel.receive().await.is_none());
    tokio::time::sleep(50 * BRIEF).await;
    assert!(log.lines().is_empty());
    drop(tunnel);
    timeout(20 * BRIEF, log.wait_for("outcome=\"cancelled\""))
        .await
        .unwrap();
}

fn literal(name_index: u8, value: &[u8]) -> Vec<u8> {
    let mut field = vec![name_index, u8::try_from(value.len()).unwrap()];
    field.extend_from_slice(value);
    field
}

fn raw_connect(authority: &[u8]) -> Vec<u8> {
    raw_connect_with(EMPTY_SETTINGS, authority)
}

fn raw_connect_with(settings: &[u8], authority: &[u8]) -> Vec<u8> {
    let mut block = literal(2, b"CONNECT");
    block.extend(literal(1, authority));
    let mut bytes = [PREFACE, settings].concat();
    bytes.extend([0, 0, u8::try_from(block.len()).unwrap(), 1, 4, 0, 0, 0, 1]);
    bytes.extend(block);
    bytes
}

async fn frames(raw: &mut UnixStream) -> Vec<(u8, u32)> {
    let mut bytes = Vec::new();
    while let Ok(read) = timeout(5 * BRIEF, raw.read_buf(&mut bytes)).await {
        assert!(read.unwrap() > 0);
    }
    frames_of(&bytes)
}

fn frames_of(bytes: &[u8]) -> Vec<(u8, u32)> {
    let mut frames = Vec::new();
    let mut rest = bytes;
    while let [a, b, c, kind, _flags, i, j, k, l, tail @ ..] = rest {
        let size = u32::from_be_bytes([0, *a, *b, *c]) as usize;
        frames.push((*kind, u32::from_be_bytes([*i, *j, *k, *l])));
        rest = &tail[size..];
    }
    frames
}

async fn piled_up(
    server: SocketAddr,
    first_window: u32,
    granted: usize,
    done: impl Future<Output = ()>,
) -> usize {
    let (mut raw, daemon) = UnixStream::pair().unwrap();
    rustix::net::sockopt::set_socket_send_buffer_size(&daemon, 4096).unwrap();
    let _proxy = Proxy {
        node: "cloud".to_owned(),
        rules: vec!["a.test".parse().unwrap()],
        limits: Limits::default(),
        dialer: Dialer::new(network(server)),
        server: None,
        session: None,
    }
    .serve(daemon);
    let mut settings = vec![0, 0, 6, 4, 0, 0, 0, 0, 0, 0, 4];
    settings.extend(first_window.to_be_bytes());
    raw.write_all(&raw_connect_with(&settings, b"a.test:443"))
        .await
        .unwrap();
    tokio::time::sleep(5 * BRIEF).await;
    let mut grant = [0, 0, 4, 8, 0, 0, 0, 0, 1].to_vec();
    grant.extend(1u32.to_be_bytes());
    for _ in 0..granted {
        raw.write_all(&grant).await.unwrap();
        tokio::task::yield_now().await;
    }
    timeout(PATIENCE, done).await.unwrap();
    tokio::time::sleep(5 * BRIEF).await;
    let received = frames(&mut raw).await;
    received.iter().filter(|(kind, _)| *kind == 0).count()
}

#[tokio::test]
async fn a_driver_that_grants_one_byte_at_a_time_cannot_pile_up_frames() {
    let server = listen(|mut stream| async move {
        let _ = stream.write_all(&[b'x'; 64 * 1024]).await;
        std::future::pending::<()>().await;
    })
    .await;
    let piled = piled_up(server, 1, 10_000, async {}).await;
    assert!((1..2_500).contains(&piled), "{piled} frames of one byte");
}

#[tokio::test]
async fn a_destination_that_sends_one_byte_at_a_time_cannot_pile_up_frames() {
    let (written, mut writes) = tokio::sync::mpsc::unbounded_channel();
    let server = listen(move |mut stream| {
        let written = written.clone();
        async move {
            stream.set_nodelay(true).unwrap();
            for _ in 0..5_000 {
                stream.write_all(b"x").await.unwrap();
                tokio::task::yield_now().await;
            }
            written.send(()).unwrap();
            std::future::pending::<()>().await;
        }
    })
    .await;
    let done = async { writes.recv().await.unwrap() };
    let piled = piled_up(server, 65_535, 0, done).await;
    assert!((1..2_500).contains(&piled), "{piled} frames of one byte");
}

#[tokio::test]
async fn an_honest_upload_of_many_small_writes_arrives_whole() {
    const WRITES: usize = 40_000;
    let (sent, started) = tokio::sync::watch::channel(false);
    let server = listen(move |mut stream| {
        let mut started = started.clone();
        async move {
            started.wait_for(|started| *started).await.unwrap();
            let mut received = Vec::new();
            stream.read_to_end(&mut received).await.unwrap();
            let answer = received.len().to_string();
            stream.write_all(answer.as_bytes()).await.unwrap();
        }
    })
    .await;
    let network = Arc::new(
        FakeNetwork::to(server)
            .answering(&[PUBLIC])
            .with_send_buffer(4096),
    );
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    let mut tunnel = open(&driver, "a.test:443").await;
    for _ in 0..WRITES {
        tunnel.send("x");
    }
    tunnel.writer.send_data(Bytes::new(), true).unwrap();
    tokio::time::sleep(10 * BRIEF).await;
    sent.send_replace(true);
    let mut heard = Vec::new();
    while let Some(bytes) = tunnel.receive().await {
        heard.extend_from_slice(&bytes.unwrap());
    }
    assert_eq!(heard, WRITES.to_string().as_bytes());
}

#[tokio::test]
async fn the_log_never_names_an_unlisted_host() {
    let (log, _guard) = Capture::start();
    let network = network(nowhere());
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    let mut secret = connect_to("hunter2.evil.test:443");
    secret
        .headers_mut()
        .insert("authorization", "hunter2".parse().unwrap());
    let (response, _writer) = request(&driver, secret).await;
    assert_eq!(response.status(), 403);
    assert_eq!(refusal(&driver, "hunter2:0").await.0, 400);
    let get = Request::builder()
        .uri("https://hunter2.test/hunter2?hunter2")
        .body(())
        .unwrap();
    request(&driver, get).await;

    let (mut raw, _second_proxy) = serve(&["a.test"], Limits::default(), &network);
    raw.write_all(&raw_connect(b"hunter2 evil.test:443"))
        .await
        .unwrap();
    let reset = |frame: &(u8, u32)| *frame == (3, 1);
    assert_eq!(
        frames(&mut raw)
            .await
            .iter()
            .filter(|frame| reset(frame))
            .count(),
        1
    );

    let lines = log.lines();
    assert_eq!(lines.len(), 3, "{lines:#?}");
    assert!(
        lines[0].contains("outcome=\"refused\" refused=\"not listed\""),
        "{lines:#?}"
    );
    assert!(!lines[0].contains("host"), "{lines:#?}");
    assert!(!lines[0].contains("port"), "{lines:#?}");
    assert!(!log.text().contains("hunter2"), "{}", log.text());
}

#[tokio::test]
async fn a_refusal_of_a_listed_host_names_it() {
    let (log, _guard) = Capture::start();
    let network = Arc::new(FakeNetwork::to(nowhere()).answering(&["10.0.0.1"]));
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    refusal(&driver, "a.test:443").await;
    let line = log.wait_for("private address").await;
    assert!(line.contains("host=a.test port=443"), "{line}");
    assert!(!line.contains("10.0.0.1"), "{line}");
    assert!(!line.contains("suppressed"), "{line}");
}

#[tokio::test]
async fn refusals_are_rate_limited_and_counted() {
    let (log, _guard) = Capture::start();
    let network = network(nowhere());
    let (stream, proxy) = serve(&["a.test"], Limits::default(), &network);
    let driver = driver(stream).await;
    for _ in 0..67 {
        refusal(&driver, "b.test:443").await;
    }
    assert_eq!(log.lines().len(), 10);
    skip(MINUTE).await;
    for _ in 0..13 {
        refusal(&driver, "b.test:443").await;
    }
    let lines = log.lines();
    assert_eq!(lines.len(), 20);
    assert!(lines[10].contains("suppressed=57"), "{}", lines[10]);
    assert!(!lines[11].contains("suppressed"), "{}", lines[11]);
    drop(proxy);
    log.wait_for("suppressed=3").await;
}

#[tokio::test]
async fn abandoned_openings_are_rate_limited_too() {
    let (log, _guard) = Capture::start();
    let network = Arc::new(
        FakeNetwork::to(nowhere())
            .answering(&[PUBLIC])
            .silent(PUBLIC),
    );
    let (stream, proxy) = serve(&["a.test"], Limits::default(), &network);
    let mut driver = driver(stream).await;
    for opened in 1..=15 {
        let abandoned = driver
            .send_request(connect_to("a.test:443"), false)
            .unwrap();
        while network.dialed().len() < opened {
            tokio::task::yield_now().await;
        }
        drop(abandoned);
    }
    log.wait_for("outcome=\"cancelled\"").await;
    tokio::time::sleep(5 * BRIEF).await;
    assert_eq!(log.lines().len(), 10);
    drop(proxy);
    log.wait_for("suppressed=5").await;
}

async fn open_and_close(driver: &SendRequest<Bytes>, times: usize) {
    for _ in 0..times {
        let mut tunnel = open(driver, "a.test:443").await;
        tunnel.writer.send_data(Bytes::new(), true).unwrap();
        assert!(tunnel.receive().await.is_none());
    }
}

#[tokio::test]
async fn finished_tunnels_leave_a_bounded_log_with_a_count() {
    let (log, _guard) = Capture::start();
    let dialer = Dialer::with(
        network(echo_server().await),
        Quotas {
            burst: 1_000,
            ..Quotas::default()
        },
    );
    let (stream, proxy) = serve_with(&["a.test"], Limits::default(), &dialer);
    open_and_close(&driver(stream).await, 100).await;
    log.wait_for("outcome").await;
    drop(proxy);
    let line = log.wait_for("suppressed=40").await;
    assert!(line.contains("INFO egress: node=\"cloud\""), "{line}");
    assert!(!line.contains("host"), "{line}");
    assert_eq!(log.lines().len(), 61);

    let (stream, proxy) = serve_with(&["a.test"], Limits::default(), &dialer);
    open_and_close(&driver(stream).await, 5).await;
    drop(proxy);
    log.wait_for("suppressed=5").await;
    assert_eq!(log.lines().len(), 62);
    skip(MINUTE).await;
    let (stream, _proxy) = serve_with(&["a.test"], Limits::default(), &dialer);
    open_and_close(&driver(stream).await, 1).await;
    log.wait_for("outcome=\"closed\"").await;
    tokio::time::sleep(BRIEF).await;
    assert_eq!(log.lines().len(), 63);
}

#[tokio::test]
async fn a_restarted_driver_does_not_renew_its_refusals() {
    let (log, _guard) = Capture::start();
    let dialer = Dialer::new(network(nowhere()));
    for _ in 0..3 {
        let (stream, _proxy) = serve_with(&["a.test"], Limits::default(), &dialer);
        let driver = driver(stream).await;
        for _ in 0..6 {
            refusal(&driver, "b.test:443").await;
        }
    }
    let named = |line: &String| line.contains("refused=\"not listed\"");
    assert_eq!(log.lines().iter().filter(|line| named(line)).count(), 10);
}

#[tokio::test]
async fn openings_are_paced_after_a_burst_even_if_the_driver_restarts() {
    let quotas = Quotas {
        burst: 4,
        pace: Duration::from_millis(100),
        ..Quotas::default()
    };
    let dialer = Dialer::with(network(echo_server().await), quotas);
    let start = Instant::now();
    for _ in 0..2 {
        let (stream, _proxy) = serve_with(&["a.test"], Limits::default(), &dialer);
        open_and_close(&driver(stream).await, 4).await;
    }
    assert!(start.elapsed() >= Duration::from_millis(400));
}

#[tokio::test]
async fn one_node_does_not_pace_another() {
    let network = network(echo_server().await);
    let quotas = Quotas {
        burst: 1,
        ..Quotas::default()
    };
    let dialer = Dialer::with(network.clone(), quotas);
    tokio::time::pause();
    let start = Instant::now();
    for node in ["one", "two", "three"] {
        dialer.turn(node).await;
    }
    assert_eq!(start.elapsed(), Duration::ZERO);
    for _ in 0..8 {
        dialer.turn("one").await;
    }
    assert!(start.elapsed() >= Duration::from_secs(1));
}

#[tokio::test]
async fn who_stops_waiting_for_a_turn_does_not_use_it() {
    let quotas = Quotas {
        burst: 1,
        ..Quotas::default()
    };
    let dialer = Dialer::with(network(nowhere()), quotas);
    tokio::time::pause();
    dialer.turn("one").await;
    for _ in 0..50 {
        assert!(timeout(BRIEF / 20, dialer.turn("one")).await.is_err());
    }
    let start = Instant::now();
    dialer.turn("one").await;
    assert!(start.elapsed() <= Duration::from_millis(80));
}

#[tokio::test]
async fn the_count_includes_the_tunnels_that_the_proxy_closes() {
    let (log, _guard) = Capture::start();
    let (stream, proxy) = serve(
        &["a.test"],
        Limits::default(),
        &network(echo_server().await),
    );
    let driver = driver(stream).await;
    open_and_close(&driver, 58).await;
    let mut held = Vec::new();
    for _ in 0..5 {
        held.push(open(&driver, "a.test:443").await);
    }
    drop(proxy);
    log.wait_for("suppressed=3").await;
}

#[tokio::test]
async fn a_descriptor_sent_by_the_driver_is_discarded() {
    let network = network(nowhere());
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network);
    let (watched, sent) = UnixStream::pair().unwrap();
    let descriptors = [sent.as_fd()];
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    assert!(control.push(SendAncillaryMessage::ScmRights(&descriptors)));
    stream.writable().await.unwrap();
    sendmsg(
        &stream,
        &[IoSlice::new(PREFACE)],
        &mut control,
        SendFlags::empty(),
    )
    .unwrap();
    drop(sent);
    let mut watched = watched;
    let read = timeout(PATIENCE, watched.read(&mut [0; 1])).await;
    assert_eq!(read.unwrap().unwrap(), 0);
}

struct Shelf {
    lines: std::sync::Mutex<Vec<Line>>,
}

impl LocalServer for Shelf {
    fn open(&self) -> BoxFuture<'_, Option<Line>> {
        Box::pin(async { self.lines.lock().unwrap().pop() })
    }
}

fn local_line() -> (
    Line,
    tokio::io::DuplexStream,
    tokio::sync::oneshot::Receiver<()>,
) {
    let (near, far) = tokio::io::duplex(64 * 1024);
    let (reader, writer) = tokio::io::split(near);
    let (held, gone) = tokio::sync::oneshot::channel::<()>();
    let line = Line {
        reader: Box::new(reader),
        writer: Box::new(writer),
        held: Box::new(held),
    };
    (line, far, gone)
}

fn with_a_server(lines: Vec<Line>, limits: Limits) -> (UnixStream, grusmi_egress::ProxyHandle) {
    let (driver, daemon) = UnixStream::pair().unwrap();
    let proxy = Proxy {
        node: "stock".to_owned(),
        rules: Vec::new(),
        limits,
        dialer: Dialer::new(network(nowhere())),
        server: Some(Arc::new(Shelf {
            lines: std::sync::Mutex::new(lines),
        })),
        session: None,
    };
    (driver, proxy.serve(daemon))
}

#[tokio::test]
async fn a_local_server_is_one_more_destination_and_the_only_one() {
    let (line, mut server, gone) = local_line();
    let (stream, _proxy) = with_a_server(vec![line], Limits::default());
    let driver = driver(stream).await;
    let mut tunnel = open(&driver, "box:1").await;
    tunnel.send("{\"id\":1}\n");
    let mut heard = [0; 9];
    server.read_exact(&mut heard).await.unwrap();
    assert_eq!(&heard, b"{\"id\":1}\n");
    server.write_all(b"answer\n").await.unwrap();
    assert_eq!(tunnel.receive().await.unwrap().unwrap(), "answer\n");
    for other in ["a.test:443", "box:2", "box:443", "127.0.0.1:1"] {
        assert_eq!(refusal(&driver, other).await.1, "not listed", "{other}");
    }
    drop(tunnel);
    assert!(timeout(PATIENCE, gone).await.unwrap().is_err());
    assert_eq!(
        refusal(&driver, "box:1").await,
        (503, "no local server".to_owned())
    );
}

#[tokio::test]
async fn a_server_that_ends_closes_its_line_and_a_quiet_one_does_not() {
    let (line, server, gone) = local_line();
    let limits = Limits {
        idle: MINUTE,
        ..Limits::default()
    };
    let (stream, proxy) = with_a_server(vec![line], limits);
    let driver = driver(stream).await;
    let mut tunnel = open(&driver, "box:1").await;
    skip(10 * MINUTE).await;
    tunnel.send("still here\n");
    drop(server);
    assert!(tunnel.receive().await.is_none_or(|end| end.is_err()));
    drop(proxy);
    assert!(timeout(PATIENCE, gone).await.unwrap().is_err());
}

#[tokio::test]
async fn without_a_local_server_its_name_is_a_host_like_any_other() {
    let (stream, _proxy) = serve(&["a.test"], Limits::default(), &network(nowhere()));
    let driver = driver(stream).await;
    assert_eq!(refusal(&driver, "box:1").await.1, "not listed");
}

#[tokio::test]
async fn a_session_is_a_destination_only_for_who_has_one() {
    let (line, mut keys, _gone) = local_line();
    let (driver_end, daemon_end) = UnixStream::pair().unwrap();
    let proxy = Proxy::new(
        "notion".to_owned(),
        Vec::new(),
        MINUTE,
        Dialer::new(network(nowhere())),
    );
    let _proxy = proxy
        .with_session(Some(Arc::new(Shelf {
            lines: std::sync::Mutex::new(vec![line]),
        })))
        .serve(daemon_end);
    let driver_end = driver(driver_end).await;
    let mut tunnel = open(&driver_end, "session:1").await;
    keys.write_all(b"key\n").await.unwrap();
    assert_eq!(tunnel.receive().await.unwrap().unwrap(), "key\n");
    for other in ["box:1", "session:2", "session:443"] {
        assert_eq!(refusal(&driver_end, other).await.1, "not listed", "{other}");
    }
    let (stream, _proxy) = with_a_server(Vec::new(), Limits::default());
    let without = driver(stream).await;
    assert_eq!(refusal(&without, "session:1").await.1, "not listed");
}
