mod support;

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use grusmi_egress::{BoxFuture, Dialer, HostNetwork, Limits, Network, Quotas};
use support::{FakeNetwork, PATIENCE, PUBLIC, serve_with};
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio::time::timeout;

const BRIEF: Duration = Duration::from_millis(20);

fn nowhere() -> SocketAddr {
    "127.0.0.1:9".parse().unwrap()
}

fn public() -> Vec<IpAddr> {
    vec![PUBLIC.parse().unwrap()]
}

fn ask(asked: &mut JoinSet<Vec<IpAddr>>, dialer: &Arc<Dialer>, node: &str, name: String) {
    let (dialer, node) = (Arc::clone(dialer), node.to_owned());
    asked.spawn(async move { dialer.resolve(&node, &name).await });
}

#[tokio::test]
async fn a_name_has_one_lookup_in_flight() {
    let network = Arc::new(
        FakeNetwork::to(nowhere())
            .answering(&[PUBLIC])
            .holding("a."),
    );
    let dialer = Dialer::new(network.clone());
    let mut asked = JoinSet::new();
    for node in ["one", "two", "three"] {
        for _ in 0..10 {
            ask(&mut asked, &dialer, node, "a.test".to_owned());
        }
    }
    tokio::time::sleep(BRIEF).await;
    assert_eq!(network.queries(), ["a.test"]);
    network.release("a.");
    while let Some(answer) = asked.join_next().await {
        assert_eq!(answer.unwrap(), public());
    }
    assert_eq!(network.queries(), ["a.test"]);
    dialer.resolve("one", "a.test").await;
    assert_eq!(network.queries(), ["a.test", "a.test"]);
}

#[tokio::test]
async fn a_node_cannot_use_up_the_lookups_of_the_others() {
    let network = Arc::new(
        FakeNetwork::to(nowhere())
            .answering(&[PUBLIC])
            .holding("slow"),
    );
    let dialer = Dialer::new(network.clone());
    let mut asked = JoinSet::new();
    for index in 0..100 {
        ask(&mut asked, &dialer, "noisy", format!("slow{index}.test"));
    }
    tokio::time::sleep(BRIEF).await;
    assert_eq!(network.queries().len(), 4);
    let answer = timeout(PATIENCE, dialer.resolve("quiet", "a.test")).await;
    assert_eq!(answer.unwrap(), public());
    assert_eq!(network.queries().len(), 5);
}

#[tokio::test]
async fn a_full_node_can_share_a_lookup_of_another() {
    let network = Arc::new(FakeNetwork::to(nowhere()).answering(&[PUBLIC]).holding(""));
    let dialer = Dialer::new(network.clone());
    let mut full = JoinSet::new();
    for index in 0..4 {
        ask(&mut full, &dialer, "full", format!("slow{index}.test"));
    }
    let mut asked = JoinSet::new();
    ask(&mut asked, &dialer, "other", "a.test".to_owned());
    tokio::time::sleep(BRIEF).await;
    ask(&mut asked, &dialer, "full", "a.test".to_owned());
    tokio::time::sleep(BRIEF).await;
    network.release("a.");
    for _ in 0..2 {
        let answer = timeout(PATIENCE, asked.join_next()).await.unwrap();
        assert_eq!(answer.unwrap().unwrap(), public());
    }
    assert_eq!(network.queries().len(), 5);
}

#[tokio::test]
async fn two_that_waited_for_a_place_share_one_lookup() {
    let network = Arc::new(FakeNetwork::to(nowhere()).answering(&[PUBLIC]).holding(""));
    let dialer = Dialer::new(network.clone());
    let mut asked = JoinSet::new();
    for index in 0..4 {
        ask(&mut asked, &dialer, "one", format!("slow{index}.test"));
    }
    for _ in 0..3 {
        ask(&mut asked, &dialer, "one", "a.test".to_owned());
    }
    tokio::time::sleep(BRIEF).await;
    assert_eq!(network.queries().len(), 4);
    network.release("slow");
    tokio::time::sleep(BRIEF).await;
    assert_eq!(network.queries()[4..], ["a.test"]);
}

#[tokio::test]
async fn the_daemon_has_a_limit_over_all_its_nodes() {
    let network = Arc::new(
        FakeNetwork::to(nowhere())
            .answering(&[PUBLIC])
            .holding("slow"),
    );
    let quotas = Quotas {
        lookups: 6,
        ..Quotas::default()
    };
    let dialer = Dialer::with(network.clone(), quotas);
    let mut asked = JoinSet::new();
    for node in ["one", "two", "three"] {
        for index in 0..4 {
            ask(
                &mut asked,
                &dialer,
                node,
                format!("slow-{node}-{index}.test"),
            );
        }
    }
    tokio::time::sleep(BRIEF).await;
    assert_eq!(network.queries().len(), 6);
    network.release("slow");
    while let Some(answer) = asked.join_next().await {
        assert_eq!(answer.unwrap(), public());
    }
    assert_eq!(network.queries().len(), 12);
}

#[tokio::test]
async fn whoever_stops_waiting_for_a_place_asks_nothing() {
    let network = Arc::new(
        FakeNetwork::to(nowhere())
            .answering(&[PUBLIC])
            .holding("slow"),
    );
    let dialer = Dialer::new(network.clone());
    let mut asked = JoinSet::new();
    for index in 0..10 {
        ask(&mut asked, &dialer, "noisy", format!("slow{index}.test"));
    }
    tokio::time::sleep(BRIEF).await;
    asked.shutdown().await;
    network.release("slow");
    tokio::time::sleep(BRIEF).await;
    assert_eq!(network.queries().len(), 4);
    assert_eq!(dialer.resolve("noisy", "a.test").await, public());
}

#[tokio::test]
async fn a_restarted_driver_keeps_the_places_it_took() {
    let network = Arc::new(
        FakeNetwork::to(nowhere())
            .answering(&[PUBLIC])
            .holding("slow"),
    );
    let dialer = Dialer::new(network.clone());
    let names = [
        "slow1.test",
        "slow2.test",
        "slow3.test",
        "slow4.test",
        "slow5.test",
    ];
    for _ in 0..3 {
        let (stream, proxy) = serve_with(&names, Limits::default(), &dialer);
        let (sender, connection) = h2::client::handshake(stream).await.unwrap();
        tokio::spawn(connection);
        let mut sender = sender.ready().await.unwrap();
        let mut opened = Vec::new();
        for name in names {
            let request = http::Request::connect(format!("{name}:443"))
                .body(())
                .unwrap();
            opened.push(sender.send_request(request, false).unwrap());
            sender = sender.ready().await.unwrap();
        }
        tokio::time::sleep(BRIEF).await;
        drop(proxy);
    }
    assert_eq!(network.queries().len(), 4);
}

struct Panicking;

impl Network for Panicking {
    fn resolve<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
        Box::pin(async { panic!("the lookup broke") })
    }

    fn connect(&self, _address: SocketAddr) -> BoxFuture<'_, io::Result<TcpStream>> {
        Box::pin(async { Err(io::ErrorKind::ConnectionRefused.into()) })
    }
}

#[tokio::test]
async fn a_lookup_that_breaks_gives_its_place_back() {
    let dialer = Dialer::new(Arc::new(Panicking));
    for _ in 0..10 {
        let answer = timeout(PATIENCE, dialer.resolve("one", "a.test")).await;
        assert!(answer.unwrap().is_empty());
    }
}

#[tokio::test]
async fn the_host_answers_an_address_without_asking_anyone() {
    let dialer = Dialer::new(Arc::new(HostNetwork));
    let answer = dialer.resolve("one", "127.0.0.1").await;
    assert_eq!(answer, ["127.0.0.1".parse::<IpAddr>().unwrap()]);
}
