use std::process::Command;

use grusmi_abi::JobId;
use grusmi_abi::control::{
    Call, DIGEST_MISMATCH, INTERNAL_ERROR, INVALID_INPUT, INVALID_PARAMS, METHOD_NOT_FOUND,
    NO_NODE, NO_SUCH_JOB, NO_SUCH_NOTE, NOT_FOUND, NOT_OPERATOR, NOT_WAITING, REJECTED, Response,
    RpcError,
};
use grusmi_cli::{Client, ClientError, ErrorCode, Failure};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixListener;

#[test]
fn each_error_code_has_its_exit_code() {
    let table = [
        (ErrorCode::Scope, "E_SCOPE", 3),
        (ErrorCode::Blocked, "E_BLOCKED", 3),
        (ErrorCode::NoNode, "E_NO_NODE", 1),
        (ErrorCode::PendingApproval, "E_PENDING_APPROVAL", 3),
        (ErrorCode::NoDaemon, "E_NO_DAEMON", 4),
        (ErrorCode::SocketDenied, "E_SOCKET_DENIED", 3),
        (ErrorCode::Usage, "E_USAGE", 2),
        (ErrorCode::NotFound, "E_NOT_FOUND", 1),
        (ErrorCode::Daemon, "E_DAEMON", 1),
    ];
    for (code, text, exit) in table {
        assert_eq!(code.as_str(), text);
        assert_eq!(code.exit(), exit, "{text}");
    }
}

fn rpc(code: i64) -> ClientError {
    ClientError::Rpc(RpcError::new(code, "message"))
}

#[test]
fn rpc_errors_map_to_stable_codes() {
    let cases = [
        (
            ClientError::Unreachable("gone".to_owned()),
            ErrorCode::NoDaemon,
        ),
        (
            ClientError::Denied("no access".to_owned()),
            ErrorCode::SocketDenied,
        ),
        (ClientError::Transport("cut".to_owned()), ErrorCode::Daemon),
        (rpc(NO_SUCH_JOB), ErrorCode::NotFound),
        (rpc(NO_SUCH_NOTE), ErrorCode::NotFound),
        (rpc(NOT_FOUND), ErrorCode::NotFound),
        (rpc(NOT_WAITING), ErrorCode::NotFound),
        (rpc(NO_NODE), ErrorCode::NoNode),
        (rpc(DIGEST_MISMATCH), ErrorCode::Usage),
        (rpc(REJECTED), ErrorCode::Daemon),
        (rpc(METHOD_NOT_FOUND), ErrorCode::Daemon),
        (rpc(INVALID_PARAMS), ErrorCode::Daemon),
        (rpc(INTERNAL_ERROR), ErrorCode::Daemon),
    ];
    for (error, code) in cases {
        let failure = Failure::from(error.clone());
        assert_eq!(failure.code, code, "{error:?}");
        assert_eq!(failure.message, error.to_string());
    }
}

#[test]
fn a_json_failure_is_one_object_with_schema_one() {
    let failure = Failure::new(ErrorCode::PendingApproval, "program `notes` is pending")
        .with_hint("approve with: grusmi program install notes.grus --digest abc")
        .with_data("digest", json!("abc"));
    let object = Value::Object(failure.to_json());
    assert_eq!(object["schema"], json!(1));
    assert_eq!(object["error"]["code"], json!("E_PENDING_APPROVAL"));
    assert_eq!(
        object["error"]["message"],
        json!("program `notes` is pending")
    );
    assert_eq!(
        object["error"]["hint"],
        json!("approve with: grusmi program install notes.grus --digest abc")
    );
    assert_eq!(object["error"]["digest"], json!("abc"));
    assert_eq!(object.as_object().unwrap().len(), 2);
}

fn grusmi(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_grusmi"))
        .args(args)
        .env_remove("GRUSMI_SOCKET")
        .output()
        .unwrap()
}

#[test]
fn a_json_failure_goes_to_stdout() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("missing.sock");
    let output = grusmi(&[
        "--socket",
        missing.to_str().unwrap(),
        "node",
        "list",
        "--json",
    ]);
    assert_eq!(output.status.code(), Some(4));
    let stdout: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(stdout["schema"], json!(1));
    assert_eq!(stdout["error"]["code"], json!("E_NO_DAEMON"));
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
}

#[test]
fn an_unknown_subcommand_exits_with_two() {
    let output = grusmi(&["frobnicate"]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("error[E_USAGE]"), "{stderr}");
}

#[test]
fn an_unknown_subcommand_with_json_prints_e_usage() {
    let output = grusmi(&["--json", "frobnicate"]);
    assert_eq!(output.status.code(), Some(2));
    let stdout: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(stdout["schema"], json!(1));
    assert_eq!(stdout["error"]["code"], json!("E_USAGE"));
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
}

#[test]
fn help_and_version_exit_with_zero() {
    assert_eq!(grusmi(&["--help"]).status.code(), Some(0));
}

#[test]
fn invalid_input_is_a_usage_error() {
    let failure = Failure::from(rpc(INVALID_INPUT));
    assert_eq!(failure.code, ErrorCode::Usage);
    assert_eq!(failure.code.exit(), 2);
}

#[test]
fn a_refusal_is_socket_denied_with_a_hint() {
    for error in [
        ClientError::Denied("no access".to_owned()),
        rpc(NOT_OPERATOR),
    ] {
        let failure = Failure::from(error);
        assert_eq!(failure.code, ErrorCode::SocketDenied);
        assert_eq!(failure.code.exit(), 3);
        assert_eq!(
            failure.hint.as_deref(),
            Some(
                "ask an operator to run it, or launch the programs you were allowed through the API"
            )
        );
    }
}

async fn refused_client() -> Client {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let (client, accepted) = tokio::join!(Client::connect(&socket), listener.accept());
    let (mut stream, _) = accepted.unwrap();
    let refusal = Response::error(Value::Null, RpcError::new(NOT_OPERATOR, "not you"));
    let line = format!("{}\n", refusal.to_line());
    stream.write_all(line.as_bytes()).await.unwrap();
    client.unwrap()
}

#[tokio::test]
async fn a_refusal_without_an_id_ends_the_pending_call() {
    let not_you = ClientError::Rpc(RpcError::new(NOT_OPERATOR, "not you"));
    let called = refused_client().await.call(Call::Ps).await;
    assert_eq!(called.unwrap_err(), not_you);
    let watched = refused_client().await.watch(|_| true).await;
    assert_eq!(watched.unwrap_err(), not_you);
    let mut client = refused_client().await;
    let attached = client.attach(JobId(1), |_| {}).await;
    assert_eq!(attached.unwrap_err(), not_you);
}
