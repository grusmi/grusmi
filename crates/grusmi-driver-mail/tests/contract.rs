mod support;

use std::fs::{self, File};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::device::Manifest;
use grusmi_abi::{FenceKind, Isolation};
use grusmi_driver::{LaunchRequest, Launcher, RemoteDevice, connect, contract, serve_device};
use grusmi_driver_mail::mail_manifest;
use grusmi_egress::{Dialer, HostNetwork, Proxy};
use grusmi_hal::{DeviceDriver, Driver};
use grusmi_testkit::{Target, require, static_binary};
use sha2::{Digest, Sha256};
use support::postbox::{Moment, Postbox, Reply};
use support::{Desk, PASSWORD, TEAM, letter, password, reason, settings};
use tempfile::TempDir;
use tokio::net::UnixStream;

async fn over_its_channel(desk: &Desk) -> RemoteDevice {
    let (server, client) = UnixStream::pair().unwrap();
    tokio::spawn(serve_device(desk.mail.clone(), server));
    RemoteDevice::open(connect(client).await.unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_driver_passes_the_contract_over_its_channel() {
    let desk = Desk::open(&Postbox::open().await).await;
    let device = over_its_channel(&desk).await;
    contract::check_device(&device).await;
    assert_eq!(device.describe(), mail_manifest());
}

#[tokio::test]
async fn an_error_that_crosses_the_channel_has_neither_the_secret_nor_the_message() {
    let echo = format!("550 {PASSWORD} the numbers\r\n");
    let postbox = Postbox::answering(Moment::Message, Reply::text(&echo)).await;
    let desk = Desk::open(&postbox).await;
    let device = over_its_channel(&desk).await;
    let error = reason(device.call(&letter("the numbers", "Rain")).await);
    assert_eq!(
        error,
        "nothing was sent: the server refused the message (550)"
    );
}

#[test]
fn the_printed_package_matches_describe() {
    let output = Command::new(env!("CARGO_BIN_EXE_mail"))
        .arg("--manifest")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let printed: Manifest = toml::from_str(&text).unwrap();
    assert_eq!(printed.digest(), mail_manifest().digest());
    let table: toml::Table = toml::from_str(&text).unwrap();
    assert_eq!(table["binary"].as_str(), Some("mail"));
}

fn digest(path: &Path) -> String {
    let bytes = Sha256::digest(fs::read(path).unwrap());
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[tokio::test]
async fn the_static_driver_sends_inside_the_sandbox() {
    let binary = static_binary("grusmi-driver-mail", Target::Bin("mail"));
    let launcher = static_binary("grusmi-launcher", Target::Bin("grusmi-launcher"));
    for kind in [FenceKind::Landlock, FenceKind::MountNamespace] {
        if !require(kind) {
            continue;
        }
        let postbox = Postbox::open().await;
        let server = postbox.address.to_string();
        let state = TempDir::new().unwrap();
        let launcher = Launcher::new(launcher.clone(), state.path().join("empty")).with_only(kind);
        let mut process = launcher
            .launch(LaunchRequest {
                name: "grusmi-driver:mail".to_owned(),
                binary: File::open(&binary).unwrap(),
                sha256: digest(&binary),
                paths: vec![postbox.root().into()],
                isolation: Isolation::Full,
                egress: true,
            })
            .await
            .unwrap();
        let rules = vec![server.parse().unwrap()];
        let dialer = Dialer::new(Arc::new(HostNetwork));
        let _proxy = Proxy::new("mail".to_owned(), rules, Duration::from_secs(5), dialer)
            .serve(process.egress.take().unwrap());
        let channel = std::mem::replace(&mut process.channel, UnixStream::pair().unwrap().0);
        let device = RemoteDevice::open(connect(channel).await.unwrap())
            .await
            .unwrap();
        let changes = settings(&[("server", &server), ("ca_file", &postbox.root())]);
        device.configure(&changes, &password()).await.unwrap();
        assert_eq!(
            device.call(&letter("It rains.", "Rain")).await,
            Ok(format!("sent 9 bytes to {TEAM}")),
            "{kind:?}"
        );
        assert!(postbox.only().data.contains("It rains."), "{kind:?}");
    }
}
