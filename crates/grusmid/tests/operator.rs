mod support;

use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use clap::Parser;
use grusmi_abi::control::{Access, Call, Client};
use grusmi_cli::{Cli, Context, execute};
use grusmi_proto::v1::kernel_client::KernelClient;
use grusmi_proto::v1::{JobResult, JobState, LaunchRequest, WaitRequest};
use grusmid::{Service, launch_with_api, peer_client};
use serde_json::json;
use support::{Reply, call, exit, scripted, with_file};
use tempfile::TempDir;
use tokio::net::{UnixListener, UnixStream};
use tonic::transport::Channel;

const WRITER: &str = "Program writer\nCan fs.write\nInput t: a ticket\n\nWrite a note about {t}, into note\nReturn note\n";

fn config(root: &Path) -> String {
    format!(
        "[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n\n[profiles.guarded]\n[[profiles.guarded.rules]]\nname = \"ask-writes\"\nop = \"fs.write\"\naction = \"ask\"\ntimeout = \"10m\"\n\n[users.cli]\ncapabilities = [\"tool:*\", \"resource:*\"]\nprofile = \"guarded\"\n",
        root
    )
}

async fn this_client() -> Client {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("peer.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let (accepted, connected) = tokio::join!(listener.accept(), UnixStream::connect(&socket));
    let (accepted, _) = accepted.unwrap();
    let _connected = connected.unwrap();
    peer_client(&accepted).unwrap()
}

struct Setup {
    _state: TempDir,
    root: TempDir,
    service: Service,
    socket: std::path::PathBuf,
    client: KernelClient<Channel>,
    digest: String,
}

async fn setup(writer: Vec<Reply>) -> Setup {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let api_socket = state.path().join("api.sock");
    let (cores, _) = scripted(vec![("Program writer, line 5", writer)]);
    let service = launch_with_api(
        with_file(&state, &config(root.path())),
        &socket,
        &api_socket,
        cores,
    )
    .await
    .unwrap();
    let me = this_client().await;
    let installed = support::install_program(&service.handle, WRITER).await;
    service
        .handle
        .call(Call::Allow {
            program: "writer".to_owned(),
            uid: me.uid,
            exe: me.exe,
            access: Access::Launch,
        })
        .await
        .unwrap();
    let client = KernelClient::connect(format!("unix://{}", api_socket.display()))
        .await
        .unwrap();
    Setup {
        _state: state,
        root,
        service,
        socket,
        client,
        digest: installed.digest,
    }
}

async fn launched(setup: &mut Setup) -> u64 {
    setup
        .client
        .launch(LaunchRequest {
            program: "writer".to_owned(),
            digest: setup.digest.clone(),
            arguments_json: [("t".to_owned(), "\"the ticket\"".to_owned())].into(),
            request_id: String::new(),
            public: Vec::new(),
            confidential: Vec::new(),
        })
        .await
        .unwrap()
        .into_inner()
        .job
}

async fn ended(setup: &mut Setup, job: u64) -> JobResult {
    tokio::time::timeout(
        Duration::from_secs(20),
        setup.client.wait(WaitRequest { job }),
    )
    .await
    .expect("the job never ended")
    .unwrap()
    .into_inner()
}

async fn grusmi(setup: &Setup, args: &[&str]) -> String {
    let cli = Cli::try_parse_from(std::iter::once("grusmi").chain(args.iter().copied())).unwrap();
    let mut out = Vec::new();
    let context = Context {
        environment: grusmi_cli::Environment::default(),
        answers: None,
        socket: setup.socket.clone(),
        json: cli.json,
        terminal: false,
        display: grusmi_cli::Display::default(),
        input: &mut io::empty(),
    };
    let result = execute(cli.command, context, &mut out, &mut io::sink()).await;
    assert_eq!(result, Ok(0), "{args:?}");
    String::from_utf8(out).unwrap()
}

async fn pending_id(setup: &Setup) -> String {
    support::wait_until(&setup.service.handle, |result| {
        result.jobs.iter().any(|row| row.question.is_some())
    })
    .await;
    let listed = grusmi(setup, &["inbox"]).await;
    assert!(
        listed.contains("job 1 (writer) wants to fs.write notes/ticket.txt (rule ask-writes)"),
        "{listed}"
    );
    listed
        .split_whitespace()
        .find(|word| word.starts_with("approval-1-"))
        .unwrap()
        .to_owned()
}

fn writes() -> Vec<Reply> {
    vec![
        call(
            0,
            "fs.write",
            json!({ "path": "notes/ticket.txt", "content": "hello" }),
        ),
        exit(1, "written"),
    ]
}

#[tokio::test]
async fn an_approval_given_from_the_inbox_lets_the_write_through() {
    let mut setup = setup(writes()).await;
    let job = launched(&mut setup).await;
    let id = pending_id(&setup).await;

    grusmi(&setup, &["inbox", "answer", &id, "--approve"]).await;
    let reply = ended(&mut setup, job).await;

    assert_eq!(reply.state, JobState::Done as i32, "{reply:?}");
    assert_eq!(reply.output_json, "\"written\"");
    assert_eq!(
        fs::read_to_string(setup.root.path().join("notes/ticket.txt")).unwrap(),
        "hello"
    );
    assert_eq!(
        grusmi(&setup, &["inbox"]).await,
        "nothing is waiting for you\n"
    );
}

#[tokio::test]
async fn a_denied_write_fails_the_line_and_leaves_no_file() {
    let denied = vec![
        call(
            0,
            "fs.write",
            json!({ "path": "notes/ticket.txt", "content": "hello" }),
        ),
        call(1, "sys_exit", json!({ "result": "denied", "code": 1 })),
    ];
    let mut setup = setup(denied).await;
    let job = launched(&mut setup).await;
    let id = pending_id(&setup).await;

    grusmi(&setup, &["inbox", "answer", &id, "--deny"]).await;
    let reply = ended(&mut setup, job).await;

    assert_eq!(reply.state, JobState::Failed as i32, "{reply:?}");
    assert!(!setup.root.path().join("notes/ticket.txt").exists());
}
