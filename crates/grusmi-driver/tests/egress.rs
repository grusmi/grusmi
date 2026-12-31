#[path = "../../grusmi-egress/tests/support/mod.rs"]
mod support;

use std::fs::{self, File};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::{FenceKind, Isolation};
use grusmi_driver::{DriverProcess, LaunchRequest, Launcher};
use grusmi_egress::{Dialer, HostNetwork, Proxy, ProxyHandle};
use grusmi_testkit::{Target, require, static_binary};
use sha2::{Digest, Sha256};
use support::Capture;
use support::web::{Authority, large, plain};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::time::timeout;

const PATIENCE: Duration = Duration::from_secs(20);
const DEADLINE: Duration = Duration::from_secs(60);

struct Confined {
    process: DriverProcess,
    _proxy: ProxyHandle,
    _launcher: Launcher,
    _state: TempDir,
}

fn fetch() -> PathBuf {
    static_binary("grusmi-egress", Target::Example("fetch"))
}

fn digest(path: &Path) -> String {
    Sha256::digest(fs::read(path).unwrap())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn fences() -> impl Iterator<Item = FenceKind> {
    [FenceKind::Landlock, FenceKind::MountNamespace]
        .into_iter()
        .filter(|kind| require(*kind))
}

impl Confined {
    async fn start(kind: FenceKind, listed: &[SocketAddr], paths: Vec<PathBuf>) -> Confined {
        let state = TempDir::new().unwrap();
        let program = static_binary("grusmi-launcher", Target::Bin("grusmi-launcher"));
        let launcher = Launcher::new(program, state.path().join("empty")).with_only(kind);
        let binary = fetch();
        let mut process = launcher
            .launch(LaunchRequest {
                name: "acme.fetch".to_owned(),
                binary: File::open(&binary).unwrap(),
                sha256: digest(&binary),
                paths,
                isolation: Isolation::Full,
                egress: true,
            })
            .await
            .unwrap();
        let rules = listed
            .iter()
            .map(|address| address.to_string().parse().unwrap())
            .collect();
        let proxy = Proxy::new(
            "cloud".to_owned(),
            rules,
            DEADLINE,
            Dialer::new(Arc::new(HostNetwork)),
        );
        let egress = process.egress.take().unwrap();
        Confined {
            process,
            _proxy: proxy.serve(egress),
            _launcher: launcher,
            _state: state,
        }
    }

    async fn ask(&mut self, line: &str) -> String {
        let asked = async {
            self.process
                .channel
                .write_all(format!("{line}\n").as_bytes())
                .await
                .unwrap();
            let mut answer = String::new();
            BufReader::new(&mut self.process.channel)
                .read_line(&mut answer)
                .await
                .unwrap();
            answer.trim_end().to_owned()
        };
        timeout(PATIENCE, asked).await.unwrap()
    }
}

#[tokio::test]
async fn a_confined_driver_fetches_through_the_proxy() {
    let (log, _guard) = Capture::start();
    let authority = Authority::new();
    let root = authority.root();
    let (plain, tls) = (plain().await, authority.serve().await);
    for kind in fences() {
        let logged_before = log.lines().len();
        let folder = root.parent().unwrap().to_owned();
        let mut driver = Confined::start(kind, &[plain, tls], vec![folder]).await;
        let trusted = driver.ask(&format!("roots {}", root.display())).await;
        assert_eq!(trusted, "trusted", "{kind:?}");
        for scheme in [format!("http://{plain}"), format!("https://{tls}")] {
            let answer = driver.ask(&format!("{scheme}/large")).await;
            assert_eq!(answer, format!("200 {}", large().len()), "{kind:?}");
        }
        drop(driver);
        let logged = async {
            while log.lines().len() < logged_before + 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        timeout(PATIENCE, logged).await.unwrap();
    }
    for line in log.lines() {
        assert!(line.contains("node=\"cloud\" host=127.0.0.1"), "{line}");
    }
}

#[tokio::test]
async fn a_confined_driver_has_no_other_way_out() {
    let (listed, other) = (plain().await, plain().await);
    for kind in fences() {
        let mut driver = Confined::start(kind, &[listed], Vec::new()).await;
        for address in [listed, other] {
            let answer = driver.ask(&format!("direct {address}")).await;
            assert_eq!(
                answer, "error: Function not implemented (os error 38)",
                "{kind:?}"
            );
        }
        let answer = driver.ask(&format!("http://{other}/")).await;
        assert_eq!(
            answer, "error: the egress proxy refused the connection: not listed",
            "{kind:?}"
        );
        let answer = driver.ask(&format!("http://{listed}/")).await;
        assert!(answer.starts_with("200 "), "{kind:?}: {answer}");
    }
}

#[tokio::test]
async fn a_library_that_prints_does_not_break_the_channel() {
    let listed = plain().await;
    for kind in fences() {
        let mut driver = Confined::start(kind, &[listed], Vec::new()).await;
        for _ in 0..2 {
            let answer = driver.ask(&format!("http://{listed}/hello")).await;
            assert_eq!(answer, "200 20", "{kind:?}");
        }
        let mut lines = BufReader::new(&mut driver.process.log).lines();
        for _ in 0..2 {
            let line = timeout(PATIENCE, lines.next_line()).await.unwrap().unwrap();
            assert_eq!(line.as_deref(), Some("a library prints 20 bytes"));
        }
    }
}

#[test]
fn a_driver_without_an_egress_socket_says_so() {
    let output = Command::new(fetch())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(
        text.contains("descriptor 1 is not the egress socket"),
        "{text}"
    );
}
