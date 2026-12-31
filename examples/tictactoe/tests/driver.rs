use std::fs::{self, File};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use grusmi_abi::device::Manifest;
use grusmi_abi::{Confidentiality, FenceKind, Isolation, Step};
use grusmi_driver::{LaunchRequest, Launcher, RemoteDevice, connect, contract, serve_device};
use grusmi_hal::{DeviceCall, DeviceDriver, Driver, DriverError};
use grusmi_lang::{Phrases, compile};
use grusmi_testkit::{Target, require, static_binary};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tictactoe::{Game, game_manifest};
use tokio::net::UnixStream;

async fn invoke(
    device: &dyn DeviceDriver,
    op: &str,
    arguments: Value,
) -> Result<String, DriverError> {
    let call = DeviceCall {
        op: op.to_owned(),
        arguments,
        idempotency_key: None,
        confidentiality: Confidentiality::Public,
        scope: Vec::new(),
        resolved: None,
    };
    device.call(&call).await
}

fn refused(reason: &str) -> Result<String, DriverError> {
    Err(DriverError::Permanent {
        reason: reason.to_owned(),
    })
}

fn digest(path: &Path) -> String {
    let bytes = Sha256::digest(fs::read(path).unwrap());
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[tokio::test]
async fn the_driver_passes_the_contract_over_its_channel() {
    let (server, client) = UnixStream::pair().unwrap();
    tokio::spawn(serve_device(Arc::new(Game::default()), server));
    let device = RemoteDevice::open(connect(client).await.unwrap())
        .await
        .unwrap();
    contract::check_device(&device).await;
    assert_eq!(device.describe(), game_manifest());
}

#[test]
fn the_manifest_is_valid_and_only_playing_needs_a_mode() {
    let manifest = game_manifest();
    assert_eq!(manifest.check(), Ok(()));
    let ops: Vec<(&str, &str, Option<&str>)> = manifest
        .ops
        .iter()
        .map(|op| (op.name.as_str(), op.class.label(), op.mode.as_deref()))
        .collect();
    assert_eq!(
        ops,
        [
            ("game.look", "observe", None),
            ("game.place", "change", Some("play")),
            ("game.start", "change", None),
        ]
    );
}

#[test]
fn the_printed_package_matches_describe() {
    let output = Command::new(env!("CARGO_BIN_EXE_tictactoe"))
        .arg("--manifest")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let printed: Manifest = toml::from_str(&text).unwrap();
    assert_eq!(printed, game_manifest());
    let table: toml::Table = toml::from_str(&text).unwrap();
    assert_eq!(table["binary"].as_str(), Some("tictactoe"));
}

#[test]
fn another_argument_is_an_error() {
    let output = Command::new(env!("CARGO_BIN_EXE_tictactoe"))
        .arg("--play")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "tictactoe: the only argument is --manifest\n"
    );
}

#[tokio::test]
async fn a_cell_can_come_as_a_number_and_not_as_anything_else() {
    let game = Game::default();
    let placed = invoke(&game, "game.place", json!({ "cell": 1 })).await;
    assert!(
        placed
            .unwrap()
            .starts_with("You placed X in 1. The rival placed O in 5.\n")
    );
    for arguments in [json!({}), json!({ "cell": [2] }), json!({ "_raw": "{" })] {
        assert_eq!(
            invoke(&game, "game.place", arguments).await,
            refused("write the number of a free cell in `cell`, from 1 to 9")
        );
    }
}

#[tokio::test]
async fn a_whole_game_is_played_inside_the_sandbox() {
    let binary = static_binary("tictactoe", Target::Bin("tictactoe"));
    let launcher = static_binary("grusmi-launcher", Target::Bin("grusmi-launcher"));
    for kind in [FenceKind::Landlock, FenceKind::MountNamespace] {
        if !require(kind) {
            continue;
        }
        let state = TempDir::new().unwrap();
        let launcher = Launcher::new(launcher.clone(), state.path().join("empty")).with_only(kind);
        let mut process = launcher
            .launch(LaunchRequest {
                name: "grusmi-driver:game".to_owned(),
                binary: File::open(&binary).unwrap(),
                sha256: digest(&binary),
                paths: Vec::new(),
                isolation: Isolation::Full,
                egress: true,
            })
            .await
            .unwrap();
        let channel = std::mem::replace(&mut process.channel, UnixStream::pair().unwrap().0);
        let device = RemoteDevice::open(connect(channel).await.unwrap())
            .await
            .unwrap();
        let empty = invoke(&device, "game.look", json!({})).await.unwrap();
        for cell in ["1", "2"] {
            let placed = invoke(&device, "game.place", json!({ "cell": cell })).await;
            assert!(placed.is_ok(), "{kind:?}: {placed:?}");
        }
        assert_eq!(
            invoke(&device, "game.place", json!({ "cell": "5" })).await,
            refused("cell 5 is taken; the free cells are 4, 6, 7, 8, 9"),
            "{kind:?}"
        );
        let last = invoke(&device, "game.place", json!({ "cell": "4" })).await;
        let last = last.unwrap();
        assert!(last.ends_with("The game is over: you lost."), "{last}");
        let seen = invoke(&device, "game.look", json!({})).await.unwrap();
        assert!(last.ends_with(&seen), "{seen}");
        assert_eq!(
            invoke(&device, "game.start", json!({})).await,
            Ok(empty.clone())
        );
        assert_eq!(invoke(&device, "game.look", json!({})).await, Ok(empty));
    }
}

#[test]
fn the_program_compiles_and_its_agent_can_only_look_and_play() {
    let source = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tictactoe.grus"));
    let phrases = Phrases::new(&game_manifest().ops).unwrap();
    let executable = compile(&source.unwrap(), &phrases).unwrap();
    assert_eq!(
        executable.can_text(),
        ["game.look", "game.place", "game.start", "sys_tell"]
    );
    let Step::Agent { can, .. } = &executable.body[1] else {
        panic!("the second step is not an agent")
    };
    let can: Vec<String> = can.iter().map(ToString::to_string).collect();
    assert_eq!(can, ["game.look", "game.place"]);
}
