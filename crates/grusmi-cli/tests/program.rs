use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, Cursor, Read};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;

use clap::Parser;
use grusmi_abi::control::{
    Access, Call, Client, DIGEST_MISMATCH, Installed, NO_NODE, NOT_FOUND, NoteRow, ProgramRow,
    ProgramState, REJECTED, Request, Response, RpcError,
};
use grusmi_abi::review::{CommandTerms, CopyTerms, Review, Through, review};
use grusmi_abi::schedule::Pausing;
use grusmi_abi::unvisited::{Unvisited, Way};
use grusmi_abi::{JobId, NodeIdentity, Permission, Pid};
use grusmi_cli::{Cli, Context, ErrorCode, Failure, execute};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::task::JoinHandle;

const SOURCE: &str = "Program notes\nInput day: a day, as a file name\n\nRead welcome.txt, into t\nSave {t} to notes/{day}\nSave {t} to notes/{day}\nReturn t\n";

fn digest() -> String {
    "ab12".repeat(16)
}

fn permission(can: &str, lines: &[u32]) -> Permission {
    Permission {
        can: can.to_owned(),
        lines: lines.to_vec(),
        repeats: Vec::new(),
    }
}

const PERMISSIONS: &str =
    "    fs.read in welcome.txt  line 4\n    fs.write in notes/      lines 5, 6\n";

fn installed(state: ProgramState) -> Installed {
    Installed {
        name: "notes".to_owned(),
        digest: digest(),
        can: vec![
            "fs.read in welcome.txt".to_owned(),
            "fs.write in notes/".to_owned(),
        ],
        permissions: vec![
            permission("fs.read in welcome.txt", &[4]),
            permission("fs.write in notes/", &[5, 6]),
        ],
        state,
        request: match state {
            ProgramState::Pending => Some(format!("program-notes-{}", &digest()[..12])),
            _ => None,
        },
        previous_can: match state {
            ProgramState::Pending => Some(vec!["fs.write".to_owned()]),
            _ => None,
        },
        pending_digest: None,
        unoffered: Vec::new(),
        review: None,
        previous_review: None,
        pauses: Vec::new(),
    }
}

fn fake(
    socket: &Path,
    answer: impl Fn(&Request) -> Vec<String> + Send + 'static,
) -> JoinHandle<Vec<Call>> {
    let listener = UnixListener::bind(socket).unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let mut seen = Vec::new();
        while let Ok(Some(line)) = lines.next_line().await {
            let request = Request::parse(&line).unwrap();
            for reply in answer(&request) {
                writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
            }
            seen.push(request.call);
        }
        seen
    })
}

fn installer(socket: &Path) -> JoinHandle<Vec<Call>> {
    fake(socket, |request| {
        let reply = match &request.call {
            Call::ProgramInstall { approve: None, .. } => {
                Response::result(request.id, json!(installed(ProgramState::Pending)))
            }
            Call::ProgramInstall {
                approve: Some(given),
                ..
            } if *given == digest() => {
                Response::result(request.id, json!(installed(ProgramState::Approved)))
            }
            Call::ProgramInstall { .. } => Response::error(
                json!(request.id),
                RpcError::new(DIGEST_MISMATCH, "program `notes` is at another digest"),
            ),
            _ => Response::result(request.id, json!({})),
        };
        vec![reply.to_line()]
    })
}

struct Untouchable;

impl Read for Untouchable {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        panic!("grusmi read the input");
    }
}

impl BufRead for Untouchable {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        panic!("grusmi read the input");
    }

    fn consume(&mut self, _: usize) {}
}

async fn run_on(
    args: &[&str],
    socket: &Path,
    terminal: bool,
    input: &mut (dyn BufRead + Send),
) -> (Result<u8, Failure>, String) {
    let cli = Cli::try_parse_from(std::iter::once("grusmi").chain(args.iter().copied())).unwrap();
    let mut out = Vec::new();
    let context = Context {
        environment: grusmi_cli::Environment::default(),
        answers: None,
        socket: socket.to_path_buf(),
        json: cli.json,
        terminal,
        display: wide(),
        input,
    };
    let result = execute(cli.command, context, &mut out, &mut io::sink()).await;
    (result, String::from_utf8(out).unwrap())
}

async fn run(args: &[&str], socket: &Path) -> (Result<u8, Failure>, String) {
    run_on(args, socket, false, &mut Untouchable).await
}

fn source(dir: &TempDir) -> String {
    let file = dir.path().join("notes.grus");
    fs::write(&file, SOURCE).unwrap();
    file.to_str().unwrap().to_owned()
}

#[tokio::test]
async fn install_without_a_terminal_leaves_it_pending_and_exits_with_three() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = source(&dir);
    let server = installer(&socket);

    let (result, _) = run(&["program", "install", &file], &socket).await;

    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::PendingApproval);
    assert_eq!(failure.code.exit(), 3);
    assert_eq!(failure.data["digest"], json!(digest()));
    assert_eq!(failure.data["kind"], json!("program"));
    assert_eq!(failure.data["name"], json!("notes"));
    assert_eq!(
        failure.hint.as_deref(),
        Some(
            format!(
                "approve with: grusmi program install {file} --digest {}",
                digest()
            )
            .as_str()
        )
    );
    assert_eq!(
        server.await.unwrap(),
        vec![Call::ProgramInstall {
            source: SOURCE.to_owned(),
            approve: None,
            parts: BTreeMap::new(),
        }]
    );
}

#[tokio::test]
async fn install_with_the_digest_sends_it_in_the_same_call() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = source(&dir);
    let server = installer(&socket);

    let (result, out) = run(
        &["program", "install", &file, "--digest", &digest()],
        &socket,
    )
    .await;

    assert_eq!(result, Ok(0), "{out}");
    assert!(
        out.contains("next: grusmi program allow notes --exe"),
        "{out}"
    );
    assert_eq!(
        server.await.unwrap(),
        vec![Call::ProgramInstall {
            source: SOURCE.to_owned(),
            approve: Some(digest()),
            parts: BTreeMap::new(),
        }]
    );
}

#[tokio::test]
async fn install_on_a_terminal_shows_the_scopes_and_approves_the_shown_digest() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = source(&dir);
    let server = installer(&socket);
    let mut input = Cursor::new(b"y\n".to_vec());

    let (result, out) = run_on(&["program", "install", &file], &socket, true, &mut input).await;

    assert_eq!(result, Ok(0), "{out}");
    assert!(out.contains("fs.write in notes/"), "{out}");
    assert!(out.contains(PERMISSIONS), "{out}");
    assert!(out.contains("+ fs.write in notes/"), "{out}");
    assert!(out.contains("- fs.write"), "{out}");
    assert!(out.contains("[y/N]"), "{out}");
    assert!(out.contains(&digest()[..12]), "{out}");
    assert_eq!(
        server.await.unwrap(),
        vec![
            Call::ProgramInstall {
                source: SOURCE.to_owned(),
                approve: None,
                parts: BTreeMap::new(),
            },
            Call::RequestApprove {
                id: format!("program-notes-{}", &digest()[..12]),
                digest: digest(),
            },
        ]
    );
}

#[tokio::test]
async fn declining_on_a_terminal_leaves_it_pending() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = source(&dir);
    let server = installer(&socket);
    let mut input = Cursor::new(b"n\n".to_vec());

    let (result, _) = run_on(&["program", "install", &file], &socket, true, &mut input).await;

    assert_eq!(result.unwrap_err().code, ErrorCode::PendingApproval);
    assert!(
        server
            .await
            .unwrap()
            .iter()
            .all(|call| !matches!(call, Call::RequestApprove { .. }))
    );
}

#[tokio::test]
async fn json_never_prompts_even_on_a_terminal() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = source(&dir);
    let _server = installer(&socket);

    let (result, out) = run_on(
        &["--json", "program", "install", &file],
        &socket,
        true,
        &mut Untouchable,
    )
    .await;

    let failure = result.unwrap_err();
    assert_eq!(failure.code.exit(), 3);
    assert!(out.is_empty(), "{out}");
    let printed = Value::Object(failure.to_json());
    assert_eq!(printed["error"]["code"], json!("E_PENDING_APPROVAL"));
    assert_eq!(printed["error"]["digest"], json!(digest()));
}

#[tokio::test]
async fn an_approved_install_prints_one_json_object() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = source(&dir);
    let _server = installer(&socket);

    let (result, out) = run(
        &["--json", "program", "install", &file, "--digest", &digest()],
        &socket,
    )
    .await;

    assert_eq!(result, Ok(0));
    let printed: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(printed["schema"], json!(1));
    assert_eq!(printed["kind"], json!("program"));
    assert_eq!(printed["name"], json!("notes"));
    assert_eq!(printed["state"], json!("approved"));
    assert_eq!(printed["digest"], json!(digest()));
    assert_eq!(printed["can"][1], json!("fs.write in notes/"));
}

fn update_digest() -> String {
    "cd34".repeat(16)
}

fn approved_with_an_update(socket: &Path) -> JoinHandle<Vec<Call>> {
    fake(socket, |request| {
        let answer = Installed {
            pending_digest: Some(update_digest()),
            ..installed(ProgramState::Approved)
        };
        vec![Response::result(request.id, json!(answer)).to_line()]
    })
}

#[tokio::test]
async fn reinstalling_the_approved_version_says_a_pending_update_remains() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = source(&dir);
    let _server = approved_with_an_update(&socket);

    let (result, out) = run(&["program", "install", &file], &socket).await;

    assert_eq!(result, Ok(0), "{out}");
    assert!(out.contains("program notes is already approved"), "{out}");
    assert!(
        out.contains(&format!(
            "a pending update at digest {} still waits for approval",
            update_digest()
        )),
        "{out}"
    );
}

#[tokio::test]
async fn the_json_of_an_approved_install_carries_the_pending_update() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = source(&dir);
    let _server = approved_with_an_update(&socket);

    let (result, out) = run(&["--json", "program", "install", &file], &socket).await;

    assert_eq!(result, Ok(0), "{out}");
    let printed: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(printed["state"], json!("approved"));
    assert_eq!(printed["pending_update"], json!(update_digest()));
}

#[tokio::test]
async fn a_digest_mismatch_is_a_usage_error() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = source(&dir);
    let _server = installer(&socket);

    let (result, _) = run(
        &["program", "install", &file, "--digest", &"0".repeat(64)],
        &socket,
    )
    .await;

    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::Usage);
    assert_eq!(failure.code.exit(), 2);
}

#[tokio::test]
async fn the_missing_shares_arrive_ready_to_copy() {
    let shares = "Share a/ with ana@example.com\nShare b/ with ana@example.com";
    let message = format!(
        "line 4 sends a/ to ana@example.com\nline 5 sends b/ to ana@example.com\nadd:\n{shares}"
    );
    for extra in [None, Some("--dry-run")] {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("grusmi.sock");
        let file = source(&dir);
        let sent = message.clone();
        let _server = fake(&socket, move |request| {
            let error = RpcError::new(REJECTED, sent.clone());
            vec![Response::error(json!(request.id), error).to_line()]
        });
        let args: Vec<&str> = ["program", "install", &file]
            .into_iter()
            .chain(extra)
            .collect();

        let (result, _) = run(&args, &socket).await;

        let failure = result.unwrap_err();
        assert_eq!(failure.code, ErrorCode::Daemon);
        let text = failure.to_text();
        assert!(text.contains(&format!("\nadd:\n{shares}")), "{text}");
        let printed = Value::Object(failure.to_json());
        assert_eq!(printed["error"]["code"], "E_DAEMON");
        assert_eq!(printed["error"]["message"], message);
    }
}

#[tokio::test]
async fn a_missing_file_node_is_e_no_node() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = source(&dir);
    let _server = fake(&socket, |request| {
        let error = RpcError::new(
            NO_NODE,
            "`fs.write in notes/` needs a file node that provides `fs.write`",
        );
        vec![Response::error(json!(request.id), error).to_line()]
    });

    let (result, _) = run(&["program", "install", &file], &socket).await;

    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::NoNode);
    assert_eq!(failure.code.exit(), 1);
}

#[tokio::test]
async fn install_reports_a_missing_file_without_calling_the_daemon() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let server = fake(&socket, |request| {
        vec![Response::result(request.id, json!({})).to_line()]
    });
    let missing = dir.path().join("missing.grus");

    let (result, _) = run(&["program", "install", missing.to_str().unwrap()], &socket).await;

    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::Usage);
    assert!(
        failure.message.contains("missing.grus"),
        "{}",
        failure.message
    );
    drop(tokio::net::UnixStream::connect(&socket).await.unwrap());
    assert!(server.await.unwrap().is_empty());
}

fn rows() -> Vec<ProgramRow> {
    vec![
        ProgramRow {
            name: "notes".to_owned(),
            goal: None,
            inputs: Vec::new(),
            digest: digest(),
            can: vec!["fs.write in notes/".to_owned()],
            permissions: vec![permission("fs.write in notes/", &[5])],
            allowed: vec![Client {
                uid: 1000,
                exe: Some("/usr/bin/caller".to_owned()),
            }],
            readers: Vec::new(),
            state: ProgramState::Approved,
            problem: None,
            review: None,
            pauses: Vec::new(),
        },
        ProgramRow {
            name: "notes".to_owned(),
            goal: None,
            inputs: Vec::new(),
            digest: "cd34".repeat(16),
            can: vec!["fs.write in notes/".to_owned(), "http.get".to_owned()],
            permissions: Vec::new(),
            allowed: Vec::new(),
            readers: Vec::new(),
            state: ProgramState::Pending,
            problem: None,
            review: None,
            pauses: Vec::new(),
        },
        ProgramRow {
            name: "triage".to_owned(),
            goal: None,
            inputs: Vec::new(),
            digest: String::new(),
            can: Vec::new(),
            permissions: Vec::new(),
            allowed: Vec::new(),
            readers: Vec::new(),
            state: ProgramState::Stale,
            problem: Some("program triage was compiled with format 1; reinstall it".to_owned()),
            review: None,
            pauses: Vec::new(),
        },
    ]
}

fn lister(socket: &Path) -> JoinHandle<Vec<Call>> {
    fake(socket, |request| {
        vec![Response::result(request.id, json!(rows())).to_line()]
    })
}

#[tokio::test]
async fn program_list_shows_pending_and_stale_rows() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let server = lister(&socket);

    let (result, out) = run(&["program", "list"], &socket).await;

    assert_eq!(result, Ok(0));
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].starts_with("NAME"), "{out}");
    for header in ["STATE", "DIGEST", "CAN", "ALLOWED"] {
        assert!(lines[0].contains(header), "{out}");
    }
    assert!(
        lines[1].contains("approved") && lines[1].contains("1000:/usr/bin/caller"),
        "{out}"
    );
    assert!(
        lines[2].contains("pending") && lines[2].contains("cd34cd34cd34"),
        "{out}"
    );
    assert!(lines[3].contains("stale"), "{out}");
    assert!(out.contains("reinstall it"), "{out}");
    assert_eq!(server.await.unwrap(), vec![Call::Programs]);
}

#[tokio::test]
async fn program_list_json_carries_every_row() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let _server = lister(&socket);

    let (result, out) = run(&["--json", "program", "list"], &socket).await;

    assert_eq!(result, Ok(0));
    let printed: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(printed["schema"], json!(1));
    assert_eq!(printed["programs"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn program_show_prints_the_approved_and_the_pending_version() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let _server = lister(&socket);

    let (result, out) = run(&["--json", "program", "show", "notes"], &socket).await;

    assert_eq!(result, Ok(0));
    let printed: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(printed["program"]["digest"], json!(digest()));
    assert_eq!(printed["pending"]["digest"], json!("cd34".repeat(16)));
}

#[tokio::test]
async fn program_show_of_an_unknown_program_is_not_found() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let _server = lister(&socket);

    let (result, _) = run(&["program", "show", "missing"], &socket).await;

    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::NotFound);
    assert_eq!(failure.code.exit(), 1);
}

#[tokio::test]
async fn program_allow_sends_the_current_uid_by_default() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let client = dir.path().join("client");
    fs::write(&client, "").unwrap();
    let uid = fs::metadata(&client).unwrap().uid();
    let server = fake(&socket, |request| {
        vec![Response::result(request.id, json!({})).to_line()]
    });

    let (result, out) = run(
        &[
            "program",
            "allow",
            "notes",
            "--exe",
            client.to_str().unwrap(),
        ],
        &socket,
    )
    .await;

    let exe = client.canonicalize().unwrap().display().to_string();
    assert_eq!(result, Ok(0));
    assert_eq!(
        out.trim(),
        format!("notes: allowed uid {uid} running {exe}")
    );
    assert_eq!(
        server.await.unwrap(),
        vec![Call::Allow {
            program: "notes".to_owned(),
            uid,
            exe: Some(exe),
            access: Access::Launch,
        }]
    );
}

#[tokio::test]
async fn program_allow_sends_the_given_uid() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let client = dir.path().join("client");
    fs::write(&client, "").unwrap();
    let server = fake(&socket, |request| {
        vec![Response::result(request.id, json!({})).to_line()]
    });

    let (result, _) = run(
        &[
            "program",
            "allow",
            "notes",
            "--exe",
            client.to_str().unwrap(),
            "--uid",
            "4242",
        ],
        &socket,
    )
    .await;

    assert_eq!(result, Ok(0));
    let Call::Allow { uid, .. } = server.await.unwrap()[0].clone() else {
        panic!("expected an allow call");
    };
    assert_eq!(uid, 4242);
}

#[tokio::test]
async fn program_remove_sends_the_name() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let server = fake(&socket, |request| {
        vec![Response::result(request.id, json!({})).to_line()]
    });

    let (result, out) = run(&["--json", "program", "remove", "notes"], &socket).await;

    assert_eq!(result, Ok(0));
    let printed: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(
        printed["removed"],
        json!({ "kind": "program", "name": "notes" })
    );
    assert_eq!(
        server.await.unwrap(),
        vec![Call::ProgramRemove {
            name: "notes".to_owned(),
        }]
    );
}

#[tokio::test]
async fn removing_an_unknown_program_is_not_found() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let _server = fake(&socket, |request| {
        let error = RpcError::new(NOT_FOUND, "program `ghost` is not installed");
        vec![Response::error(json!(request.id), error).to_line()]
    });

    let (result, _) = run(&["program", "remove", "ghost"], &socket).await;

    assert_eq!(result.unwrap_err().code, ErrorCode::NotFound);
}

async fn allow_reader(options: &[&str]) -> (String, String, Vec<Call>) {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let client = dir.path().join("client");
    fs::write(&client, "").unwrap();
    let server = fake(&socket, |request| {
        vec![Response::result(request.id, json!({})).to_line()]
    });
    let mut arguments = options.to_vec();
    arguments.extend(["program", "allow", "notes", "--uid", "7", "--read", "--exe"]);
    arguments.push(client.to_str().unwrap());

    let (result, out) = run(&arguments, &socket).await;

    assert_eq!(result, Ok(0));
    let exe = client.canonicalize().unwrap().display().to_string();
    (exe, out, server.await.unwrap())
}

#[tokio::test]
async fn program_allow_read_sends_the_describe_access() {
    let (exe, out, calls) = allow_reader(&[]).await;

    assert_eq!(
        out.lines().next(),
        Some(format!("notes: allowed uid 7 running {exe} to describe it").as_str())
    );
    assert_eq!(
        calls,
        vec![Call::Allow {
            program: "notes".to_owned(),
            uid: 7,
            exe: Some(exe),
            access: Access::Describe,
        }]
    );
}

#[tokio::test]
async fn program_allow_read_names_the_access_in_json() {
    let (exe, out, _) = allow_reader(&["--json"]).await;

    let printed: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(
        printed["allowed"],
        json!({
            "program": "notes",
            "client": { "uid": 7, "exe": exe },
            "access": "describe",
        })
    );
}

fn read_row() -> ProgramRow {
    ProgramRow {
        readers: vec![Client {
            uid: 1001,
            exe: Some("/usr/bin/reader".to_owned()),
        }],
        ..rows()[0].clone()
    }
}

#[test]
fn readers_are_told_apart_from_launchers() {
    let table = grusmi_cli::programs_table(&[read_row()]);
    assert!(
        table.contains("1000:/usr/bin/caller, 1001:/usr/bin/reader (describe)"),
        "{table}"
    );
    let text = grusmi_cli::program_text(Some(&read_row()), None, None);
    assert!(text.contains("  allowed: 1000:/usr/bin/caller\n"), "{text}");
    assert!(text.contains("  readers: 1001:/usr/bin/reader"), "{text}");
}

#[tokio::test]
async fn program_allow_can_name_only_a_uid() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let server = fake(&socket, |request| {
        vec![Response::result(request.id, json!({})).to_line()]
    });

    let (result, out) = run(&["program", "allow", "notes", "--uid", "1002"], &socket).await;

    assert_eq!(result, Ok(0));
    assert_eq!(out.trim(), "notes: allowed uid 1002");
    assert_eq!(
        server.await.unwrap(),
        vec![Call::Allow {
            program: "notes".to_owned(),
            uid: 1002,
            exe: None,
            access: Access::Launch,
        }]
    );
}

#[test]
fn allow_needs_an_executable_or_a_uid() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_grusmi"))
        .args(["program", "allow", "notes"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let printed = String::from_utf8_lossy(&output.stderr);
    assert!(
        printed.contains("--exe") && printed.contains("--uid"),
        "{printed}"
    );
}

#[tokio::test]
async fn an_executable_the_daemon_cannot_see_is_warned_about() {
    let warning = "this daemon cannot see which executable uid 7 runs; allow the uid without --exe";
    let (_, out, _) = allow_reader(&[]).await;
    assert!(out.contains(&format!("warning: {warning}")), "{out}");
    let (_, out, _) = allow_reader(&["--json"]).await;
    let printed: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(printed["warnings"], json!([warning]));
}

fn kept(id: &str, program: &str) -> NoteRow {
    NoteRow {
        id: id.to_owned(),
        job: JobId(1),
        pid: Pid(0),
        program: program.to_owned(),
        owner: Some(1000),
        text: "advice".to_owned(),
        replaces: None,
    }
}

#[tokio::test]
async fn removing_a_program_says_its_notes_remain() {
    let see = "grusmi memory list --program keeper\n";
    for (notes, expected) in [
        (
            vec![
                kept("1-0", "keeper"),
                kept("1-1", "keeper"),
                kept("2-0", "other"),
            ],
            format!("program keeper removed\nits 2 notes are kept; see them with: {see}"),
        ),
        (
            vec![kept("1-0", "keeper")],
            format!("program keeper removed\nits 1 note is kept; see it with: {see}"),
        ),
        (
            vec![kept("2-0", "other")],
            "program keeper removed\n".to_owned(),
        ),
    ] {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("grusmi.sock");
        let _server = fake(&socket, move |request| {
            let result = match request.call {
                Call::Notes => json!(notes),
                _ => json!({}),
            };
            vec![Response::result(request.id, result).to_line()]
        });
        let (result, out) = run(&["program", "remove", "keeper"], &socket).await;
        assert_eq!(result, Ok(0));
        assert_eq!(out, expected);
    }
}

fn checker(socket: &Path, answer: Installed) -> JoinHandle<Vec<Call>> {
    fake(socket, move |request| {
        vec![Response::result(request.id, json!(answer)).to_line()]
    })
}

#[tokio::test]
async fn dry_run_never_asks() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = source(&dir);
    let answer = Installed {
        request: None,
        ..installed(ProgramState::Pending)
    };
    let server = checker(&socket, answer);

    let (result, out) = run_on(
        &["program", "install", &file, "--dry-run"],
        &socket,
        true,
        &mut Untouchable,
    )
    .await;

    assert_eq!(result, Ok(0), "{out}");
    assert!(
        out.starts_with("program notes (dry run)\n  digest: ab12"),
        "{out}"
    );
    assert!(out.contains("  + fs.write in notes/"), "{out}");
    assert!(out.contains("  - fs.write\n"), "{out}");
    assert!(out.contains(PERMISSIONS), "{out}");
    assert!(
        out.ends_with(&format!(
            "nothing was installed\nnext: grusmi program install {file}\n"
        )),
        "{out}"
    );
    assert_eq!(
        server.await.unwrap(),
        vec![Call::ProgramCheck {
            source: SOURCE.to_owned(),
            parts: BTreeMap::new(),
        }]
    );
}

#[tokio::test]
async fn dry_run_of_the_approved_version_says_so() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = source(&dir);
    let _server = checker(&socket, installed(ProgramState::Approved));
    let (result, out) = run(&["program", "install", &file, "--dry-run"], &socket).await;
    assert_eq!(result, Ok(0));
    assert!(out.contains("fs.read in welcome.txt"), "{out}");
    assert!(
        out.ends_with("nothing was installed\nalready installed at this digest\n"),
        "{out}"
    );
}

#[tokio::test]
async fn dry_run_names_an_update_that_still_waits() {
    let dir = TempDir::new().unwrap();
    let file = source(&dir);
    let waiting = Installed {
        pending_digest: Some("cd34".repeat(16)),
        ..installed(ProgramState::Approved)
    };
    let socket = dir.path().join("text.sock");
    let _text = checker(&socket, waiting.clone());
    let (_, out) = run(&["program", "install", &file, "--dry-run"], &socket).await;
    let line = format!(
        "a pending update at digest {} still waits for approval",
        "cd34".repeat(16)
    );
    assert!(out.contains(&line), "{out}");
    let socket = dir.path().join("json.sock");
    let _json = checker(&socket, waiting);
    let (_, out) = run(
        &["--json", "program", "install", &file, "--dry-run"],
        &socket,
    )
    .await;
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["pending_update"], "cd34".repeat(16));
}

#[tokio::test]
async fn dry_run_has_a_json_form() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = source(&dir);
    let answer = Installed {
        request: None,
        unoffered: vec!["jira.comment".to_owned()],
        ..installed(ProgramState::Pending)
    };
    let _server = checker(&socket, answer);
    let (result, out) = run(
        &["--json", "program", "install", &file, "--dry-run"],
        &socket,
    )
    .await;
    assert_eq!(result, Ok(0));
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["schema"], 1);
    assert_eq!(value["dry_run"], true);
    assert_eq!(value["kind"], "program");
    assert_eq!(value["name"], "notes");
    assert_eq!(value["state"], "pending");
    assert_eq!(value["digest"], digest());
    assert_eq!(value["can"][1], "fs.write in notes/");
    assert_eq!(value["previous_can"][0], "fs.write");
    assert_eq!(
        value["permissions"][1],
        json!({ "can": "fs.write in notes/", "lines": [5, 6] })
    );
    assert_eq!(value["unoffered"][0], "jira.comment");
}

#[test]
fn dry_run_and_digest_conflict() {
    let error = Cli::try_parse_from([
        "grusmi",
        "program",
        "install",
        "notes.grus",
        "--dry-run",
        "--digest",
        "ab",
    ])
    .unwrap_err();
    assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    assert_eq!(ErrorCode::Usage.exit(), 2);
}

#[tokio::test]
async fn an_operation_without_a_node_is_named_before_and_after_installing() {
    let warning = "warning: no active node offers jira.comment; it counts as able to commit and to send data out, and a step that uses it will fail";
    let missing = |state| Installed {
        unoffered: vec!["jira.comment".to_owned()],
        ..installed(state)
    };
    let dir = TempDir::new().unwrap();
    let file = source(&dir);
    let socket = dir.path().join("dry.sock");
    let _dry = checker(&socket, missing(ProgramState::Pending));
    let (_, out) = run(&["program", "install", &file, "--dry-run"], &socket).await;
    assert!(out.contains(warning), "{out}");
    let socket = dir.path().join("asked.sock");
    let _asked = checker(&socket, missing(ProgramState::Pending));
    let mut input = Cursor::new(b"n\n".to_vec());
    let (_, out) = run_on(&["program", "install", &file], &socket, true, &mut input).await;
    assert!(out.contains(warning), "{out}");
    let socket = dir.path().join("done.sock");
    let _done = checker(&socket, missing(ProgramState::Approved));
    let (result, out) = run(
        &["program", "install", &file, "--digest", &digest()],
        &socket,
    )
    .await;
    assert_eq!(result, Ok(0));
    assert!(out.contains(warning), "{out}");
}

#[tokio::test]
async fn the_schedules_that_an_update_pauses_are_named_before_and_after_approving_it() {
    let warning = "warning: this version pauses schedule `rain`: `notes` now asks for input `day`";
    let pausing = |state| Installed {
        pauses: vec![Pausing {
            schedule: "rain".to_owned(),
            reason: "`notes` now asks for input `day`".to_owned(),
        }],
        ..installed(state)
    };
    let dir = TempDir::new().unwrap();
    let file = source(&dir);
    let socket = dir.path().join("dry.sock");
    let _dry = checker(&socket, pausing(ProgramState::Pending));
    let (_, out) = run(&["program", "install", &file, "--dry-run"], &socket).await;
    assert!(out.contains(warning), "{out}");
    let socket = dir.path().join("json.sock");
    let _json = checker(&socket, pausing(ProgramState::Pending));
    let args = ["--json", "program", "install", &file, "--dry-run"];
    let (_, out) = run(&args, &socket).await;
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["pauses"][0]["schedule"], "rain");
    let socket = dir.path().join("asked.sock");
    let _asked = checker(&socket, pausing(ProgramState::Pending));
    let mut input = Cursor::new(b"n\n".to_vec());
    let (_, out) = run_on(&["program", "install", &file], &socket, true, &mut input).await;
    assert!(out.find(warning) < out.find("[y/N]"), "{out}");
    assert!(out.contains(warning), "{out}");
    let socket = dir.path().join("waits.sock");
    let _waits = checker(&socket, pausing(ProgramState::Pending));
    let (result, _) = run(&["program", "install", &file], &socket).await;
    let failure = result.unwrap_err();
    assert_eq!(failure.data["pauses"][0]["schedule"], "rain");
    let socket = dir.path().join("done.sock");
    let _done = checker(&socket, pausing(ProgramState::Approved));
    let args = ["program", "install", &file, "--digest", &digest()];
    let (_, out) = run(&args, &socket).await;
    assert!(out.contains(warning), "{out}");
}

#[tokio::test]
async fn the_name_of_a_file_cannot_add_a_line_to_the_next_command() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = dir.path().join("it's a\nfake: line\u{202e}.grus");
    fs::write(&file, SOURCE).unwrap();
    let file = file.to_str().unwrap();
    let _server = checker(&socket, installed(ProgramState::Pending));
    let (result, out) = run(&["program", "install", file, "--dry-run"], &socket).await;
    assert_eq!(result, Ok(0));
    let last = out.lines().last().unwrap();
    assert!(
        last.starts_with("next: grusmi program install $'")
            && last.contains("it\\'s a\\nfake: line"),
        "{out:?}"
    );
    assert!(last.ends_with("\\xe2\\x80\\xae.grus'"), "{out:?}");
    let word = last.strip_prefix("next: grusmi program install ").unwrap();
    let shown = Command::new("bash")
        .args(["-c", &format!("printf %s {word}")])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(shown.stdout).unwrap(), file);
}

#[tokio::test]
async fn an_install_says_which_lines_use_each_permission() {
    let dir = TempDir::new().unwrap();
    let file = source(&dir);
    let args = ["program", "install", &file, "--digest", &digest()];
    let socket = dir.path().join("text.sock");
    let _text = checker(&socket, installed(ProgramState::Approved));
    let (_, out) = run(&args, &socket).await;
    assert!(
        out.contains(
            "can fs.read in welcome.txt  line 4\ncan fs.write in notes/      lines 5, 6\n"
        ),
        "{out}"
    );
    let socket = dir.path().join("json.sock");
    let _json = checker(&socket, installed(ProgramState::Approved));
    let (_, out) = run(&[&["--json"], &args[..]].concat(), &socket).await;
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["can"][0], "fs.read in welcome.txt");
    assert_eq!(value["permissions"][0]["lines"], json!([4]));
}

#[tokio::test]
async fn program_show_names_the_lines_and_a_permission_without_them_stands_alone() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let _server = lister(&socket);
    let (_, out) = run(&["program", "show", "notes"], &socket).await;
    assert!(out.contains("    fs.write in notes/  line 5\n"), "{out}");
    assert!(
        out.contains("    fs.write in notes/\n    http.get\n"),
        "{out}"
    );
}

#[test]
fn an_approval_says_which_lines_repeat() {
    for (lines, repeats, expected) in [
        (vec![5], vec![], "line 5"),
        (vec![5], vec![5], "line 5, which repeats for each item"),
        (
            vec![5, 7],
            vec![5, 7],
            "lines 5, 7, which repeat for each item",
        ),
        (
            vec![4, 5, 7],
            vec![7],
            "lines 4, 5, 7; line 7 repeats for each item",
        ),
        (
            vec![4, 5, 7],
            vec![5, 7],
            "lines 4, 5, 7; lines 5, 7 repeat for each item",
        ),
    ] {
        let view = grusmi_cli::program_approval_view(
            &Installed {
                can: vec!["fs.write in notes/".to_owned()],
                permissions: vec![Permission {
                    repeats,
                    ..permission("fs.write in notes/", &lines)
                }],
                ..installed(ProgramState::Pending)
            },
            None,
        );
        assert!(
            view.contains(&format!("    fs.write in notes/  {expected}\n")),
            "{view}"
        );
    }
}

fn reviewed(source: &str) -> Review {
    let mut ops = grusmi_testkit::mail_manifest().ops;
    ops[0].name = "news.look".to_owned();
    ops[0].confidentiality = grusmi_abi::Confidentiality::Public;
    ops[0].phrases = vec!["Check the news".to_owned()];
    ops.push(grusmi_testkit::mail_manifest().ops.remove(0));
    let phrases = grusmi_lang::Phrases::new(&ops).unwrap();
    let executable = grusmi_testkit::compile_granting(source, &phrases).unwrap();
    review(&executable, &|name| ops.iter().find(|op| op.name == name))
}

const LETTER: &str = "Program letter\nShare mail with team@example.com\n\nCheck the mail, into inbox\nSummarize {inbox}, into summary\nSend {summary} to team@example.com\nReturn summary\n";

fn asking(source: &str, before: Option<&str>) -> Installed {
    Installed {
        review: Some(reviewed(source)),
        previous_review: before.map(reviewed),
        previous_can: before.map(|_| Vec::new()),
        ..installed(ProgramState::Pending)
    }
}

fn view(source: &str, before: Option<&str>) -> Vec<String> {
    let text = grusmi_cli::program_approval_view(&asking(source, before), None);
    summary_of(&text)
}

fn wide() -> grusmi_cli::Display {
    grusmi_cli::Display {
        size: grusmi_cli::Size {
            width: 500,
            height: 24,
        },
        ..grusmi_cli::Display::default()
    }
}

fn summary_of(text: &str) -> Vec<String> {
    let lines = text
        .lines()
        .skip_while(|line| !line.starts_with("program "));
    lines.skip(2).map(str::to_owned).collect()
}

fn texts_of(installed: &Installed) -> Vec<String> {
    let text = grusmi_cli::program_approval_view(installed, None);
    let lines = text.lines().take_while(|line| !line.is_empty());
    lines.map(str::to_owned).collect()
}

#[test]
fn an_approval_tells_what_it_does_what_leaves_and_which_models_work() {
    assert_eq!(
        view(LETTER, None),
        [
            "  does:",
            "    observe  mail.look                      line 4",
            "    emit     mail.send to team@example.com  line 6",
            "    in one run: at most 1 message to team@example.com",
            "  data that leaves:",
            "    CONFIDENTIAL  mail to team@example.com, untrusted   line 6",
            "                  allowed by: Share mail with team@example.com",
            "    public        model to team@example.com, untrusted  line 6",
            "    warning: what goes to team@example.com is mixed with untrusted text",
            "  models:",
            "    line 5  only thinks",
        ]
    );
    assert_eq!(
        texts_of(&asking(LETTER, None)),
        [
            "instructions:",
            "| 4  Check the mail, into inbox",
            "| 5  Summarize {inbox}, into summary",
            "| 6  Send {summary} to team@example.com",
            "| 7  Return summary",
        ]
    );
}

#[test]
fn an_approval_shows_the_account_behind_each_node_before_and_now() {
    let through = |node: &str, from: &str| Through {
        node: node.to_owned(),
        identity: NodeIdentity {
            driver: "mail".to_owned(),
            settings: [("from".to_owned(), from.to_owned())].into(),
            secrets: ["smtp".to_owned()].into(),
            server_box: None,
            signed_in: None,
            ops: [].into(),
        },
        sends: true,
    };
    let shown = |from: &str| {
        let folder = Through {
            sends: false,
            ..through("fs", "x")
        };
        Some(Review {
            nodes: vec![folder, through("home", from), through("shop", "c")],
            ..reviewed("Program quiet\n\nReturn \"x\"\n")
        })
    };
    let asked = Installed {
        review: shown("b"),
        previous_review: shown("a"),
        ..installed(ProgramState::Pending)
    };
    let text = grusmi_cli::program_approval_view(&asked, None);
    assert_eq!(
        text.lines().skip(2).collect::<Vec<_>>(),
        [
            "  does: nothing outside the program",
            "  through:",
            "    home  mail, from b, secret smtp",
            "    shop  mail, from c, secret smtp",
            "  data that leaves: none",
            "  models: none",
            "changes since the approved version:",
            "  + through: home (mail, from b, secret smtp)",
            "  - through: home (mail, from a, secret smtp)",
        ]
    );
}

#[test]
fn an_approval_shows_what_each_command_runs_before_and_now() {
    let terms = |days: u32| {
        let terms =
            format!("compare --days {days} in the image 0123456789ab, up to 256 MiB and 60 s");
        let commands = vec![CommandTerms {
            op: "run.compare".to_owned(),
            terms,
            free: false,
        }];
        Some(Review {
            commands,
            ..reviewed("Program quiet\n\nReturn \"x\"\n")
        })
    };
    let asked = Installed {
        review: terms(7),
        previous_review: terms(9),
        ..installed(ProgramState::Pending)
    };
    let text = grusmi_cli::program_approval_view(&asked, None);
    assert_eq!(
        text.lines().skip(3).collect::<Vec<_>>(),
        [
            "  runs in a box without network:",
            "    run.compare  compare --days 7 in the image 0123456789ab, up to 256 MiB and 60 s",
            "  data that leaves: none",
            "  models: none",
            "changes since the approved version:",
            "  + runs: run.compare as compare --days 7 in the image 0123456789ab, up to 256 MiB and 60 s",
            "  - runs: run.compare as compare --days 9 in the image 0123456789ab, up to 256 MiB and 60 s",
        ]
    );
}

#[test]
fn an_approval_says_when_nothing_confidential_or_nothing_at_all_leaves() {
    let open = LETTER
        .replace("Share mail with team@example.com\n", "\n")
        .replace("Check the mail", "Check the news");
    assert_eq!(
        view(&open, None)[4..6],
        [
            "  data that leaves: none confidential",
            "    public  news to team@example.com, untrusted   line 6",
        ]
    );
    assert_eq!(
        view("Program quiet\n\nReturn \"x\"\n", None),
        [
            "  does: nothing outside the program",
            "  data that leaves: none",
            "  models: none",
        ]
    );
}

#[test]
fn an_approval_tells_the_public_inputs_and_what_is_untrusted() {
    let source = "Program p\nInput city (public): x\nInput pin: x\nInput day (public): x, as one of a or b\n\nSend {day} to ana@example.com\nSend {city} to team@example.com\nTell the operator {pin}\nReturn day\n";
    let told = view(source, None);
    assert_eq!(
        told[6..10],
        [
            "  public inputs: city, day",
            "  data that leaves: none confidential",
            "    public  day to ana@example.com               line 6",
            "    public  city to team@example.com, untrusted  line 7",
        ]
    );
}

#[test]
fn an_approval_warns_of_a_model_that_can_send() {
    let source = "Program p\nCan news.look, mail.send\n\nWork, into done\nReturn done\n";
    let told = view(source, None);
    assert_eq!(
        told[told.len() - 2..],
        [
            "    line 4  uses mail.send, news.look",
            "    warning: line 4 can send data out by its own choice",
        ]
    );
}

#[test]
fn a_new_version_shows_only_the_difference_even_of_one_share() {
    let wider = LETTER.replace(
        "Share mail with team@example.com\n",
        "Share mail with team@example.com\nShare model with team@example.com\n",
    );
    let changes = |source: &str, before: &str| {
        let told = view(source, Some(before));
        let start = told
            .iter()
            .position(|line| line == "changes since the approved version:")
            .expect("the changes are shown");
        told[start + 1..].to_vec()
    };
    assert_eq!(
        changes(&wider, LETTER),
        [
            "  + leaves: public model to team@example.com, untrusted (Share model with team@example.com)",
            "  - leaves: public model to team@example.com, untrusted",
        ]
    );
    let reworded = LETTER.replace("Summarize", "Condense");
    assert_eq!(
        changes(&reworded, LETTER),
        ["  (what it does, what leaves and what its models use stay the same)",]
    );
    assert_eq!(
        texts_of(&asking(&reworded, Some(LETTER))),
        [
            "instructions that changed:",
            "| - 5  Summarize {inbox}, into summary",
            "| + 5  Condense {inbox}, into summary",
        ]
    );
    let spaced = LETTER.replace("\n\n", "\n\n\n");
    assert_eq!(
        changes(&spaced, LETTER),
        ["  (no instruction, permission or destination changed)"]
    );
}

#[tokio::test]
async fn the_review_reaches_json_before_and_after_the_approval() {
    let dir = TempDir::new().unwrap();
    let file = source(&dir);
    let expected = json!(reviewed(LETTER));
    let socket = dir.path().join("dry.sock");
    let _dry = checker(&socket, asking(LETTER, Some(LETTER)));
    let args = ["--json", "program", "install", &file, "--dry-run"];
    let (_, out) = run(&args, &socket).await;
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["review"], expected);
    assert_eq!(value["previous_review"], expected);
    let socket = dir.path().join("asked.sock");
    let _asked = checker(&socket, asking(LETTER, None));
    let (result, _) = run(&["--json", "program", "install", &file], &socket).await;
    assert_eq!(result.unwrap_err().data["review"], expected);
}

#[test]
fn an_approved_program_shows_its_review_and_its_problem() {
    let row = ProgramRow {
        review: Some(reviewed(LETTER)),
        problem: Some("line 6 sends mail".to_owned()),
        ..rows()[0].clone()
    };
    let text = grusmi_cli::program_text(Some(&row), None, None);
    assert!(text.contains("  problem: line 6 sends mail\n"), "{text}");
    assert!(
        text.contains("    CONFIDENTIAL  mail to team@example.com"),
        "{text}"
    );
    assert!(text.contains("  allowed: 1000:/usr/bin/caller"), "{text}");
}

fn told_of_a_loop(before: Option<&str>, source: &str) -> Vec<String> {
    let phrases = grusmi_lang::Phrases::builtin();
    let of = |source: &str| {
        let executable = grusmi_lang::compile(source, &phrases).unwrap();
        review(&executable, &|_| None)
    };
    let text = grusmi_cli::program_approval_view(
        &Installed {
            review: Some(of(source)),
            previous_review: before.map(of),
            ..installed(ProgramState::Pending)
        },
        None,
    );
    summary_of(&text)
}

#[test]
fn an_approval_tells_what_repeats_and_when_it_started_to() {
    let once = "Program p\nInput notes: a list of text\n\nTell the operator \"hi\"\nTell the operator {notes}\nThink of {notes}\n";
    let each = "Program p\nInput notes: a list of text\n\nTell the operator \"hi\"\nFor each note in {notes}:\n  Tell the operator {note}\n  Think of {note}\n";
    assert_eq!(
        told_of_a_loop(Some(once), each),
        [
            "  does:",
            "    kernel  sys_tell  lines 4, 6; line 6 repeats for each item",
            "  data that leaves: none",
            "  models:",
            "    line 7  only thinks, repeats for each item",
            "changes since the approved version:",
            "  + repeats for each item: Tell the operator {note} (sys_tell)",
            "  + repeats for each item: a model that only thinks",
        ]
    );
    let stopped = told_of_a_loop(Some(each), once);
    assert_eq!(
        stopped[stopped.len() - 2..],
        [
            "  - repeats for each item: Tell the operator {note} (sys_tell)",
            "  - repeats for each item: a model that only thinks",
        ]
    );
}

fn an_agent_of(resources: &str) -> Installed {
    an_agent_up_to(resources, "20 actions and 10 minutes")
}

fn an_agent_up_to(resources: &str, limits: &str) -> Installed {
    let source = format!(
        "Program helper\n\nAgent using {resources}, up to {limits}, into it:\n  Help.\nReturn it\n"
    );
    let mut ops = grusmi_devices::prefixed_files_manifest("fs", false).ops;
    ops.extend(grusmi_devices::http_manifest().ops);
    ops.extend(grusmi_testkit::mail_manifest().ops);
    let phrases = grusmi_lang::Phrases::new(&ops).unwrap();
    let executable = grusmi_lang::compile(&source, &phrases).unwrap();
    let known = |name: &str| ops.iter().find(|op| op.name == name);
    Installed {
        review: Some(review(&executable, &known)),
        ..asking(LETTER, None)
    }
}

#[test]
fn approving_an_agent_shows_its_resources_its_modes_and_its_limit() {
    let view = grusmi_cli::program_approval_view(&an_agent_of("notes/ to change"), None);
    assert!(
        view.contains(
            "  models:\n    line 3  agent using notes/ to observe and change, up to 20 actions and 10 minutes"
        ),
        "{view}"
    );
    assert!(!view.contains("warning"), "{view}");
}

#[test]
fn approving_an_agent_that_sends_tells_to_whom_and_how_many_times() {
    let mail = "mail to send to team@example.com and ana@example.com";
    let view =
        grusmi_cli::program_approval_view(&an_agent_up_to(mail, "20 actions and 2 messages"), None);
    for line in [
        "  emit     mail.send to ana@example.com   line 3",
        "  emit     mail.send to team@example.com  line 3",
        "    line 3  agent using mail to observe, mail to send to ana@example.com and team@example.com, up to 20 actions and 2 messages",
        "    warning: line 3 can send data out by its own choice: up to 2 messages to ana@example.com and team@example.com",
    ] {
        assert!(view.contains(line), "{line}\n{view}");
    }
}

#[test]
fn approving_a_loop_that_sends_tells_to_whom_and_how_many_messages() {
    let source = "Program tell\nInput cities (public): x, as a list of text\n\nFor each city in {cities}, up to 20 messages:\n  Send {city} to a@x.com\nReturn \"done\"\n";
    let limited = |source: &str| Installed {
        review: Some(reviewed(source)),
        ..asking(LETTER, None)
    };
    let view = grusmi_cli::program_approval_view(&limited(source), None);
    assert!(
        view.contains("    the loop of line 4 sends to a@x.com, at most 20 messages\n    in one run: at most 20 messages to a@x.com\n"),
        "{view}"
    );
    let wider = source.replace("up to 20", "up to 50");
    let view = grusmi_cli::program_approval_view(
        &Installed {
            previous_can: Some(Vec::new()),
            previous_review: Some(reviewed(source)),
            ..limited(&wider)
        },
        None,
    );
    assert!(
        view.contains("  + a loop: sends to a@x.com, at most 50 messages\n"),
        "{view}"
    );
}

#[test]
fn approving_an_agent_that_can_send_data_out_warns() {
    let view = grusmi_cli::program_approval_view(&an_agent_of("notes/, https://a.com"), None);
    assert!(
        view.contains("agent using notes/ to observe, https://a.com to observe, up to"),
        "{view}"
    );
    assert!(
        view.contains("    warning: line 3 can send data out by its own choice"),
        "{view}"
    );
}

#[test]
fn an_approval_tells_where_each_copy_comes_from_and_when_it_changes() {
    let copying = |name: &str, folder: &str, line: u32| CopyTerms {
        name: name.to_owned(),
        folder: folder.to_owned(),
        node: "fs".to_owned(),
        lines: vec![line],
    };
    let from = |safe: &str, vault: &str| {
        Some(Review {
            copies: vec![copying("safe", safe, 3), copying("vault", vault, 4)],
            ..reviewed("Program quiet\n\nReturn \"x\"\n")
        })
    };
    let text = grusmi_cli::program_approval_view(
        &Installed {
            review: from("secrets/", "public/"),
            previous_review: from("public/", "secrets/"),
            ..installed(ProgramState::Pending)
        },
        None,
    );
    assert_eq!(
        text.lines().skip(3).collect::<Vec<_>>(),
        [
            "  data that leaves: none",
            "  models: none",
            "  copies:",
            "    copy  safe from secrets/ of fs  line 3",
            "    copy  vault from public/ of fs  line 4",
            "changes since the approved version:",
            "  + copies: safe from secrets/ of fs",
            "  + copies: vault from public/ of fs",
            "  - copies: safe from public/ of fs",
            "  - copies: vault from secrets/ of fs",
        ]
    );
}

#[test]
fn an_approval_stands_out_a_command_that_an_agent_writes() {
    let shown = |free: bool| {
        let review = Some(Review {
            commands: vec![CommandTerms {
                op: "run.shell".to_owned(),
                terms: "whatever the agent writes".to_owned(),
                free,
            }],
            ..reviewed("Program quiet\n\nReturn \"x\"\n")
        });
        grusmi_cli::program_approval_view(
            &Installed {
                review,
                ..installed(ProgramState::Pending)
            },
            None,
        )
    };
    let warning =
        "    warning: an agent writes everything that run.shell runs, and it changes the copy";
    assert!(shown(true).contains(warning), "{}", shown(true));
    assert!(!shown(false).contains("warning"));
}

#[test]
fn approving_a_line_that_names_a_place_says_that_it_is_not_visited() {
    let found = Unvisited {
        line: 4,
        place: "learn.microsoft.com".to_owned(),
        by_an_agent: false,
        ways: vec![Way {
            node: "docs".to_owned(),
            write: "Look up <question> in learn.microsoft.com".to_owned(),
        }],
    };
    let warned = |source: &str, before: Option<&str>| {
        let mut asked = asking(source, before);
        asked.review.as_mut().unwrap().unvisited = vec![found.clone()];
        asked
    };
    let told = "warning: line 4: a model does this line, and it does not go to learn.microsoft.com. docs goes there: write Look up <question> in learn.microsoft.com";
    let view = grusmi_cli::program_approval_view(&warned(LETTER, None), None);
    assert!(view.lines().any(|line| line == told), "{view}");
    let seen = json!(grusmi_cli::seen_on_install(&warned(LETTER, None)));
    assert_eq!(seen["warnings"], json!([told]));

    let view = grusmi_cli::program_approval_view(&warned(LETTER, Some(LETTER)), None);
    assert!(
        view.contains("(no instruction, permission or destination changed)"),
        "{view}"
    );
}
