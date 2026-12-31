mod support;

use std::fs;
use std::path::Path;
use std::process::{Child, Command as Process, Stdio};
use std::time::Duration;

use clap::Parser;
use grusmi_abi::JobId;
use grusmi_abi::inbox::question_id;
use grusmi_cli::{Cli, Client, Context, execute};
use serde_json::{Value, json};
use support::{installed, openai, unpacked};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn completion(tool: &str, arguments: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "choices": [{
            "finish_reason": "tool_calls",
            "message": {
                "content": null,
                "tool_calls": [{
                    "id": format!("call_{tool}"),
                    "type": "function",
                    "function": { "name": tool, "arguments": arguments.to_string() }
                }]
            }
        }],
        "usage": { "prompt_tokens": 50, "completion_tokens": 10 }
    }))
}

fn daemon(binary: &Path, state: &Path, config: &Path, socket: &Path) -> Child {
    Process::new(binary)
        .arg("--config")
        .arg(config)
        .arg("--state-dir")
        .arg(state)
        .arg("--socket")
        .arg(socket)
        .arg("--api-socket")
        .arg(socket.with_extension("api"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

async fn grusmi(args: &[&str], socket: &Path) -> (Result<u8, grusmi_cli::Failure>, String) {
    let cli = Cli::try_parse_from(std::iter::once("grusmi").chain(args.iter().copied())).unwrap();
    let mut out = Vec::new();
    let mut input = std::io::empty();
    let context = Context {
        environment: grusmi_cli::Environment::default(),
        answers: None,
        socket: socket.to_path_buf(),
        json: cli.json,
        terminal: false,
        display: grusmi_cli::Display::default(),
        input: &mut input,
    };
    let result = execute(cli.command, context, &mut out, &mut std::io::sink()).await;
    (result, String::from_utf8(out).unwrap())
}

async fn ready(socket: &Path) {
    for _ in 0..500 {
        if Client::connect(socket).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("grusmid did not open {}", socket.display());
}

async fn asks(socket: &Path) {
    for _ in 0..500 {
        if grusmi(&["ps"], socket).await.1.contains("asks: Go on?") {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the job never asked");
}

struct Reaper(Child);

impl Drop for Reaper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn a_daemon_killed_during_a_question_finishes_the_job_after_a_restart() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": [] })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(completion("sys_exit", json!({ "result": "Go on?" })))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(completion("sys_exit", json!({ "result": "went on" })))
        .with_priority(2)
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();
    let state = dir.path().join("state");
    let socket = dir.path().join("grusmi.sock");
    let config = dir.path().join("daemon.toml");
    fs::write(
        &config,
        format!(
            "[[nodes]]\nname = \"mock\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nbase_url = \"{}/v1\"\nmodel = \"mock\"\n[nodes.core]\ntimeout = \"10s\"\n",
            server.uri()
        ),
    )
    .unwrap();
    let source = "Program asker\n\nThink of a question, into question\nAsk the operator {question}, into reply\nGo on with {reply}, into result\nReturn result\n";
    let program = dir.path().join("asker.grus");
    fs::write(&program, source).unwrap();
    let digest = support::compile(source).unwrap().digest();
    let (_installed, binary) = installed(true);
    let mut first = Reaper(daemon(&binary, &state, &config, &socket));
    ready(&socket).await;
    let package = dir.path().join("openai");
    unpacked(&openai(), &package);
    let install = ["driver", "install", package.to_str().unwrap(), "--json"];
    let pending = grusmi(&install, &socket).await.0.unwrap_err();
    let digest_of_driver = pending.data["digest"].as_str().unwrap();
    let approve = ["driver", "approve", "openai", "--digest", digest_of_driver];
    assert_eq!(grusmi(&approve, &socket).await.0, Ok(0));
    let run = [
        "run",
        program.to_str().unwrap(),
        "--digest",
        &digest,
        "--detach",
    ];
    assert_eq!(grusmi(&run, &socket).await.0, Ok(0));
    asks(&socket).await;
    first.0.kill().unwrap();
    first.0.wait().unwrap();
    let _second = Reaper(daemon(&binary, &state, &config, &socket));
    ready(&socket).await;
    asks(&socket).await;
    let id = question_id(JobId(1), grusmi_abi::Pid(1), "Go on?");
    assert_eq!(
        grusmi(&["inbox", "answer", &id, "yes"], &socket).await.0,
        Ok(0)
    );
    let (code, out) = grusmi(&["job", "watch", "1"], &socket).await;
    assert_eq!(code, Ok(0), "{out}");
    assert!(out.contains("went on"), "{out}");
    let calls = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|request| request.url.path() == "/v1/chat/completions")
        .count();
    assert_eq!(calls, 2);
}
