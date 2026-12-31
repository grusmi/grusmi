mod support;

use std::fs::{self, File};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use grusmi_abi::device::Manifest;
use grusmi_abi::{FenceKind, Isolation};
use grusmi_driver::{LaunchRequest, Launcher, RemoteCore, connect, contract, serve_core};
use grusmi_driver_llm::Provider as _;
use grusmi_driver_openai::{OpenAi, Provider as Model};
use grusmi_egress::{Dialer, HostNetwork, Proxy};
use grusmi_hal::{CoreDriver, CoreEvent, Driver};
use grusmi_testkit::{Target, require, static_binary};
use sha2::{Digest, Sha256};
use support::{PATIENCE, Provider, configured, end_events, secret, settings, text_event};
use tempfile::TempDir;
use tokio::net::UnixStream;
use tokio::time::timeout;
use tokio_stream::StreamExt;

async fn remote(driver: Arc<OpenAi>) -> RemoteCore {
    let (server, client) = UnixStream::pair().unwrap();
    tokio::spawn(serve_core(driver, server));
    RemoteCore::open(connect(client).await.unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_driver_passes_the_contract_over_its_channel() {
    let provider = Provider::streaming().await;
    provider.say(&text_event("one "));
    provider.say(&text_event("two"));
    provider.say(&end_events());
    let (driver, _proxy) = configured(provider.address).await;
    let core = remote(driver).await;
    contract::check_core(&core, || provider.was_closed()).await;
}

#[test]
fn the_printed_package_matches_describe() {
    let output = Command::new(env!("CARGO_BIN_EXE_openai"))
        .arg("--manifest")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let printed: Manifest = toml::from_str(&text).unwrap();
    assert_eq!(printed.digest(), Model::manifest().digest());
    assert_eq!(printed.flags, ["images"]);
    let table: toml::Table = toml::from_str(&text).unwrap();
    assert_eq!(table["binary"].as_str(), Some("openai"));
}

#[test]
fn an_unknown_argument_or_a_missing_socket_is_an_error() {
    for (arguments, wanted) in [
        (vec!["--manifset"], "--manifest"),
        (vec![], "descriptor 1 is not the egress socket"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_openai"))
            .args(arguments)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(text.contains(wanted), "{text}");
    }
}

fn digest(path: &Path) -> String {
    let bytes = Sha256::digest(fs::read(path).unwrap());
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[tokio::test]
async fn the_static_driver_answers_inside_the_sandbox() {
    let binary = static_binary("grusmi-driver-openai", Target::Bin("openai"));
    let launcher = static_binary("grusmi-launcher", Target::Bin("grusmi-launcher"));
    let provider = Provider::streaming().await;
    provider.say(&text_event("hello"));
    provider.say(&end_events());
    for kind in [FenceKind::Landlock, FenceKind::MountNamespace] {
        if !require(kind) {
            continue;
        }
        let state = TempDir::new().unwrap();
        let launcher = Launcher::new(launcher.clone(), state.path().join("empty")).with_only(kind);
        let mut process = launcher
            .launch(LaunchRequest {
                name: "grusmi-driver:cloud".to_owned(),
                binary: File::open(&binary).unwrap(),
                sha256: digest(&binary),
                paths: Vec::new(),
                isolation: Isolation::Full,
                egress: true,
            })
            .await
            .unwrap();
        let rules = vec![provider.address.to_string().parse().unwrap()];
        let dialer = Dialer::new(Arc::new(HostNetwork));
        let _proxy = Proxy::new("cloud".to_owned(), rules, PATIENCE, dialer)
            .serve(process.egress.take().unwrap());
        let channel = std::mem::replace(&mut process.channel, UnixStream::pair().unwrap().0);
        let environment = format!("/proc/{}/environ", process.pid());
        let core = RemoteCore::open(connect(channel).await.unwrap())
            .await
            .unwrap();
        assert_eq!(core.describe(), Model::manifest());
        assert!(fs::metadata(&environment).is_ok());
        assert!(fs::read(&environment).is_err(), "{kind:?}");
        let url = format!("http://{}/v1", provider.address);
        core.configure(&settings(&url), &secret("hunter2"))
            .await
            .unwrap();
        assert!(core.probe().await, "{kind:?}");
        let mut stream = core.generate(support::request());
        let first = timeout(PATIENCE, stream.next()).await;
        assert_eq!(
            first.unwrap(),
            Some(Ok(CoreEvent::Text("hello".to_owned())))
        );
    }
}
