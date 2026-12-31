mod support;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

use clap::Parser;
use grusmi_abi::control::{Access, Call, Client, JobEvent};
use grusmi_abi::control::{
    METHOD_NOT_FOUND, NOT_OPERATOR, Outcome, PARSE_ERROR, Request, ServerLine, WatchEvent,
};
use grusmi_abi::{LogLine, from_jsonl};
use grusmi_cli::{Cli, Context, Failure, execute};
use grusmi_runtime::OperatorsFile;
use grusmid::{Arguments, Launch, Operators, check_socket, launch};
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType, connect, socket_with};
use serde_json::{Value, json};
use support::{calls, options, scripted, with_files};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

async fn grusmi(args: &[&str], socket: &Path) -> (Result<u8, Failure>, String) {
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

async fn submit(socket: &Path, name: &str, can: &str, instruction: &str) -> String {
    let source = support::task(name, can, instruction);
    let file = socket.with_file_name(format!("{name}.grus"));
    fs::write(&file, &source).unwrap();
    let path = file.to_str().unwrap();
    let (_, checked) = grusmi(&["program", "install", path, "--dry-run", "--json"], socket).await;
    let checked: serde_json::Value = serde_json::from_str(&checked).unwrap();
    let digest = checked["digest"].as_str().unwrap();
    let (result, out) = grusmi(&["run", path, "--digest", digest, "--detach"], socket).await;
    assert_eq!(result, Ok(0), "{out}");
    out
}

async fn answer(socket: &Path, question: &str, text: &str) -> Result<u8, Failure> {
    let id = grusmi_abi::inbox::question_id(grusmi_abi::JobId(1), grusmi_abi::Pid(0), question);
    grusmi(&["inbox", "answer", &id, text], socket).await.0
}

async fn wait_for(socket: &Path, text: &str) {
    for _ in 0..500 {
        if grusmi(&["ps"], socket).await.1.contains(text) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("ps never showed `{text}`");
}

#[tokio::test]
async fn the_job_commands_work_over_the_socket() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let ask = calls(
        0,
        vec![("sys_request_human", json!({ "question": "Which file?" }))],
    );
    let write = calls(
        1,
        vec![(
            "fs.write",
            json!({ "path": "notes.txt", "content": "fixed\n" }),
        )],
    );
    let exit = calls(2, vec![("sys_exit", json!({ "result": "fixed" }))]);
    let (cores, _) = scripted(vec![
        ("Consult", vec![ask, write, exit]),
        ("Stuck", Vec::new()),
    ]);
    let service = launch(with_files(&state, ""), &socket, cores)
        .await
        .unwrap();
    let out = submit(
        &socket,
        "ask",
        "fs.write, sys_request_human",
        "Consult first",
    )
    .await;
    assert!(out.contains("job 1 started"), "{out}");
    wait_for(&socket, "asks: Which file?").await;
    let attach = tokio::spawn({
        let socket = socket.clone();
        async move { grusmi(&["job", "watch", "1"], &socket).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(answer(&socket, "Which file?", "notes.txt").await, Ok(0));
    let (result, out) = attach.await.unwrap();
    assert_eq!(result, Ok(0), "{out}");
    assert!(out.contains("tool fs.write started"), "{out}");
    assert!(out.contains("job 1: done"), "{out}");
    let (result, out) = grusmi(&["job", "trace", "1", "--raw"], &socket).await;
    assert_eq!(result, Ok(0));
    let lines = from_jsonl(&out).unwrap();
    assert!(matches!(lines[0], LogLine::Header { .. }));
    assert!(lines.len() > 10);
    let out = submit(&socket, "stuck", "", "Stuck model").await;
    assert!(out.contains("job 2 started"), "{out}");
    assert_eq!(grusmi(&["job", "kill", "2"], &socket).await.0, Ok(0));
    let (result, out) = grusmi(&["job", "watch", "2"], &socket).await;
    assert_eq!(result, Ok(1));
    assert!(out.contains("job 2: killed"), "{out}");
    let (_, out) = grusmi(&["ps"], &socket).await;
    assert!(out.contains("done") && out.contains("killed"), "{out}");
    service.stop().await.unwrap();
    assert!(!socket.exists());
}

#[tokio::test]
async fn a_second_daemon_on_a_live_socket_refuses_to_start() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let (cores, _) = scripted(Vec::new());
    let _first = launch(options(state.path()), &socket, cores).await.unwrap();
    let other = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let error = launch(options(other.path()), &socket, cores)
        .await
        .err()
        .unwrap();
    assert!(error.contains("another grusmid"), "{error}");
}

#[tokio::test]
async fn a_stale_socket_is_replaced_and_the_new_one_is_private() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("run").join("grusmi.sock");
    fs::create_dir_all(socket.parent().unwrap()).unwrap();
    drop(std::os::unix::net::UnixDatagram::bind(&socket).unwrap());
    let (cores, _) = scripted(Vec::new());
    let _service = launch(options(state.path()), &socket, cores).await.unwrap();
    let mode = fs::metadata(&socket).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let (code, out) = grusmi(&["ps"], &socket).await;
    assert_eq!(code, Ok(0));
    assert!(out.starts_with("no jobs\n\nCORE "), "{out}");
    assert!(
        out.lines()
            .any(|line| line.split_whitespace().collect::<Vec<_>>()
                == ["ollama-small", "small", "online", "0/1", "32768", "0"]),
        "{out}"
    );
}

#[tokio::test]
async fn malformed_lines_get_json_rpc_errors_and_keep_the_connection() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let (cores, _) = scripted(Vec::new());
    let _service = launch(options(state.path()), &socket, cores).await.unwrap();
    let stream = UnixStream::connect(&socket).await.unwrap();
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    let mut code_of = async |line: &str| {
        writer
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        let answer = lines.next_line().await.unwrap().unwrap();
        match ServerLine::parse(&answer).unwrap() {
            ServerLine::Response(response) => match response.outcome {
                Outcome::Error(error) => error.code,
                Outcome::Result(value) => panic!("unexpected result {value}"),
            },
            ServerLine::Event(event) => panic!("unexpected event {event:?}"),
            ServerLine::Watch(event) => panic!("unexpected watch event {event:?}"),
        }
    };
    assert_eq!(code_of("{ nope").await, PARSE_ERROR);
    assert_eq!(
        code_of(r#"{"jsonrpc":"2.0","id":2,"method":"top"}"#).await,
        METHOD_NOT_FOUND
    );
}

#[tokio::test]
async fn a_second_daemon_on_the_same_state_refuses_and_leaves_no_socket() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let first = state.path().join("first.sock");
    let _service = launch(options(state.path()), &first, cores).await.unwrap();
    let second = state.path().join("second.sock");
    let (cores, _) = scripted(Vec::new());
    let error = launch(options(state.path()), &second, cores)
        .await
        .err()
        .unwrap();
    assert!(error.contains("in use"), "{error}");
    assert!(!second.exists());
}

#[tokio::test]
async fn a_socket_path_that_is_too_long_is_reported() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join(format!("{}.sock", "x".repeat(120)));
    let (cores, _) = scripted(Vec::new());
    let error = launch(options(state.path()), &socket, cores)
        .await
        .err()
        .unwrap();
    assert!(error.contains("cannot listen"), "{error}");
}

#[tokio::test]
async fn a_client_leaving_during_attach_does_not_disturb_the_job() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let ask = calls(
        0,
        vec![("sys_request_human", json!({ "question": "Which file?" }))],
    );
    let exit = calls(1, vec![("sys_exit", json!({ "result": "ok" }))]);
    let (cores, _) = scripted(vec![("Consult", vec![ask, exit])]);
    let _service = launch(options(state.path()), &socket, cores).await.unwrap();
    submit(&socket, "ask", "sys_request_human", "Consult first").await;
    wait_for(&socket, "asks: Which file?").await;
    let mut stream = UnixStream::connect(&socket).await.unwrap();
    stream
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"attach\",\"params\":{\"job\":1}}\n")
        .await
        .unwrap();
    drop(stream);
    assert_eq!(answer(&socket, "Which file?", "notes.txt").await, Ok(0));
    wait_for(&socket, "done").await;
}

#[tokio::test]
async fn stop_returns_while_a_client_is_attached() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let (cores, _) = scripted(vec![("Stuck", Vec::new())]);
    let service = launch(options(state.path()), &socket, cores).await.unwrap();
    submit(&socket, "stuck", "", "Stuck model").await;
    let mut stream = UnixStream::connect(&socket).await.unwrap();
    stream
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"attach\",\"params\":{\"job\":1}}\n")
        .await
        .unwrap();
    let _idle = UnixStream::connect(&socket).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let stopped = tokio::time::timeout(Duration::from_secs(3), service.stop()).await;
    assert_eq!(stopped, Ok(Ok(())));
    assert!(!socket.exists());
}

#[tokio::test]
async fn a_regular_file_given_as_socket_is_left_alone() {
    let state = TempDir::new().unwrap();
    let notes = state.path().join("notes.txt");
    fs::write(&notes, "keep me").unwrap();
    let (cores, _) = scripted(Vec::new());
    let error = launch(options(state.path()), &notes, cores)
        .await
        .err()
        .unwrap();
    assert!(error.contains("not a socket"), "{error}");
    assert_eq!(fs::read_to_string(&notes).unwrap(), "keep me");
}

#[tokio::test]
async fn watch_streams_events_over_the_socket() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let exit = calls(0, vec![("sys_exit", json!({ "result": "done" }))]);
    let (cores, _) = scripted(vec![("Quick", vec![exit])]);
    let service = launch(options(state.path()), &socket, cores).await.unwrap();
    let stream = UnixStream::connect(&socket).await.unwrap();
    let (reader, mut writer) = stream.into_split();
    writer
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"watch\"}\n")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    submit(&socket, "quick", "", "Quick job").await;
    let mut lines = BufReader::new(reader).lines();
    let mut seen = Vec::new();
    while !seen
        .iter()
        .any(|event| matches!(event, WatchEvent::Finished { .. }))
    {
        let line = tokio::time::timeout(Duration::from_secs(20), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let ServerLine::Watch(event) = ServerLine::parse(&line).unwrap() else {
            panic!("not a watch event: {line}");
        };
        seen.push(event);
    }
    assert!(matches!(seen[0], WatchEvent::Admitted { .. }), "{seen:?}");
    service.stop().await.unwrap();
}

#[tokio::test]
async fn attaching_to_a_finished_job_replays_every_instruction_then_the_summary() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let (cores, _) = scripted(vec![
        (
            "Program two, line 3",
            vec![calls(0, vec![("sys_exit", json!({ "result": "hi" }))])],
        ),
        (
            "Program two, line 4",
            vec![calls(0, vec![("sys_exit", json!({ "result": "bye" }))])],
        ),
    ]);
    let service = launch(options(state.path()), &socket, cores).await.unwrap();
    let handle = &service.handle;
    let installed = support::install_program(
        handle,
        "Program two\n\nSay hello\nSay goodbye, into b\nReturn b\n",
    )
    .await;
    let caller = Client {
        uid: 1000,
        exe: Some("/usr/bin/caller".to_owned()),
    };
    handle
        .call(Call::Allow {
            program: "two".to_owned(),
            uid: caller.uid,
            exe: caller.exe.clone(),
            access: Access::Launch,
        })
        .await
        .unwrap();
    let job = handle
        .launch(
            caller.clone(),
            Launch {
                program: "two".to_owned(),
                digest: installed.digest,
                arguments: Arguments::Text(Default::default()),
                request_id: String::new(),
                public: Vec::new(),
                confidential: Vec::new(),
            },
        )
        .await
        .unwrap();
    support::finished(handle.wait(caller, job).await.unwrap()).await;

    let stream = UnixStream::connect(&socket).await.unwrap();
    let (reader, mut writer) = stream.into_split();
    writer
        .write_all(
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"attach\",\"params\":{{\"job\":{}}}}}\n",
                job.0
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut lines = BufReader::new(reader).lines();
    let mut steps = Vec::new();
    loop {
        let line = tokio::time::timeout(Duration::from_secs(20), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        match ServerLine::parse(&line).unwrap() {
            ServerLine::Event(placed) => match placed.event {
                JobEvent::InstructionStarted { line, .. } => steps.push(format!("start L{line}")),
                JobEvent::InstructionEnded { line, .. } => steps.push(format!("end L{line}")),
                _ => {}
            },
            ServerLine::Response(response) => {
                assert!(matches!(response.outcome, Outcome::Result(_)));
                break;
            }
            ServerLine::Watch(event) => panic!("unexpected watch event {event:?}"),
        }
    }
    assert_eq!(steps, ["start L3", "end L3", "start L4", "end L4"]);
}

fn guarded(state: &Path) -> (grusmid::DaemonOptions, u32) {
    let uid = fs::metadata("/proc/self").unwrap().uid();
    let mut options = options(state);
    options.file.operators = Some(OperatorsFile {
        uids: vec![uid + 1],
        group: None,
    });
    (options, uid)
}

async fn everything_said_to(socket: &Path, sent: &str) -> String {
    let mut stream = UnixStream::connect(socket).await.unwrap();
    let _ = stream.write_all(sent.as_bytes()).await;
    let mut received = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buffer))
            .await
            .expect("the connection stayed open");
        match read {
            Ok(0) | Err(_) => return String::from_utf8(received).unwrap(),
            Ok(count) => received.extend(&buffer[..count]),
        }
    }
}

#[tokio::test]
async fn a_stranger_gets_one_refusal_and_the_connection_closes() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let (options, uid) = guarded(state.path());
    let service = launch(options, &socket, scripted(Vec::new()).0)
        .await
        .unwrap();
    let ps = format!(
        "{}\n",
        Request {
            id: 7,
            call: Call::Ps
        }
        .to_line()
    );
    let silent = everything_said_to(&socket, "").await;
    for sent in [ps.as_str(), "{ broken\n", &"x".repeat(1 << 20)] {
        assert_eq!(everything_said_to(&socket, sent).await, silent);
    }
    let ServerLine::Response(response) = ServerLine::parse(silent.trim_end()).unwrap() else {
        panic!("not a response: {silent}");
    };
    assert_eq!(response.id, Value::Null);
    let Outcome::Error(error) = response.outcome else {
        panic!("not an error: {silent}");
    };
    assert_eq!(error.code, NOT_OPERATOR);
    assert_eq!(
        error.message,
        format!(
            "uid {uid} is not an operator of this grusmid, so it cannot approve, install or control jobs"
        )
    );
    let (result, _) = grusmi(&["ps"], &socket).await;
    assert_eq!(
        result.unwrap_err().code,
        grusmi_cli::ErrorCode::SocketDenied
    );
    service.stop().await.unwrap();
}

#[tokio::test]
async fn a_refused_connection_never_reaches_the_daemon() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let (options, _) = guarded(state.path());
    let service = launch(options, &socket, scripted(Vec::new()).0)
        .await
        .unwrap();
    let install = Request {
        id: 1,
        call: Call::ProgramInstall {
            source: "Program two\n\nSay hello, into a\nReturn a\n".to_owned(),
            approve: None,
            parts: BTreeMap::new(),
        },
    };
    everything_said_to(&socket, &format!("{}\n", install.to_line())).await;
    assert_eq!(
        service.handle.call(Call::Programs).await.unwrap(),
        json!([])
    );
    service.stop().await.unwrap();
}

const PATIENCE: Duration = Duration::from_millis(300);

#[tokio::test]
async fn a_daemon_that_refuses_the_caller_still_answers() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let service = launch(options(state.path()), &socket, scripted(Vec::new()).0)
        .await
        .unwrap();
    assert_eq!(check_socket(&socket, PATIENCE).await, Ok(()));
    service.stop().await.unwrap();
    let (options, _) = guarded(state.path());
    let service = launch(options, &socket, scripted(Vec::new()).0)
        .await
        .unwrap();
    assert_eq!(check_socket(&socket, PATIENCE).await, Ok(()));
    service.stop().await.unwrap();
}

#[tokio::test]
async fn a_socket_without_a_daemon_that_answers_does_not_pass() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    assert!(check_socket(&socket, PATIENCE).await.is_err());
    let _listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let error = check_socket(&socket, PATIENCE).await.unwrap_err();
    assert!(error.contains("does not answer"), "{error}");
}

#[tokio::test]
async fn one_operator_cannot_take_every_connection_of_a_shared_socket() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let (mut options, uid) = guarded(state.path());
    options.file.operators.as_mut().unwrap().uids = vec![uid];
    let limit = Operators::configured(options.file.operators.as_ref())
        .unwrap()
        .control_connections()
        .unwrap();
    let service = launch(options, &socket, scripted(Vec::new()).0)
        .await
        .unwrap();
    let mut held = Vec::new();
    for _ in 0..limit.each {
        held.push(UnixStream::connect(&socket).await.unwrap());
        if held.len() % 32 == 0 {
            check_socket(&socket, Duration::from_secs(5)).await.unwrap();
        }
    }
    tokio::time::sleep(Duration::from_millis(200)).await;

    let refused = everything_said_to(&socket, "").await;

    assert!(refused.contains("too many connections"), "{refused}");
    held.truncate(1);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(grusmi(&["ps"], &socket).await.0, Ok(0));
    service.stop().await.unwrap();
}

#[tokio::test]
async fn many_refusals_write_one_audit_line() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let (options, uid) = guarded(state.path());
    let service = launch(options, &socket, scripted(Vec::new()).0)
        .await
        .unwrap();
    for _ in 0..20 {
        everything_said_to(&socket, "").await;
    }
    service.stop().await.unwrap();
    let audit = fs::read_to_string(state.path().join("drivers/audit.jsonl")).unwrap();
    let refusals: Vec<Value> = audit
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|line: &Value| line["event"] == "refused")
        .collect();
    assert_eq!(refusals.len(), 1, "{audit}");
    assert_eq!(refusals[0]["client"]["uid"], json!(uid));
}

const HIDDEN_CLIENT: &str = "import ctypes, socket, sys\nctypes.CDLL(None).prctl(4, 0, 0, 0, 0)\nclient = socket.socket(socket.AF_UNIX)\nclient.connect(sys.argv[1])\ntry:\n    client.sendall(b'{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ps\"}\\n')\nexcept BrokenPipeError:\n    pass\nprint(client.recv(65536).decode())\n";

#[tokio::test]
async fn a_process_of_the_same_user_that_hides_itself_is_refused() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let service = launch(options(state.path()), &socket, scripted(Vec::new()).0)
        .await
        .unwrap();
    let mut python = tokio::process::Command::new("python3");
    python.arg("-c").arg(HIDDEN_CLIENT).arg(&socket);
    let Ok(ran) = python.output().await else {
        eprintln!("python3 is not installed: the hidden client was not checked");
        return;
    };
    let printed = String::from_utf8_lossy(&ran.stdout);
    assert!(printed.contains("cannot identify the client"), "{ran:?}");
    assert!(printed.contains("same user as grusmid"), "{printed}");
    assert!(!printed.contains("\"result\""), "{printed}");
    service.stop().await.unwrap();
}

#[tokio::test]
async fn a_busy_socket_is_not_taken_over() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let busy = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    rustix::net::listen(&busy, 1).unwrap();
    let address = SocketAddrUnix::new(&socket).unwrap();
    let knock = || {
        let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
        let client = socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None).unwrap();
        connect(&client, &address).map(|()| client)
    };
    let _waiting: Vec<_> = std::iter::from_fn(|| knock().ok()).collect();

    let (cores, _) = scripted(vec![]);
    let refused = launch(options(state.path()), &socket, cores).await.err();

    assert!(refused.unwrap().contains("another grusmid is listening"));
    assert!(socket.exists());
}

#[tokio::test]
async fn a_request_without_an_end_is_refused_and_only_closes_its_connection() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let (cores, _) = scripted(Vec::new());
    let service = launch(options(state.path()), &socket, cores).await.unwrap();
    let (reader, mut writer) = UnixStream::connect(&socket).await.unwrap().into_split();
    let flood = tokio::spawn(async move {
        let chunk = vec![b'x'; 1 << 20];
        for _ in 0..200 {
            if writer.write_all(&chunk).await.is_err() {
                return true;
            }
        }
        false
    });
    let line = BufReader::new(reader)
        .lines()
        .next_line()
        .await
        .unwrap()
        .unwrap();
    let ServerLine::Response(response) = ServerLine::parse(&line).unwrap() else {
        panic!("{line}");
    };
    let Outcome::Error(error) = response.outcome else {
        panic!("{line}");
    };
    assert!(
        error.message.starts_with("a request takes at most"),
        "{error:?}"
    );
    assert!(flood.await.unwrap(), "the daemon read everything");
    assert_eq!(grusmi(&["ps"], &socket).await.0, Ok(0));
    service.stop().await.unwrap();
}
