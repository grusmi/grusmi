mod support;

use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use grusmi_abi::JobId;
use grusmi_abi::control::{Access, Call, Client, JobSummary};
use grusmi_proto::v1::kernel_client::KernelClient;
use grusmi_proto::v1::{
    Action, Block, BlockCause, CancelRequest, DescribeReply, DescribeRequest, EventsRequest,
    JobEvent, JobResult, JobState, LaunchRequest, ModelStep, Permission, ProgramInput, StatusReply,
    StatusRequest, WaitRequest,
};
use grusmi_runtime::OperatorsFile;
use grusmid::{
    Arguments, Handle, Launch, Operators, Started, identify, launch_api, launch_with_api,
    peer_client, start,
};
use serde_json::json;
use support::{Reply, call, exit, options, scripted};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinSet;
use tonic::transport::Channel;
use tonic::{Code, Streaming};

const TRIAGE: &str = "Program triage\nCan sys_mem_read, sys_mem_write\nInput t: a ticket\n\nDecide what {t} is: bug or question, into kind\nIf kind is question:\n  Answer {t} briefly, into answer\n  Return answer\nReturn \"routed\"\n";

async fn daemon(state: &TempDir) -> Started {
    let (cores, _) = scripted(vec![]);
    start(options(state.path()), cores).await.unwrap()
}

async fn connect(socket: &Path) -> KernelClient<Channel> {
    KernelClient::connect(format!("unix://{}", socket.display()))
        .await
        .unwrap()
}

async fn install(handle: &Handle) {
    support::install_program(handle, TRIAGE).await;
}

fn describe(program: &str) -> DescribeRequest {
    DescribeRequest {
        program: program.to_owned(),
    }
}

const DAEMON: u32 = 990;

fn own() -> Operators {
    Operators::configured(None).unwrap()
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

#[tokio::test]
async fn the_api_socket_is_private() {
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state).await;
    let socket = state.path().join("api.sock");

    let server = launch_api(daemon.handle.clone(), &socket, &own())
        .await
        .unwrap();

    let mode = fs::metadata(&socket).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    server.abort();
}

#[tokio::test]
async fn a_stale_api_socket_is_replaced() {
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state).await;
    let socket = state.path().join("api.sock");
    drop(std::os::unix::net::UnixDatagram::bind(&socket).unwrap());
    assert!(socket.exists());

    let server = launch_api(daemon.handle.clone(), &socket, &own())
        .await
        .unwrap();

    install(&daemon.handle).await;
    let mut client = connect(&socket).await;
    let status = client.describe(describe("triage")).await.unwrap_err();
    assert_eq!(status.code(), Code::PermissionDenied);
    server.abort();
}

#[tokio::test]
async fn a_live_api_socket_is_not_taken_over() {
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state).await;
    let socket = state.path().join("api.sock");
    let _other = UnixListener::bind(&socket).unwrap();

    let error = launch_api(daemon.handle.clone(), &socket, &own())
        .await
        .unwrap_err();

    assert!(error.contains("another grusmid is listening"), "{error}");
}

#[tokio::test]
async fn the_peer_is_identified_by_uid_and_executable() {
    let probe = TempDir::new().unwrap();
    let uid = fs::metadata(probe.path()).unwrap().uid();

    let client = this_client().await;

    assert_eq!(client.uid, uid);
    assert_eq!(
        client.exe,
        Some(std::env::current_exe().unwrap().display().to_string())
    );
}

const OLD_PROGRAM: &str = r#"{"format":1,"name":"old"}"#;

#[tokio::test]
async fn without_a_permit_every_name_gets_the_same_answer() {
    let state = TempDir::new().unwrap();
    let programs = state.path().join("programs");
    fs::create_dir(&programs).unwrap();
    fs::write(programs.join("old.json"), OLD_PROGRAM).unwrap();
    let daemon = daemon(&state).await;
    install(&daemon.handle).await;
    let me = this_client().await;
    for name in ["triage", "old", "missing", "../triage", ""] {
        let answer = |action: &str| {
            grusmid::ApiError::PermissionDenied(format!(
                "client uid {} exe {} is not allowed to {action} `{name}`",
                me.uid,
                me.exe.as_ref().unwrap()
            ))
        };
        let launch = Launch {
            program: name.to_owned(),
            digest: "00".to_owned(),
            arguments: Arguments::Json([].into()),
            request_id: String::new(),
            public: Vec::new(),
            confidential: Vec::new(),
        };
        let described = daemon.handle.describe(me.clone(), name.to_owned()).await;
        assert_eq!(described.unwrap_err(), answer("describe"));
        let launched = daemon.handle.launch(me.clone(), launch).await;
        assert_eq!(launched.unwrap_err(), answer("run"));
    }
    daemon.handle.stop();
}

#[tokio::test]
async fn a_client_of_an_old_program_reads_its_problem() {
    let state = TempDir::new().unwrap();
    let programs = state.path().join("programs");
    let me = this_client().await;
    fs::create_dir(&programs).unwrap();
    fs::write(programs.join("old.json"), OLD_PROGRAM).unwrap();
    fs::write(programs.join("old.allow.json"), json!([me]).to_string()).unwrap();
    let daemon = daemon(&state).await;

    let described = daemon.handle.describe(me, "old".to_owned()).await;

    assert!(
        matches!(described, Err(grusmid::ApiError::FailedPrecondition(_))),
        "{described:?}"
    );
    daemon.handle.stop();
}

#[tokio::test]
async fn describe_from_an_unallowed_client_is_permission_denied() {
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state).await;
    install(&daemon.handle).await;
    let socket = state.path().join("api.sock");
    let server = launch_api(daemon.handle.clone(), &socket, &own())
        .await
        .unwrap();
    let mut client = connect(&socket).await;
    let me = this_client().await;

    let status = client.describe(describe("triage")).await.unwrap_err();

    assert_eq!(status.code(), Code::PermissionDenied);
    assert_eq!(
        status.message(),
        format!(
            "client uid {} exe {} is not allowed to describe `triage`",
            me.uid,
            me.exe.unwrap()
        )
    );
    server.abort();
}

#[tokio::test]
async fn describe_from_an_allowed_client_returns_the_program() {
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state).await;
    install(&daemon.handle).await;
    let me = this_client().await;
    daemon
        .handle
        .call(Call::Allow {
            program: "triage".to_owned(),
            uid: me.uid,
            exe: me.exe,
            access: Access::Launch,
        })
        .await
        .unwrap();
    let socket = state.path().join("api.sock");
    let server = launch_api(daemon.handle.clone(), &socket, &own())
        .await
        .unwrap();
    let mut client = connect(&socket).await;

    let reply = client
        .describe(describe("triage"))
        .await
        .unwrap()
        .into_inner();

    let executable = support::compile(TRIAGE).unwrap();
    assert_eq!(
        reply,
        DescribeReply {
            program: "triage".to_owned(),
            digest: executable.digest(),
            can: vec!["sys_mem_read".to_owned(), "sys_mem_write".to_owned()],
            inputs: vec![ProgramInput {
                name: "t".to_owned(),
                description: "a ticket".to_owned(),
                schema_json: r#"{"type":"string"}"#.to_owned(),
                public: false,
            }],
            output_schema_json: r#"{"type":"string"}"#.to_owned(),
            permissions: vec![
                Permission {
                    can: "sys_mem_read".to_owned(),
                    lines: vec![7],
                    repeats: Vec::new(),
                },
                Permission {
                    can: "sys_mem_write".to_owned(),
                    lines: vec![7],
                    repeats: Vec::new(),
                },
            ],
            actions: ["sys_mem_read", "sys_mem_write"]
                .map(|can| Action {
                    class: "kernel".to_owned(),
                    can: can.to_owned(),
                    destinations: Vec::new(),
                    lines: vec![7],
                    repeats: Vec::new(),
                })
                .into(),
            flows: Vec::new(),
            models: vec![
                ModelStep {
                    line: 5,
                    tools: Vec::new(),
                    can_send: false,
                    repeats: false,
                    agent: None,
                },
                ModelStep {
                    line: 7,
                    tools: vec!["sys_mem_read".to_owned(), "sys_mem_write".to_owned()],
                    can_send: false,
                    repeats: false,
                    agent: None,
                },
            ],
            sending: Vec::new(),
            unused_shares: Vec::new(),
        }
    );
    server.abort();
}

#[tokio::test]
async fn stopping_the_service_removes_both_sockets() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let api_socket = state.path().join("api.sock");
    let (cores, _) = scripted(vec![]);

    let service = launch_with_api(options(state.path()), &socket, &api_socket, cores)
        .await
        .unwrap();

    assert!(socket.exists());
    assert!(api_socket.exists());
    service.stop().await.unwrap();
    assert!(!socket.exists());
    assert!(!api_socket.exists());
}

#[tokio::test]
async fn a_busy_api_socket_stops_the_launch_and_frees_the_operator_socket() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let api_socket = state.path().join("api.sock");
    let _other = UnixListener::bind(&api_socket).unwrap();
    let (cores, _) = scripted(vec![]);

    let error = launch_with_api(options(state.path()), &socket, &api_socket, cores)
        .await
        .err()
        .unwrap();

    assert!(error.contains("another grusmid is listening"), "{error}");
    assert!(!socket.exists());
}

const HELLO: &str =
    "Program hello\nInput who: a person\n\nGreet {who} warmly, into greeting\nReturn greeting\n";

const TYPED: &str = "Program typed\nInput level: how bad it is, as an integer from 1 to 5\n\nWrite about {level}, into note\nReturn note\n";

const DIAGNOSE: &str = "Program diagnose\nInput t: a ticket\n\nFind what causes {t}, as a diagnosis with cause, module and severity from 1 to 5, into diagnosis\nReturn diagnosis\n";

const DIAGNOSIS_SCHEMA: &str = r#"{"additionalProperties":false,"properties":{"cause":{"type":"string"},"module":{"type":"string"},"severity":{"maximum":5,"minimum":1,"type":"integer"}},"required":["cause","module","severity"],"title":"diagnosis","type":"object"}"#;

struct Fixture {
    state: TempDir,
    daemon: Started,
    client: KernelClient<Channel>,
    me: Client,
    server: tokio::task::JoinHandle<()>,
    digests: std::collections::BTreeMap<String, String>,
}

impl Fixture {
    async fn start(routes: Vec<(&str, Vec<Reply>)>) -> Fixture {
        Fixture::with_file(routes, "").await
    }

    async fn with_file(routes: Vec<(&str, Vec<Reply>)>, file: &str) -> Fixture {
        let state = TempDir::new().unwrap();
        let (cores, _) = scripted(routes);
        let daemon = start(support::with_file(&state, file), cores)
            .await
            .unwrap();
        let me = this_client().await;
        let mut digests = std::collections::BTreeMap::new();
        for source in [TRIAGE, HELLO, TYPED, DIAGNOSE] {
            let installed = support::install_program(&daemon.handle, source).await;
            daemon
                .handle
                .call(Call::Allow {
                    program: installed.name.clone(),
                    uid: me.uid,
                    exe: me.exe.clone(),
                    access: Access::Launch,
                })
                .await
                .unwrap();
            digests.insert(installed.name.clone(), installed.digest.clone());
        }
        let socket = state.path().join("api.sock");
        let server = launch_api(daemon.handle.clone(), &socket, &own())
            .await
            .unwrap();
        let client = connect(&socket).await;
        Fixture {
            state,
            daemon,
            client,
            me,
            server,
            digests,
        }
    }

    async fn restart_without_log(self) -> Fixture {
        let Fixture {
            state,
            daemon,
            me,
            server,
            digests,
            ..
        } = self;
        server.abort();
        support::crash(daemon).await;
        let log = state.path().join("wal.jsonl");
        let text = fs::read_to_string(&log).unwrap();
        let current = format!("semantics = {}", grusmi_core::KERNEL_SEMANTICS);
        fs::write(&log, text.replacen(&current, "semantics = 99", 1)).unwrap();
        let (cores, _) = scripted(Vec::new());
        let daemon = start(options(state.path()), cores).await.unwrap();
        let socket = state.path().join("api.sock");
        let server = launch_api(daemon.handle.clone(), &socket, &own())
            .await
            .unwrap();
        Fixture {
            client: connect(&socket).await,
            state,
            daemon,
            me,
            server,
            digests,
        }
    }

    fn request(
        &self,
        program: &str,
        arguments: &[(&str, &str)],
        request_id: &str,
    ) -> LaunchRequest {
        LaunchRequest {
            program: program.to_owned(),
            digest: self.digests[program].clone(),
            arguments_json: arguments
                .iter()
                .map(|(name, value)| ((*name).to_owned(), json!(value).to_string()))
                .collect(),
            request_id: request_id.to_owned(),
            public: Vec::new(),
            confidential: Vec::new(),
        }
    }
}

fn triage_routes() -> Vec<(&'static str, Vec<Reply>)> {
    vec![
        ("Program triage, line 5", vec![exit(0, "question")]),
        ("Program triage, line 7", vec![exit(0, "short answer")]),
    ]
}

#[tokio::test]
async fn run_returns_the_program_output() {
    let mut fixture = Fixture::start(triage_routes()).await;
    let request = fixture.request("triage", &[("t", "How do I reset it?")], "");

    let reply = fixture.client.run(request).await.unwrap().into_inner();

    assert_eq!(reply.state, JobState::Done as i32, "{reply:?}");
    assert_eq!(reply.output_json, "\"short answer\"");
    assert_eq!(reply.failure, "");
    assert_eq!(reply.job, 1);
    support::assert_replays(&fixture.state);
}

#[tokio::test]
async fn a_changed_digest_is_failed_precondition() {
    let mut fixture = Fixture::start(triage_routes()).await;
    let mut request = fixture.request("triage", &[("t", "x")], "");
    request.digest = "0".repeat(64);

    let status = fixture.client.run(request).await.unwrap_err();

    assert_eq!(status.code(), Code::FailedPrecondition);
    assert_eq!(
        status.message(),
        "`triage` changed: regenerate the stub or install it again"
    );
}

#[tokio::test]
async fn missing_arguments_are_invalid_argument() {
    let mut fixture = Fixture::start(triage_routes()).await;

    let missing = fixture
        .client
        .run(fixture.request("triage", &[], ""))
        .await
        .unwrap_err();
    let unknown = fixture
        .client
        .run(fixture.request("triage", &[("t", "x"), ("extra", "y")], ""))
        .await
        .unwrap_err();

    assert_eq!(missing.code(), Code::InvalidArgument);
    assert_eq!(missing.message(), "missing input `t`");
    assert_eq!(unknown.code(), Code::InvalidArgument);
    assert_eq!(unknown.message(), "unknown input `extra`");
}

#[tokio::test]
async fn run_of_an_unknown_or_unallowed_program_is_refused() {
    let mut fixture = Fixture::start(triage_routes()).await;
    let mut unknown = fixture.request("triage", &[("t", "x")], "");
    unknown.program = "missing".to_owned();
    let other = Client {
        uid: fixture.me.uid + 1,
        exe: fixture.me.exe.clone(),
    };
    let denied = fixture
        .daemon
        .handle
        .launch(
            other,
            Launch {
                program: "triage".to_owned(),
                digest: fixture.digests["triage"].clone(),
                arguments: Arguments::Text([("t".to_owned(), "x".to_owned())].into()),
                request_id: String::new(),
                public: Vec::new(),
                confidential: Vec::new(),
            },
        )
        .await
        .unwrap_err();

    let status = fixture.client.run(unknown).await.unwrap_err();

    assert_eq!(status.code(), Code::PermissionDenied);
    assert!(matches!(denied, grusmid::ApiError::PermissionDenied(_)));
}

#[tokio::test]
async fn the_same_request_id_returns_the_same_job() {
    let mut fixture = Fixture::start(triage_routes()).await;

    let first = fixture
        .client
        .launch(fixture.request("triage", &[("t", "x")], "retry-1"))
        .await
        .unwrap()
        .into_inner();
    let again = fixture
        .client
        .launch(fixture.request("triage", &[("t", "x")], "retry-1"))
        .await
        .unwrap()
        .into_inner();
    let next = fixture
        .client
        .launch(fixture.request("triage", &[("t", "x")], "retry-2"))
        .await
        .unwrap()
        .into_inner();

    assert_eq!(first.job, again.job);
    assert_eq!(next.job, first.job + 1);
}

async fn as_operator(handle: &Handle, call: Call) {
    let operator = Client {
        uid: 1000,
        exe: Some("/usr/bin/grusmi".to_owned()),
    };
    handle.registry(operator, call).await.unwrap();
}

#[tokio::test]
async fn a_repeated_request_finds_its_job_whatever_happened_to_its_program() {
    for change in ["updated", "read only", "revoked", "removed"] {
        let mut fixture = Fixture::start(triage_routes()).await;
        let request = fixture.request("typed", &[], "once");
        let with_level = |level: &str| {
            let mut request = request.clone();
            request
                .arguments_json
                .insert("level".to_owned(), level.to_owned());
            request
        };
        let first = fixture.client.launch(with_level("4")).await.unwrap();
        let handle = &fixture.daemon.handle;
        match change {
            "updated" => {
                support::install_program(handle, &TYPED.replace("Write", "Say")).await;
            }
            "read only" => {
                let Client { uid, exe } = fixture.me.clone();
                let program = "typed".to_owned();
                let access = Access::Describe;
                let allow = Call::Allow {
                    program,
                    uid,
                    exe,
                    access,
                };
                handle.call(allow).await.unwrap();
            }
            "revoked" => {
                let digest = fixture.digests["typed"].clone();
                as_operator(handle, Call::Revoke { digest }).await;
            }
            _ => {
                let name = "typed".to_owned();
                as_operator(handle, Call::ProgramRemove { name }).await;
            }
        }

        let again = fixture.client.launch(with_level(" 4.0 ")).await;
        let other = fixture.client.launch(with_level("5")).await.unwrap_err();
        let mut public = with_level("4");
        public.public = vec!["level".to_owned()];
        let public = fixture.client.launch(public).await.unwrap_err();
        let mut confidential = with_level("4");
        confidential.confidential = vec!["level".to_owned()];
        let confidential = fixture.client.launch(confidential).await.unwrap_err();
        let mut fresh = with_level("4");
        fresh.request_id = "another".to_owned();
        let fresh = fixture.client.launch(fresh).await.unwrap_err();

        assert_eq!(again.unwrap().into_inner(), first.into_inner(), "{change}");
        assert_eq!(other.code(), Code::AlreadyExists, "{change}");
        assert_eq!(public.code(), Code::AlreadyExists, "{change}");
        assert_eq!(confidential.code(), Code::AlreadyExists, "{change}");
        assert_ne!(fresh.code(), Code::AlreadyExists, "{change}");
    }
}

#[tokio::test]
async fn a_repeated_request_is_recognized_by_its_types_after_a_restart() {
    let source = "Program odd\nInput n: a size, as a number\nInput t: a text\n\nIf n is 1 or more:\n  Return t\nReturn t\n";
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state).await;
    support::install_program(&daemon.handle, source).await;
    let me = this_client().await;
    let allow = Call::Allow {
        program: "odd".to_owned(),
        uid: me.uid,
        exe: me.exe.clone(),
        access: Access::Launch,
    };
    daemon.handle.call(allow).await.unwrap();
    let launch = |n: &str, t: &str| Launch {
        program: "odd".to_owned(),
        digest: support::compile(source).unwrap().digest(),
        arguments: Arguments::Json(
            [("n", n), ("t", t)]
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .into(),
        ),
        request_id: "once".to_owned(),
        public: Vec::new(),
        confidential: Vec::new(),
    };
    let odd = "123456789.12345678901234567890";
    let first = launch(odd, "\"4\"");
    let job = daemon.handle.launch(me.clone(), first.clone()).await;
    let job = job.unwrap();
    support::crash(daemon).await;
    let (cores, _) = scripted(vec![]);
    let handle = start(options(state.path()), cores).await.unwrap().handle;

    assert_eq!(handle.launch(me.clone(), first).await, Ok(job));
    for other in [launch(odd, "4"), launch("5", "\"4\""), launch(odd, "")] {
        assert!(matches!(
            handle.launch(me.clone(), other).await,
            Err(grusmid::ApiError::AlreadyExists(_))
        ));
    }
}

#[tokio::test]
async fn a_repeated_request_never_finds_the_job_of_another_executable() {
    let fixture = Fixture::start(triage_routes()).await;
    let launch = || Launch {
        program: "triage".to_owned(),
        digest: fixture.digests["triage"].clone(),
        arguments: Arguments::Json([("t".to_owned(), "\"x\"".to_owned())].into()),
        request_id: "once".to_owned(),
        public: Vec::new(),
        confidential: Vec::new(),
    };
    let handle = &fixture.daemon.handle;
    let hidden = Client {
        exe: None,
        ..fixture.me.clone()
    };

    allow(handle, &hidden, Access::Launch).await;

    let job = handle.launch(fixture.me.clone(), launch()).await.unwrap();
    let other = handle.launch(hidden.clone(), launch()).await.unwrap();

    assert_ne!(other, job);
    assert_eq!(handle.launch(hidden, launch()).await, Ok(other));
    assert_eq!(handle.launch(fixture.me.clone(), launch()).await, Ok(job));
}

#[tokio::test]
async fn a_reused_request_id_with_another_program_is_already_exists() {
    let mut fixture = Fixture::start(triage_routes()).await;
    fixture
        .client
        .launch(fixture.request("triage", &[("t", "x")], "shared"))
        .await
        .unwrap();

    let status = fixture
        .client
        .launch(fixture.request("hello", &[("who", "Ana")], "shared"))
        .await
        .unwrap_err();

    assert_eq!(status.code(), Code::AlreadyExists);
}

#[tokio::test]
async fn a_reused_request_id_with_other_arguments_is_already_exists() {
    let mut fixture = Fixture::start(triage_routes()).await;
    fixture
        .client
        .launch(fixture.request("triage", &[("t", "x")], "shared"))
        .await
        .unwrap();

    let status = fixture
        .client
        .launch(fixture.request("triage", &[("t", "y")], "shared"))
        .await
        .unwrap_err();

    assert_eq!(status.code(), Code::AlreadyExists);
}

#[tokio::test]
async fn launch_then_wait_returns_the_same_reply_as_run() {
    let mut routes = triage_routes();
    routes[0].1.push(exit(1, "question"));
    routes[1].1.push(exit(1, "short answer"));
    let mut fixture = Fixture::start(routes).await;
    let ran = fixture
        .client
        .run(fixture.request("triage", &[("t", "x")], ""))
        .await
        .unwrap()
        .into_inner();

    let launched = fixture
        .client
        .launch(fixture.request("triage", &[("t", "x")], ""))
        .await
        .unwrap()
        .into_inner();
    let waited = fixture
        .client
        .wait(WaitRequest { job: launched.job })
        .await
        .unwrap()
        .into_inner();

    assert_eq!(waited.job, launched.job);
    assert_ne!(waited.job, ran.job);
    let expected = JobResult {
        job: waited.job,
        ..ran
    };
    assert_eq!(waited, expected);
}

#[tokio::test]
async fn a_client_cannot_wait_on_another_clients_job() {
    let mut fixture = Fixture::start(triage_routes()).await;
    let other = Client {
        uid: fixture.me.uid + 1,
        exe: fixture.me.exe.clone(),
    };
    fixture
        .daemon
        .handle
        .call(Call::Allow {
            program: "triage".to_owned(),
            uid: other.uid,
            exe: other.exe.clone(),
            access: Access::Launch,
        })
        .await
        .unwrap();
    let job = fixture
        .daemon
        .handle
        .launch(
            other,
            Launch {
                program: "triage".to_owned(),
                digest: fixture.digests["triage"].clone(),
                arguments: Arguments::Text([("t".to_owned(), "x".to_owned())].into()),
                request_id: String::new(),
                public: Vec::new(),
                confidential: Vec::new(),
            },
        )
        .await
        .unwrap();

    let waited = fixture
        .client
        .wait(WaitRequest { job: job.0 })
        .await
        .unwrap_err();
    let cancelled = fixture
        .client
        .cancel(CancelRequest { job: job.0 })
        .await
        .unwrap_err();
    let status = fixture
        .client
        .status(StatusRequest { job: job.0 })
        .await
        .unwrap_err();

    for refusal in [waited, cancelled, status] {
        assert_eq!(refusal.code(), Code::NotFound);
    }
}

#[tokio::test]
async fn a_request_without_a_job_number_is_an_invalid_argument() {
    let question = call(0, "sys_request_human", json!({ "question": "Which one?" }));
    let mut fixture = Fixture::start(vec![("Program hello, line 4", vec![question])]).await;
    let request = fixture.request("hello", &[("who", "Ana")], "");
    let job = fixture.client.launch(request).await.unwrap().into_inner();
    let client = &mut fixture.client;

    let refused = [
        client.wait(WaitRequest::default()).await.unwrap_err(),
        client.cancel(CancelRequest::default()).await.unwrap_err(),
        client.status(StatusRequest::default()).await.unwrap_err(),
        client
            .events(EventsRequest { job: Some(0) })
            .await
            .unwrap_err(),
    ];

    for status in refused {
        assert_eq!(status.code(), Code::InvalidArgument);
        assert_eq!(status.message(), "a job number is 1 or more");
    }
    let request = StatusRequest { job: job.job };
    let status = client.status(request).await.unwrap().into_inner();
    assert_eq!(status.state, JobState::Running as i32);
}

#[tokio::test]
async fn cancel_kills_the_job_and_status_reports_it() {
    let question = call(0, "sys_request_human", json!({ "question": "Which one?" }));
    let mut fixture = Fixture::start(vec![("Program hello, line 4", vec![question])]).await;
    let launched = fixture
        .client
        .launch(fixture.request("hello", &[("who", "Ana")], ""))
        .await
        .unwrap()
        .into_inner();
    let running = fixture
        .client
        .status(StatusRequest { job: launched.job })
        .await
        .unwrap()
        .into_inner();

    fixture
        .client
        .cancel(CancelRequest { job: launched.job })
        .await
        .unwrap();

    let killed = fixture
        .client
        .status(StatusRequest { job: launched.job })
        .await
        .unwrap()
        .into_inner();
    let waited = fixture
        .client
        .wait(WaitRequest { job: launched.job })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(running.state, JobState::Running as i32);
    assert!(!running.terminal);
    assert_eq!(killed.state, JobState::Killed as i32);
    assert!(killed.terminal);
    assert_eq!(killed.job, launched.job);
    assert_eq!(waited.state, JobState::Killed as i32);
}

#[tokio::test]
async fn status_reports_a_finished_job() {
    let mut fixture = Fixture::start(triage_routes()).await;
    let reply = fixture
        .client
        .run(fixture.request("triage", &[("t", "x")], ""))
        .await
        .unwrap()
        .into_inner();

    let status = fixture
        .client
        .status(StatusRequest { job: reply.job })
        .await
        .unwrap()
        .into_inner();

    assert_eq!(status.state, JobState::Done as i32);
}

#[tokio::test]
async fn a_failing_program_returns_its_failure() {
    let boom = call(0, "sys_exit", json!({ "result": "boom", "code": 1 }));
    let mut fixture = Fixture::start(vec![("Program hello, line 4", vec![boom])]).await;

    let reply = fixture
        .client
        .run(fixture.request("hello", &[("who", "Ana")], ""))
        .await
        .unwrap()
        .into_inner();

    assert_eq!(reply.state, JobState::Failed as i32);
    assert_eq!(reply.output_json, "");
    assert_eq!(reply.failure, "line 4: boom");
    assert!(reply.blocked.is_empty());
}

#[tokio::test]
async fn the_summary_of_an_executable_carries_its_output() {
    let mut fixture = Fixture::start(triage_routes()).await;
    let reply = fixture
        .client
        .run(fixture.request("triage", &[("t", "x")], ""))
        .await
        .unwrap()
        .into_inner();

    let again = fixture
        .daemon
        .handle
        .wait(fixture.me.clone(), JobId(reply.job))
        .await
        .unwrap();

    let summary = support::finished(again).await;
    assert_eq!(summary.output.as_deref(), Some("short answer"));
}

#[tokio::test]
async fn an_executable_job_and_its_owner_survive_a_restart() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![("Program hello, line 4", vec![exit(0, "hi Ana")])]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let me = this_client().await;
    let installed = support::compile(HELLO).unwrap();
    support::install_program(&daemon.handle, HELLO).await;
    daemon
        .handle
        .call(Call::Allow {
            program: "hello".to_owned(),
            uid: me.uid,
            exe: me.exe.clone(),
            access: Access::Launch,
        })
        .await
        .unwrap();
    let launch = || Launch {
        program: "hello".to_owned(),
        digest: installed.digest(),
        arguments: Arguments::Text([("who".to_owned(), "Ana".to_owned())].into()),
        request_id: "once".to_owned(),
        public: Vec::new(),
        confidential: Vec::new(),
    };
    let job = daemon.handle.launch(me.clone(), launch()).await.unwrap();
    let attached = daemon.handle.wait(me.clone(), job).await.unwrap();
    support::finished(attached).await;
    support::crash(daemon).await;

    let (cores, _) = scripted(vec![]);
    let restarted = start(options(state.path()), cores).await.unwrap();

    assert!(restarted.warnings.is_empty(), "{:?}", restarted.warnings);
    assert_eq!(
        restarted.handle.launch(me.clone(), launch()).await.unwrap(),
        job
    );
    let status = restarted.handle.status(me.clone(), job).await.unwrap();
    assert_eq!(status.status, Some(grusmi_abi::control::JobStatus::Done));
    let stranger = Client {
        uid: me.uid + 1,
        exe: me.exe.clone(),
    };
    assert!(matches!(
        restarted.handle.status(stranger, job).await,
        Err(grusmid::ApiError::NotFound(_))
    ));
}

#[tokio::test]
async fn a_job_run_by_the_operator_is_not_visible_to_api_clients() {
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state).await;
    install(&daemon.handle).await;
    let operator = Client {
        uid: 1000,
        exe: Some("/usr/bin/grusmi".to_owned()),
    };
    let launched: grusmi_abi::control::Launched = serde_json::from_value(
        daemon
            .handle
            .registry(
                operator,
                Call::RunProgram {
                    name: "triage".to_owned(),
                    digest: None,
                    arguments: [("t".to_owned(), "a ticket".to_owned())].into(),
                    confidential: Vec::new(),
                    request_id: None,
                },
            )
            .await
            .unwrap(),
    )
    .unwrap();
    let stranger = Client {
        uid: 1001,
        exe: Some("/usr/bin/caller".to_owned()),
    };
    let Err(error) = daemon.handle.wait(stranger, launched.job).await else {
        panic!("an api client saw a job run by the operator");
    };
    assert!(matches!(error, grusmid::ApiError::NotFound(_)), "{error:?}");
}

fn typed_request(fixture: &Fixture, level: &str, request_id: &str) -> LaunchRequest {
    let mut request = fixture.request("typed", &[], request_id);
    request
        .arguments_json
        .insert("level".to_owned(), level.to_owned());
    request
}

#[tokio::test]
async fn an_argument_of_another_type_is_invalid() {
    let mut fixture = Fixture::start(triage_routes()).await;

    for wrong in ["\"4\"", "\"hunter2\"", "9", "4.5", "null", "[4]"] {
        let request = typed_request(&fixture, wrong, "");
        let status = fixture.client.launch(request).await.unwrap_err();
        assert_eq!(status.code(), Code::InvalidArgument, "{wrong}");
        assert_eq!(
            status.message(),
            "input `level` must be an integer from 1 to 5"
        );
    }
    let request = typed_request(&fixture, "4", "");
    let next = fixture.client.launch(request).await.unwrap().into_inner();

    assert_eq!(next.job, 1);
}

#[tokio::test]
async fn an_integer_argument_keeps_its_exact_value() {
    let source = "Program echo\nInput n: a count, as an integer\n\nReturn n\n";
    let mut fixture = Fixture::start(Vec::new()).await;
    support::install_program(&fixture.daemon.handle, source).await;
    let Client { uid, exe } = fixture.me.clone();
    let allow = Call::Allow {
        program: "echo".to_owned(),
        uid,
        exe,
        access: Access::Launch,
    };
    fixture.daemon.handle.call(allow).await.unwrap();
    let request = |n: &str| LaunchRequest {
        program: "echo".to_owned(),
        digest: support::compile(source).unwrap().digest(),
        arguments_json: [("n".to_owned(), n.to_owned())].into(),
        ..LaunchRequest::default()
    };

    for (n, output) in [
        ("9007199254740993.0", "9007199254740993"),
        ("9223372036854775807", "9223372036854775807"),
    ] {
        let reply = fixture.client.run(request(n)).await.unwrap().into_inner();
        assert_eq!(reply.output_json, output);
    }
    for n in [
        "4503599627370496.5",
        "9223372036854775808",
        "18446744073709551615",
    ] {
        let status = fixture.client.run(request(n)).await.unwrap_err();
        assert_eq!(status.code(), Code::InvalidArgument, "{n}");
        assert_eq!(status.message(), "input `n` must be an integer");
    }
}

#[tokio::test]
async fn invalid_json_names_the_input_and_not_its_value() {
    let mut fixture = Fixture::start(triage_routes()).await;

    for broken in ["hunter2", "\"hunter2", "4 hunter2", ""] {
        let request = typed_request(&fixture, broken, "");
        let status = fixture.client.launch(request).await.unwrap_err();

        assert_eq!(status.code(), Code::InvalidArgument);
        assert_eq!(status.message(), "input `level` is not valid JSON");
    }
}

#[tokio::test]
async fn equal_arguments_in_another_form_reuse_the_job() {
    let mut fixture = Fixture::start(triage_routes()).await;
    let mut jobs = Vec::new();
    for level in ["4", "4.0", " 4 "] {
        let request = typed_request(&fixture, level, "same");
        jobs.push(fixture.client.launch(request).await.unwrap().into_inner());
    }

    assert_eq!(jobs[0], jobs[1]);
    assert_eq!(jobs[0], jobs[2]);
}

#[tokio::test]
async fn describe_returns_the_schemas_of_inputs_and_output() {
    let mut fixture = Fixture::start(Vec::new()).await;

    let typed = fixture.client.describe(describe("typed")).await.unwrap();
    let diagnose = fixture.client.describe(describe("diagnose")).await.unwrap();

    assert_eq!(
        typed.into_inner().inputs[0].schema_json,
        r#"{"maximum":5,"minimum":1,"type":"integer"}"#
    );
    assert_eq!(diagnose.into_inner().output_schema_json, DIAGNOSIS_SCHEMA);
}

#[tokio::test]
async fn a_typed_output_travels_as_json() {
    let found = json!({ "severity": 4.0, "cause": "a \"quoted\" cause", "module": "cart" });
    let exit = call(0, "sys_exit", json!({ "result": found }));
    let mut fixture = Fixture::start(vec![("Program diagnose, line 4", vec![exit])]).await;

    let request = fixture.request("diagnose", &[("t", "x")], "");
    let reply = fixture.client.run(request).await.unwrap().into_inner();

    assert_eq!(reply.state, JobState::Done as i32, "{reply:?}");
    assert_eq!(
        reply.output_json,
        r#"{"cause":"a \"quoted\" cause","module":"cart","severity":4}"#
    );
    let text = fs::read_to_string(fixture.state.path().join("jobs/1/summary.json")).unwrap();
    let summary: JobSummary = serde_json::from_str(&text).unwrap();
    assert_eq!(
        summary.value,
        Some(json!({ "severity": 4, "cause": "a \"quoted\" cause", "module": "cart" }))
    );
    support::assert_replays(&fixture.state);
}

#[tokio::test]
async fn a_text_output_is_a_json_string() {
    let exit = support::exit(0, "4");
    let mut fixture = Fixture::start(vec![("Program hello, line 4", vec![exit])]).await;

    let request = fixture.request("hello", &[("who", "Ana")], "");
    let reply = fixture.client.run(request).await.unwrap().into_inner();

    assert_eq!(reply.output_json, "\"4\"");
}

#[tokio::test]
async fn a_blocked_job_reports_its_state_and_blocks() {
    let write = call(0, "fs.write", json!({ "path": "note.txt", "content": "x" }));
    let failed = call(
        1,
        "sys_exit",
        json!({ "outcome": "failed", "reason": "no" }),
    );
    let root = TempDir::new().unwrap();
    let file = format!(
        "[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n",
        root.path()
    );
    let routes = vec![("Program hello, line 4", vec![write, failed])];
    let mut fixture = Fixture::with_file(routes, &file).await;

    let request = fixture.request("hello", &[("who", "Ana")], "");
    let reply = fixture.client.run(request).await.unwrap().into_inner();

    assert_eq!(reply.state, JobState::Failed as i32);
    assert_eq!(reply.output_json, "");
    assert_eq!(
        reply.blocked,
        vec![Block {
            operation: "fs.write".to_owned(),
            target: "note.txt".to_owned(),
            cause: BlockCause::Grant as i32,
        }],
        "{reply:?}"
    );
}

#[tokio::test]
async fn a_lost_job_has_its_own_state() {
    let mut fixture = Fixture::start(vec![("Program hello", Vec::new())]).await;
    let request = fixture.request("hello", &[("who", "Ana")], "once");
    let launched = fixture.client.launch(request.clone()).await.unwrap();
    let job = launched.into_inner().job;
    let mut fixture = fixture.restart_without_log().await;

    let waited = fixture.client.wait(WaitRequest { job }).await.unwrap();
    let status = fixture.client.status(StatusRequest { job }).await.unwrap();
    let again = fixture.client.launch(request).await.unwrap();

    let waited = waited.into_inner();
    assert_eq!(waited.state, JobState::Lost as i32);
    assert_ne!(waited.failure, "");
    let status = status.into_inner();
    assert_eq!(status.state, JobState::Lost as i32);
    assert!(status.terminal);
    assert_eq!(again.into_inner().job, job);
}

#[tokio::test]
async fn status_names_the_program_and_its_digest() {
    let mut fixture = Fixture::start(triage_routes()).await;
    let request = fixture.request("triage", &[("t", "x")], "");
    let job = fixture.client.run(request).await.unwrap().into_inner().job;
    let changed = TRIAGE.replace("routed", "sent to the team");
    support::install_program(&fixture.daemon.handle, &changed).await;

    let status = fixture.client.status(StatusRequest { job }).await.unwrap();

    assert_eq!(
        status.into_inner(),
        StatusReply {
            job,
            state: JobState::Done as i32,
            program: "triage".to_owned(),
            digest: fixture.digests["triage"].clone(),
            terminal: true,
        }
    );
}

#[tokio::test]
async fn two_waits_get_the_same_summary() {
    let mut fixture = Fixture::start(triage_routes()).await;
    let job = fixture
        .client
        .launch(fixture.request("triage", &[("t", "x")], ""))
        .await
        .unwrap()
        .into_inner()
        .job;
    let handle = &fixture.daemon.handle;

    let first = handle.wait(fixture.me.clone(), JobId(job)).await.unwrap();
    let second = handle.wait(fixture.me.clone(), JobId(job)).await.unwrap();

    let first = support::finished(first).await;
    assert_eq!(first, support::finished(second).await);
    assert_eq!(first.output.as_deref(), Some("short answer"));
}

#[tokio::test]
async fn waiting_for_a_finished_job_answers_at_once() {
    let mut fixture = Fixture::start(triage_routes()).await;
    let request = fixture.request("triage", &[("t", "x")], "");
    let job = fixture.client.run(request).await.unwrap().into_inner().job;

    let mut waiting = fixture
        .daemon
        .handle
        .wait(fixture.me.clone(), JobId(job))
        .await
        .unwrap();

    assert_eq!(waiting.try_recv().unwrap().job, JobId(job));
}

async fn allow(handle: &Handle, client: &Client, access: Access) {
    handle
        .call(Call::Allow {
            program: "triage".to_owned(),
            uid: client.uid,
            exe: client.exe.clone(),
            access,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_reader_can_describe_but_not_launch() {
    let mut fixture = Fixture::start(triage_routes()).await;
    let me = fixture.me.clone();
    allow(&fixture.daemon.handle, &me, Access::Describe).await;

    let described = fixture.client.describe(describe("triage")).await;
    let refused = fixture
        .client
        .launch(fixture.request("triage", &[("t", "x")], ""))
        .await
        .unwrap_err();

    assert_eq!(described.unwrap().into_inner().program, "triage");
    assert_eq!(refused.code(), Code::PermissionDenied);
    assert_eq!(
        refused.message(),
        format!(
            "client uid {} exe {} is not allowed to run `triage`",
            me.uid,
            me.exe.unwrap()
        )
    );
}

#[tokio::test]
async fn a_new_version_turns_launchers_into_readers() {
    let mut fixture = Fixture::start(triage_routes()).await;
    let changed = TRIAGE.replace("routed", "sent to the team");
    support::install_program(&fixture.daemon.handle, &changed).await;
    let digest = support::compile(&changed).unwrap().digest();
    let mut request = fixture.request("triage", &[("t", "x")], "");
    request.digest = digest.clone();

    let described = fixture.client.describe(describe("triage")).await;
    let refused = fixture.client.launch(request.clone()).await.unwrap_err();
    allow(&fixture.daemon.handle, &fixture.me, Access::Launch).await;
    let launched = fixture.client.launch(request).await;

    assert_eq!(described.unwrap().into_inner().digest, digest);
    assert_eq!(refused.code(), Code::PermissionDenied);
    assert!(launched.is_ok(), "{launched:?}");
}

fn shared() -> Operators {
    let file = OperatorsFile {
        uids: vec![1],
        group: None,
    };
    Operators::configured(Some(&file)).unwrap()
}

async fn events(client: &mut KernelClient<Channel>) -> Result<Streaming<JobEvent>, Code> {
    let asked = client.events(EventsRequest { job: None }).await;
    asked
        .map(tonic::Response::into_inner)
        .map_err(|status| status.code())
}

#[tokio::test]
async fn a_client_without_any_program_cannot_subscribe() {
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state).await;
    install(&daemon.handle).await;
    let socket = state.path().join("api.sock");
    let _server = launch_api(daemon.handle.clone(), &socket, &own())
        .await
        .unwrap();
    let mut client = connect(&socket).await;

    assert_eq!(
        events(&mut client).await.err(),
        Some(Code::PermissionDenied)
    );
    allow(&daemon.handle, &this_client().await, Access::Describe).await;
    assert!(events(&mut client).await.is_ok());
    daemon.handle.stop();
}

#[tokio::test]
async fn one_uid_cannot_open_every_stream_of_a_shared_api() {
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state).await;
    install(&daemon.handle).await;
    allow(&daemon.handle, &this_client().await, Access::Launch).await;
    let socket = state.path().join("api.sock");
    let shared = shared();
    let _server = launch_api(daemon.handle.clone(), &socket, &shared)
        .await
        .unwrap();
    let mut clients = [connect(&socket).await, connect(&socket).await];
    let mut held = Vec::new();
    for turn in 0..shared.api_streams().unwrap().each {
        held.push(events(&mut clients[turn % 2]).await.unwrap());
    }

    for client in &mut clients {
        assert_eq!(events(client).await.err(), Some(Code::ResourceExhausted));
    }
    held.pop();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(events(&mut clients[0]).await.is_ok());
    daemon.handle.stop();
}

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0";
const MAX_CONCURRENT_STREAMS: [u8; 2] = [0, 3];

#[tokio::test]
async fn a_connection_says_how_many_streams_it_takes() {
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state).await;
    let socket = state.path().join("api.sock");
    let _server = launch_api(daemon.handle.clone(), &socket, &own())
        .await
        .unwrap();
    let mut stream = UnixStream::connect(&socket).await.unwrap();
    stream.write_all(PREFACE).await.unwrap();
    let mut header = [0; 9];
    stream.read_exact(&mut header).await.unwrap();
    assert_eq!(header[3], 4, "not a SETTINGS frame");
    let mut settings = vec![0; usize::from(header[2])];
    stream.read_exact(&mut settings).await.unwrap();

    let limit = settings
        .as_chunks::<6>()
        .0
        .iter()
        .find(|setting| setting[..2] == MAX_CONCURRENT_STREAMS)
        .map(|setting| u32::from_be_bytes(setting[2..].try_into().unwrap()));

    assert!(limit.is_some_and(|limit| limit <= 256), "{limit:?}");
    daemon.handle.stop();
}

#[tokio::test]
async fn a_flooded_api_does_not_delay_the_operators() {
    const FLOOD: usize = 5_000;
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state).await;
    let answered = Arc::new(AtomicUsize::new(0));
    let me = this_client().await;
    let mut asked = JoinSet::new();
    for _ in 0..FLOOD {
        let (handle, me, answered) = (daemon.handle.clone(), me.clone(), Arc::clone(&answered));
        asked.spawn(async move {
            let _ = handle.describe(me, "triage".to_owned()).await;
            answered.fetch_add(1, Ordering::Relaxed);
        });
    }
    tokio::task::yield_now().await;

    daemon.handle.call(Call::Ps).await.unwrap();

    let before = answered.load(Ordering::Relaxed);
    assert!(before < FLOOD / 2, "{before} api calls went first");
    asked.join_all().await;
    daemon.handle.stop();
}

#[tokio::test]
async fn one_uid_cannot_take_every_connection_of_a_shared_api() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("api.sock");
    let daemon = start(support::options(state.path()), scripted(Vec::new()).0)
        .await
        .unwrap();
    let shared = shared();
    let limit = shared.api_connections().unwrap();
    let _server = launch_api(daemon.handle.clone(), &socket, &shared)
        .await
        .unwrap();
    let mut held = Vec::new();
    for _ in 0..limit.each {
        held.push(UnixStream::connect(&socket).await.unwrap());
    }
    let is_closed = async |mut stream: UnixStream| {
        let mut greeting = Vec::new();
        tokio::time::timeout(
            Duration::from_millis(300),
            stream.read_to_end(&mut greeting),
        )
        .await
        .is_ok()
    };
    assert!(is_closed(UnixStream::connect(&socket).await.unwrap()).await);
    held.clear();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!is_closed(UnixStream::connect(&socket).await.unwrap()).await);
    daemon.handle.stop();
}

#[test]
fn an_executable_of_another_uid_that_cannot_be_read_is_unknown() {
    let failing = |kind: ErrorKind| move |_: &Path| Err(io::Error::from(kind));
    for kind in [ErrorKind::PermissionDenied, ErrorKind::NotFound] {
        let hidden = identify(1002, DAEMON, 40, failing(kind)).unwrap();
        assert_eq!(
            hidden,
            Client {
                uid: 1002,
                exe: None
            }
        );
    }
    let error = identify(1002, DAEMON, 40, failing(ErrorKind::Other)).unwrap_err();
    assert!(error.contains("process 40"), "{error}");
    let seen = identify(1002, DAEMON, 40, |path| {
        assert_eq!(path, Path::new("/proc/40/exe"));
        Ok("/bin/x".into())
    });
    assert_eq!(seen.unwrap().exe.as_deref(), Some("/bin/x"));
}

#[test]
fn an_executable_of_the_same_uid_that_cannot_be_read_is_refused() {
    for kind in [ErrorKind::PermissionDenied, ErrorKind::NotFound] {
        let error = identify(DAEMON, DAEMON, 40, |_| Err(io::Error::from(kind))).unwrap_err();
        assert!(error.contains("process 40"), "{error}");
        assert!(error.contains("the same user as grusmid"), "{error}");
    }
}

const CONNECT_AND_LEAVE: &str = "import os, socket, sys, time\nclient = socket.socket(socket.AF_UNIX)\nclient.connect(sys.argv[1])\nif os.fork() == 0:\n    while os.path.exists(sys.argv[1]):\n        time.sleep(0.02)\n";

#[tokio::test]
async fn a_peer_that_left_its_connection_to_another_process_is_refused() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("peer.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let mut python = tokio::process::Command::new("python3");
    python.arg("-c").arg(CONNECT_AND_LEAVE).arg(&socket);
    let Ok(mut parent) = python.process_group(0).spawn() else {
        eprintln!("python3 is not installed: the peer was not checked");
        return;
    };
    let group = rustix::process::Pid::from_raw(parent.id().unwrap() as i32).unwrap();
    let (accepted, _) = listener.accept().await.unwrap();
    parent.wait().await.unwrap();

    let refused = peer_client(&accepted).unwrap_err();
    rustix::process::kill_process_group(group, rustix::process::Signal::KILL).unwrap();

    assert!(refused.contains("has ended"), "{refused}");
}

#[test]
fn a_uid_that_cannot_be_translated_is_not_a_client() {
    for uid in [65_534, u32::MAX] {
        let error = identify(uid, DAEMON, 40, |_| Ok("/bin/x".into())).unwrap_err();
        assert!(error.contains(&uid.to_string()), "{error}");
    }
}

#[tokio::test]
async fn a_uid_that_cannot_be_translated_is_never_allowed() {
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state).await;
    install(&daemon.handle).await;
    let allow = Call::Allow {
        program: "triage".to_owned(),
        uid: 65_534,
        exe: None,
        access: Access::Launch,
    };
    let error = daemon.handle.call(allow).await.unwrap_err();
    assert!(error.message.contains("65534"), "{}", error.message);
}

async fn shared_hello(state: &TempDir, uids: &[u32]) -> (Started, impl Fn(&str) -> Launch) {
    let reply = || vec![exit(0, "hi"), exit(0, "hi"), exit(0, "hi")];
    let (cores, _) = scripted(vec![("Program hello, line 4", reply())]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    support::install_program(&daemon.handle, HELLO).await;
    for uid in uids {
        let allow = Call::Allow {
            program: "hello".to_owned(),
            uid: *uid,
            exe: None,
            access: Access::Launch,
        };
        daemon.handle.call(allow).await.unwrap();
    }
    let digest = support::compile(HELLO).unwrap().digest();
    let launch = move |request_id: &str| Launch {
        program: "hello".to_owned(),
        digest: digest.clone(),
        arguments: Arguments::Text([("who".to_owned(), "Ana".to_owned())].into()),
        request_id: request_id.to_owned(),
        public: Vec::new(),
        confidential: Vec::new(),
    };
    (daemon, launch)
}

#[tokio::test]
async fn a_job_belongs_to_the_uid_and_the_executable_that_launched_it() {
    let state = TempDir::new().unwrap();
    let (daemon, launch) = shared_hello(&state, &[1002]).await;
    let client = |uid, exe: Option<&str>| Client {
        uid,
        exe: exe.map(str::to_owned),
    };
    let handle = &daemon.handle;
    let job = handle.launch(client(1002, None), launch("")).await.unwrap();
    assert!(handle.status(client(1002, None), job).await.is_ok());
    assert!(handle.status(client(1002, Some("/x")), job).await.is_err());
    assert!(handle.status(client(1003, None), job).await.is_err());
    let known = handle
        .launch(client(1002, Some("/x")), launch(""))
        .await
        .unwrap();
    assert!(
        handle
            .status(client(1002, Some("/y")), known)
            .await
            .is_err()
    );
    assert!(handle.status(client(1002, None), known).await.is_err());
    assert!(handle.wait(client(1002, None), known).await.is_err());
    assert!(handle.observe(client(1002, None), known).await.is_err());
    assert!(handle.cancel(client(1002, None), known).await.is_err());
}

#[tokio::test]
async fn another_uid_with_the_same_request_id_gets_its_own_job() {
    let state = TempDir::new().unwrap();
    let (daemon, launch) = shared_hello(&state, &[1002, 1003]).await;
    let client = |uid| Client { uid, exe: None };
    let handle = &daemon.handle;
    let first = handle.launch(client(1002), launch("once")).await.unwrap();
    let other = handle.launch(client(1003), launch("once")).await.unwrap();
    let again = handle.launch(client(1002), launch("once")).await.unwrap();
    assert_ne!(first, other);
    assert_eq!(first, again);
}
