mod support;

use std::error::Error;
use std::fs;
use std::net::SocketAddr;
use std::os::unix::net::UnixStream as Channel;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use grusmi_egress::{
    Dialer, Egress, EgressError, HttpsClient, Limits, Proxy, ProxyHandle, Refusal, cause,
    https_client,
};
use http::Uri;
use http_body_util::BodyExt;
use support::web::{Authority, large, plain};
use support::{Capture, FakeNetwork, PATIENCE, PUBLIC, serve};
use tempfile::TempDir;
use tokio::net::UnixStream;
use tokio::task::JoinSet;
use tokio::time::timeout;

type Failure = Box<dyn Error + Send + Sync>;

async fn client(stream: UnixStream, roots: Option<&Path>) -> HttpsClient {
    https_client(Egress::over(stream).await.unwrap(), roots).unwrap()
}

async fn get(client: &HttpsClient, url: &str) -> Result<(u16, String), Failure> {
    let fetched = async {
        let response = client.get(url.parse::<Uri>()?).await?;
        let status = response.status().as_u16();
        let body = response.into_body().collect().await?.to_bytes();
        Ok((status, String::from_utf8(body.to_vec())?))
    };
    timeout(PATIENCE, fetched).await?
}

fn chain(error: &(dyn Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut next = error.source();
    while let Some(error) = next {
        text = format!("{text}: {error}");
        next = error.source();
    }
    text
}

fn network(plain: SocketAddr, tls: SocketAddr) -> Arc<FakeNetwork> {
    Arc::new(FakeNetwork::to(tls).route(80, plain).answering(&[PUBLIC]))
}

fn nowhere() -> SocketAddr {
    "127.0.0.1:9".parse().unwrap()
}

#[tokio::test]
async fn plain_and_tls_requests_share_one_descriptor() {
    let authority = Authority::new();
    let network = network(plain().await, authority.serve().await);
    let rules = ["plain.test:80", "secure.test"];
    let (stream, _proxy) = serve(&rules, Limits::default(), &network);
    let client = client(stream, Some(&authority.root())).await;
    let mut requests = JoinSet::new();
    for url in [
        "http://plain.test/one",
        "https://secure.test/two",
        "http://plain.test/large",
        "https://secure.test/large",
    ] {
        let client = client.clone();
        requests.spawn(async move { (url, get(&client, url).await.unwrap()) });
    }
    while let Some(finished) = requests.join_next().await {
        let (url, (status, body)) = finished.unwrap();
        assert_eq!(status, 200, "{url}");
        match url.rsplit('/').next().unwrap() {
            "large" => assert!(body == large(), "{url}"),
            path => assert_eq!(body, format!("you asked for /{path}")),
        }
    }
}

#[tokio::test]
async fn an_unknown_certificate_is_rejected() {
    let authority = Authority::new();
    let network = network(nowhere(), authority.serve().await);
    let (stream, _proxy) = serve(&["secure.test"], Limits::default(), &network);
    let client = client(stream, None).await;
    let error = get(&client, "https://secure.test/").await.unwrap_err();
    assert!(
        chain(&*error).contains("UnknownIssuer"),
        "{}",
        chain(&*error)
    );
    assert!(cause(&*error).is_none());
}

#[tokio::test]
async fn an_extra_root_is_accepted() {
    let authority = Authority::new();
    let network = network(nowhere(), authority.serve().await);
    let rules = ["secure.test", "127.0.0.1:8443"];
    let (stream, _proxy) = serve(&rules, Limits::default(), &network);
    let client = client(stream, Some(&authority.root())).await;
    for url in ["https://Secure.test./", "https://127.0.0.1:8443/"] {
        assert_eq!(
            get(&client, url).await.unwrap(),
            (200, "you asked for /".to_owned()),
            "{url}"
        );
    }
}

#[tokio::test]
async fn the_certificate_must_match_the_host() {
    let authority = Authority::new();
    let network = network(nowhere(), authority.serve().await);
    let (stream, _proxy) = serve(&["other.test"], Limits::default(), &network);
    let client = client(stream, Some(&authority.root())).await;
    let error = get(&client, "https://other.test/").await.unwrap_err();
    assert_eq!(network.queries(), ["other.test"]);
    assert!(
        chain(&*error).contains("not valid for name"),
        "{}",
        chain(&*error)
    );
}

#[tokio::test]
async fn roots_that_cannot_be_read_are_an_error() {
    let dir = TempDir::new().unwrap();
    let empty = dir.path().join("empty.pem");
    fs::write(&empty, "no certificate here\n").unwrap();
    let broken = dir.path().join("broken.pem");
    fs::write(
        &broken,
        "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    for path in [empty, broken, dir.path().join("missing.pem")] {
        let (stream, _daemon) = UnixStream::pair().unwrap();
        let egress = Egress::over(stream).await.unwrap();
        let error = https_client(egress, Some(&path)).err().unwrap();
        assert!(error.contains(path.to_str().unwrap()), "{error}");
    }
}

async fn refused(
    rules: &[&str],
    network: FakeNetwork,
    url: &str,
) -> (Failure, HttpsClient, ProxyHandle) {
    let (stream, proxy) = serve(rules, Limits::default(), &Arc::new(network));
    let client = client(stream, None).await;
    (get(&client, url).await.unwrap_err(), client, proxy)
}

#[tokio::test]
async fn a_refusal_keeps_its_reason() {
    let fake = || FakeNetwork::to(nowhere());
    let cases = [
        (
            fake().answering(&[PUBLIC]),
            "https://b.test/",
            Refusal::NotListed,
            true,
        ),
        (
            fake().answering(&["10.0.0.1"]),
            "https://a.test/",
            Refusal::Private,
            true,
        ),
        (
            fake().answering(&[PUBLIC]),
            "http://127.1/",
            Refusal::Malformed,
            true,
        ),
        (
            fake().answering(&[PUBLIC]),
            "https://a.test:0/",
            Refusal::Malformed,
            true,
        ),
        (fake(), "https://a.test/", Refusal::Unresolved, false),
        (
            fake().answering(&[PUBLIC]),
            "https://a.test/",
            Refusal::Unreachable,
            false,
        ),
    ];
    for (network, url, refusal, permanent) in cases {
        let (error, _client, _proxy) = refused(&["a.test"], network, url).await;
        let found = cause(&*error).unwrap_or_else(|| panic!("{}", chain(&*error)));
        assert_eq!(*found, EgressError::Refused(refusal), "{url}");
        assert_eq!(found.is_permanent(), permanent, "{refusal:?}");
        assert!(found.to_string().contains(refusal.label()), "{found}");
    }
}

#[tokio::test]
async fn too_many_tunnels_is_not_permanent() {
    let network = network(plain().await, nowhere());
    let limits = Limits {
        tunnels: 1,
        ..Limits::default()
    };
    let (stream, _proxy) = serve(&["a.test:80"], limits, &network);
    let client = client(stream, None).await;
    let held = client
        .get("http://a.test/endless".parse().unwrap())
        .await
        .unwrap();
    let error = get(&client, "http://a.test/").await.unwrap_err();
    let found = cause(&*error).unwrap();
    assert_eq!(*found, EgressError::Refused(Refusal::TooMany));
    assert!(!found.is_permanent());
    drop(held);
}

#[tokio::test]
async fn a_closed_proxy_is_unavailable() {
    let network = network(plain().await, nowhere());
    let (stream, proxy) = serve(&["a.test:80"], Limits::default(), &network);
    let client = client(stream, None).await;
    let mut held = client
        .get("http://a.test/endless".parse().unwrap())
        .await
        .unwrap();
    held.body_mut().frame().await.unwrap().unwrap();
    drop(proxy);
    let ended = timeout(PATIENCE, held.body_mut().frame()).await.unwrap();
    assert!(ended.unwrap().is_err());
    let error = get(&client, "http://a.test/").await.unwrap_err();
    let found = cause(&*error).unwrap_or_else(|| panic!("{}", chain(&*error)));
    assert_eq!(*found, EgressError::Closed);
    assert!(!found.is_permanent());
}

#[tokio::test]
async fn a_dropped_response_closes_its_tunnel() {
    let (log, _guard) = Capture::start();
    let network = network(plain().await, nowhere());
    let (stream, _proxy) = serve(&["a.test:80"], Limits::default(), &network);
    let client = client(stream, None).await;
    let mut response = client
        .get("http://a.test/endless".parse().unwrap())
        .await
        .unwrap();
    let first = response.body_mut().frame().await.unwrap().unwrap();
    assert_eq!(first.into_data().unwrap(), "first");
    assert!(log.lines().is_empty());
    drop(response);
    timeout(Duration::from_secs(1), log.wait_for("cancelled"))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_redirect_is_returned_and_not_followed() {
    let network = network(plain().await, nowhere());
    let (stream, _proxy) = serve(&["a.test:80"], Limits::default(), &network);
    let client = client(stream, None).await;
    let answer = get(&client, "http://a.test/elsewhere").await.unwrap();
    assert_eq!(answer, (302, String::new()));
}

fn hosts(count: usize) -> (Vec<String>, Vec<String>) {
    (0..count)
        .map(|index| {
            (
                format!("h{index}.test:80"),
                format!("http://h{index}.test/"),
            )
        })
        .unzip()
}

async fn client_with(
    tunnels: usize,
    rules: &[String],
) -> (HttpsClient, Arc<FakeNetwork>, ProxyHandle) {
    let server = plain().await;
    let network = network(server, server);
    let limits = Limits {
        tunnels,
        ..Limits::default()
    };
    let rules: Vec<&str> = rules.iter().map(String::as_str).collect();
    let (stream, proxy) = serve(&rules, limits, &network);
    (client(stream, None).await, network, proxy)
}

async fn all_at_once(client: &HttpsClient, urls: &[String]) {
    let mut requests = JoinSet::new();
    for url in urls {
        let (client, url) = (client.clone(), url.clone());
        requests.spawn(async move { get(&client, &url).await });
    }
    while let Some(finished) = requests.join_next().await {
        assert_eq!(finished.unwrap().unwrap().0, 200);
    }
    tokio::time::sleep(Duration::from_millis(10)).await;
}

#[tokio::test]
async fn an_idle_connection_makes_room_for_another_host() {
    let (rules, urls) = hosts(5);
    let (client, network, _proxy) = client_with(1, &rules).await;
    for url in &urls {
        assert_eq!(get(&client, url).await.unwrap().0, 200, "{url}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(network.dialed().len(), 5);
}

#[tokio::test]
async fn every_request_that_met_an_idle_connection_is_tried_again() {
    let (rules, urls) = hosts(8);
    let (client, _network, _proxy) = client_with(4, &rules).await;
    for _ in 0..2 {
        all_at_once(&client, &urls[..4]).await;
        all_at_once(&client, &urls[4..]).await;
    }
}

#[tokio::test]
async fn many_hosts_do_not_use_up_the_tunnels() {
    let (rules, urls) = hosts(9);
    let (client, _network, _proxy) = client_with(32, &rules).await;
    let four_each: Vec<String> = urls[..8].iter().cycle().take(32).cloned().collect();
    all_at_once(&client, &four_each).await;
    all_at_once(&client, &urls[8..]).await;
}

#[tokio::test]
async fn few_connections_stay_idle_and_not_for_long() {
    let (log, _guard) = Capture::start();
    let (rules, urls) = hosts(20);
    let (client, network, _proxy) = client_with(32, &rules).await;
    all_at_once(&client, &urls).await;
    let closed = |wanted: usize| {
        let log = &log;
        async move {
            while log.lines().len() < wanted {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    };
    timeout(PATIENCE, closed(12)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(log.lines().len(), 12);
    all_at_once(&client, &vec![urls[0].clone(); 8]).await;
    assert_eq!(network.dialed().len(), 28);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    timeout(PATIENCE, closed(28)).await.unwrap();
}

#[tokio::test]
async fn a_connection_is_reused_by_its_own_origin() {
    let rules = ["a.test:80", "a.test:8080", "b.test:80"].map(str::to_owned);
    let (client, network, _proxy) = client_with(32, &rules).await;
    for url in [
        "http://a.test/one",
        "http://A.test:80/two",
        "http://a.test./three",
        "http://b.test/four",
        "http://a.test:8080/five",
    ] {
        assert_eq!(get(&client, url).await.unwrap().0, 200);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(network.dialed().len(), 3);
}

#[tokio::test]
async fn a_connection_that_the_server_closed_is_replaced() {
    let (client, network, _proxy) = client_with(32, &["a.test:80".to_owned()]).await;
    for round in 1..=5 {
        let answer = get(&client, "http://a.test/once").await.unwrap();
        assert_eq!(answer, (200, "bye".to_owned()));
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(network.dialed().len(), round);
    }
}

#[tokio::test]
async fn the_server_knows_which_host_was_asked() {
    let rules = ["a.test:80", "a.test:8080", "[::1]:80"].map(str::to_owned);
    let (client, _network, _proxy) = client_with(32, &rules).await;
    for (url, host) in [
        ("http://a.test/host", "a.test"),
        ("http://a.test:80/host", "a.test"),
        ("http://a.test:8080/host", "a.test:8080"),
        ("http://user:secret@a.test/host", "a.test"),
        ("http://[::1]/host", "[::1]"),
    ] {
        assert_eq!(get(&client, url).await.unwrap(), (200, host.to_owned()));
    }
    let answer = get(&client, "http://a.test?q=1").await.unwrap();
    assert_eq!(answer, (200, "you asked for /?q=1".to_owned()));
}

fn daemon_without_a_log(root: mpsc::Sender<PathBuf>) -> Channel {
    let (driver, daemon) = Channel::pair().unwrap();
    for end in [&driver, &daemon] {
        end.set_nonblocking(true).unwrap();
    }
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        runtime.unwrap().block_on(async move {
            let authority = Authority::new();
            let network = network(plain().await, authority.serve().await);
            let _proxy = Proxy {
                node: "cloud".to_owned(),
                rules: ["a.test:80", "secure.test"]
                    .map(|rule| rule.parse().unwrap())
                    .to_vec(),
                limits: Limits::default(),
                dialer: Dialer::new(network),
                server: None,
                session: None,
            }
            .serve(UnixStream::from_std(daemon).unwrap());
            root.send(authority.root()).unwrap();
            tokio::time::sleep(2 * PATIENCE).await;
        });
    });
    driver
}

#[tokio::test]
async fn the_client_logs_nothing_while_it_works() {
    let (sent, root) = mpsc::channel();
    let stream = daemon_without_a_log(sent);
    let root = root.recv().unwrap();
    let (log, _guard) = Capture::start();
    tracing::trace!("the capture works");
    let client = client(UnixStream::from_std(stream).unwrap(), Some(&root)).await;
    let mut answers = Vec::new();
    for url in [
        "https://hunter2.evil.test/",
        "http://user:hunter2@a.test/hunter2?hunter2",
        "http://user:hunter2@a.test/hunter2?hunter2",
        "https://secure.test/hunter2",
        "https://secure.test/hunter2",
        "/hunter2-relative",
        "ftp://hunter2.test/",
    ] {
        answers.push(get(&client, url).await.is_ok());
    }
    assert_eq!(answers, [false, true, true, true, true, false, false]);
    let held = client
        .get("http://a.test/endless?hunter2".parse().unwrap())
        .await;
    drop((held, client));
    tokio::time::sleep(Duration::from_millis(20)).await;
    let text = log.text();
    assert!(text.contains("the capture works"));
    for leak in [
        "hunter2",
        "h2::codec",
        "h2::client",
        "send_data{",
        "send_headers",
    ] {
        assert!(!text.contains(leak), "{leak}: {text}");
    }
}
