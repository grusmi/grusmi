mod support;

use std::fs::{self, File};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::device::Manifest;
use grusmi_abi::{FenceKind, Isolation};
use grusmi_devices::http_manifest;
use grusmi_driver::{LaunchRequest, Launcher, RemoteDevice, connect, contract, serve_device};
use grusmi_egress::{Dialer, HostNetwork, Proxy};
use grusmi_hal::Driver;
use grusmi_testkit::{Target, require, static_binary};
use serde_json::json;
use sha2::{Digest, Sha256};
use support::egress::web::plain;
use support::{Invoke, driver, secrets, settings};
use tempfile::TempDir;
use tokio::net::UnixStream;

#[tokio::test]
async fn the_driver_passes_the_contract_over_its_channel() {
    let (http, _proxy) = driver(&["a.test"]).await;
    let (server, client) = UnixStream::pair().unwrap();
    tokio::spawn(serve_device(http, server));
    let device = RemoteDevice::open(connect(client).await.unwrap())
        .await
        .unwrap();
    contract::check_device(&device).await;
    assert_eq!(device.describe(), http_manifest());
}

#[test]
fn the_printed_package_matches_describe() {
    let output = Command::new(env!("CARGO_BIN_EXE_http"))
        .arg("--manifest")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let printed: Manifest = toml::from_str(&text).unwrap();
    assert_eq!(printed.digest(), http_manifest().digest());
    let table: toml::Table = toml::from_str(&text).unwrap();
    assert_eq!(table["binary"].as_str(), Some("http"));
}

fn digest(path: &Path) -> String {
    let bytes = Sha256::digest(fs::read(path).unwrap());
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[tokio::test]
async fn the_static_driver_fetches_inside_the_sandbox() {
    let binary = static_binary("grusmi-driver-http", Target::Bin("http"));
    let launcher = static_binary("grusmi-launcher", Target::Bin("grusmi-launcher"));
    let server = plain().await;
    for kind in [FenceKind::Landlock, FenceKind::MountNamespace] {
        if !require(kind) {
            continue;
        }
        let state = TempDir::new().unwrap();
        let launcher = Launcher::new(launcher.clone(), state.path().join("empty")).with_only(kind);
        let mut process = launcher
            .launch(LaunchRequest {
                name: "grusmi-driver:web".to_owned(),
                binary: File::open(&binary).unwrap(),
                sha256: digest(&binary),
                paths: Vec::new(),
                isolation: Isolation::Full,
                egress: true,
            })
            .await
            .unwrap();
        let rules = vec![server.to_string().parse().unwrap()];
        let dialer = Dialer::new(Arc::new(HostNetwork));
        let _proxy = Proxy::new("web".to_owned(), rules, Duration::from_secs(5), dialer)
            .serve(process.egress.take().unwrap());
        let channel = std::mem::replace(&mut process.channel, UnixStream::pair().unwrap().0);
        let device = RemoteDevice::open(connect(channel).await.unwrap())
            .await
            .unwrap();
        let hosts = settings(&[("hosts", &server.to_string())]);
        device.configure(&hosts, &secrets()).await.unwrap();
        let url = json!({ "url": format!("http://{server}/page") });
        assert_eq!(
            device.invoke("http.get", &url).await,
            Ok("you asked for /page".to_owned()),
            "{kind:?}"
        );
    }
}
