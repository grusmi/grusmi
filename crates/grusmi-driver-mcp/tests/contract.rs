mod support;

use std::process::Command;

use grusmi_abi::device::Manifest;
use grusmi_driver::{RemoteDevice, connect, contract, serve_device};
use grusmi_driver_mcp::mcp_manifest;
use grusmi_hal::Driver;
use support::Desk;
use support::server::Server;
use tokio::net::UnixStream;

#[tokio::test]
async fn the_driver_passes_the_contract_over_its_channel() {
    let server = Server::open().await;
    let desk = Desk::open(&server).await;
    let (inside, outside) = UnixStream::pair().unwrap();
    tokio::spawn(serve_device(desk.mcp.clone(), inside));
    let device = RemoteDevice::open(connect(outside).await.unwrap())
        .await
        .unwrap();
    contract::check_device(&device).await;
    assert_eq!(device.describe(), mcp_manifest());
}

#[test]
fn the_printed_package_matches_describe() {
    let output = Command::new(env!("CARGO_BIN_EXE_mcp"))
        .arg("--manifest")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let printed: Manifest = toml::from_str(&text).unwrap();
    assert_eq!(printed.digest(), mcp_manifest().digest());
}
