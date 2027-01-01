use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use grusmi_cli::Door;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

const SHORT: Duration = Duration::from_millis(300);

async fn visit(address: SocketAddr, text: &str) -> String {
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(text.as_bytes()).await.unwrap();
    let mut answer = String::new();
    let _ = stream.read_to_string(&mut answer).await;
    answer
}

fn get(target: &str) -> String {
    format!("GET {target} HTTP/1.1\r\nHost: localhost\r\n\r\n")
}

#[tokio::test]
async fn only_the_answer_with_the_right_state_is_taken() {
    let door = Door::open(&[0]).await.unwrap();
    let here = SocketAddr::from((Ipv4Addr::LOCALHOST, door.port()));
    let mut doorman = door.wait_for("right");
    let strays = [
        get("/"),
        get("/callback"),
        get("/callback?code=c&state=wrong"),
        get("/callback?state=right"),
        get("/other?code=c&state=right"),
        get("/callback?code=c&state=right&state=right"),
        "POST /callback?code=c&state=right HTTP/1.1\r\n\r\n".to_owned(),
    ];
    for stray in strays {
        let answer = visit(here, &stray).await;
        assert!(answer.starts_with("HTTP/1.1 404 "), "{stray}: {answer}");
    }
    assert!(timeout(SHORT, doorman.answer()).await.is_err());
    let endless = format!("GET /callback?code={} HTTP/1.1\r\n", "c".repeat(20_000));
    assert_eq!(visit(here, &endless).await, "");
    let _silent = TcpStream::connect(here).await.unwrap();
    let answer = visit(here, &get("/callback?code=c%20d&state=right&iss=x")).await;
    assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    let taken = timeout(SHORT, doorman.answer()).await.unwrap();
    assert_eq!(taken.as_deref(), Some("code=c%20d&state=right&iss=x"));
}

#[tokio::test]
async fn the_page_brings_nothing_from_outside_and_repeats_nothing() {
    let door = Door::open(&[0]).await.unwrap();
    let here = SocketAddr::from((Ipv4Addr::LOCALHOST, door.port()));
    let _doorman = door.wait_for("right");
    for target in [
        "/callback?code=<script>&state=right",
        "/callback?error=<script>&state=wrong",
    ] {
        let answer = visit(here, &get(target)).await;
        for header in [
            "Cache-Control: no-store",
            "Content-Security-Policy: default-src 'none'",
            "Referrer-Policy: no-referrer",
        ] {
            assert!(answer.contains(header), "{answer}");
        }
        for word in ["script", "http:", "https:", "src=", "href"] {
            assert!(!answer.contains(word), "{word}: {answer}");
        }
    }
}

#[tokio::test]
async fn it_listens_only_in_this_machine_and_closes_with_the_wait() {
    let door = Door::open(&[0]).await.unwrap();
    let port = door.port();
    let six = TcpStream::connect((Ipv6Addr::LOCALHOST, port)).await;
    let has_six = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.is_ok();
    assert_eq!(six.is_ok(), has_six);
    let other = SocketAddr::from(([127, 0, 0, 2], port));
    assert!(TcpStream::connect(other).await.is_err());
    drop(door.wait_for("right"));
    tokio::time::sleep(SHORT).await;
    let here = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    assert!(TcpStream::connect(here).await.is_err());
}

#[tokio::test]
async fn a_port_in_use_is_left_for_the_next_one() {
    let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let busy = taken.local_addr().unwrap().port();
    assert!(Door::open(&[busy]).await.is_none());
    let door = Door::open(&[busy, 0]).await.unwrap();
    assert_ne!(door.port(), busy);
    if let Ok(taken) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await {
        let busy = taken.local_addr().unwrap().port();
        assert!(Door::open(&[busy]).await.is_none());
    }
}
