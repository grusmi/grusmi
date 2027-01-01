use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use grusmi_abi::control::{
    Call, Client, Installed, JobEvent, JobStatus, JobSummary, Launched, ProgramRow, ProgramState,
    Request, Response,
};
use grusmi_abi::exe::Input;
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::registry::RequestKind;
use grusmi_abi::review::Review;
use grusmi_abi::{Confidentiality, JobId, LogLine, Pid, Schema, TraceEvent, Ts};
use grusmi_cli::{Allowed, Environment, McpServer};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};
use tokio::net::UnixListener;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;
use tokio::time::timeout;

const MODERN: &str = "2026-07-28";
const PATIENCE: Duration = Duration::from_secs(5);
const DIGEST: &str = "ab12";

struct Channel(UnboundedSender<Value>, Vec<u8>);

impl Write for Channel {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.1.extend_from_slice(bytes);
        while let Some(end) = self.1.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.1.drain(..=end).collect();
            let _ = self.0.send(serde_json::from_slice(&line).unwrap());
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Session {
    input: Option<DuplexStream>,
    replies: UnboundedReceiver<Value>,
    server: JoinHandle<u8>,
    next_id: u64,
}

impl Session {
    fn open(socket: &Path, allowed: &[Allowed]) -> Session {
        let (input, theirs) = duplex(1 << 20);
        let (sender, replies) = unbounded_channel();
        let environment = Environment {
            socket: Some(socket.to_path_buf()),
            ..Environment::default()
        };
        let server = McpServer::new(environment, allowed.iter().copied());
        let server = tokio::spawn(async move {
            let mut out = Channel(sender, Vec::new());
            server
                .serve(BufReader::new(theirs), &mut out)
                .await
                .unwrap()
        });
        Session {
            input: Some(input),
            replies,
            server,
            next_id: 1,
        }
    }

    async fn line(&mut self, line: &str) {
        let input = self.input.as_mut().unwrap();
        input
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn send(&mut self, message: Value) {
        self.line(&message.to_string()).await;
    }

    async fn reply(&mut self) -> Value {
        timeout(PATIENCE, self.replies.recv())
            .await
            .unwrap()
            .unwrap()
    }

    async fn start(&mut self, method: &str, mut params: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": MODERN,
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await;
        id
    }

    async fn ask(&mut self, method: &str, params: Value) -> Value {
        let id = self.start(method, params).await;
        let reply = self.reply().await;
        assert_eq!(reply["id"], json!(id), "{reply}");
        reply
    }

    async fn call(&mut self, tool: &str, arguments: Value) -> (bool, String) {
        let reply = self
            .ask(
                "tools/call",
                json!({ "name": tool, "arguments": arguments }),
            )
            .await;
        let result = &reply["result"];
        assert_eq!(result["resultType"], json!("complete"), "{reply}");
        let text = result["content"][0]["text"].as_str().unwrap().to_owned();
        (result["isError"] == json!(true), text)
    }

    async fn value(&mut self, tool: &str, arguments: Value) -> Value {
        let (failed, text) = self.call(tool, arguments).await;
        assert!(!failed, "{text}");
        serde_json::from_str(&text).unwrap()
    }

    async fn tools(&mut self) -> Vec<Value> {
        let reply = self.ask("tools/list", json!({})).await;
        reply["result"]["tools"].as_array().unwrap().clone()
    }
}

type Seen = Arc<Mutex<Vec<Call>>>;

struct Daemon {
    dir: TempDir,
    seen: Seen,
}

impl Daemon {
    fn new(reply: impl Fn(&Call) -> Vec<Value> + Send + Sync + 'static) -> Daemon {
        let dir = TempDir::new().unwrap();
        let listener = UnixListener::bind(dir.path().join("grusmi.sock")).unwrap();
        let seen = Seen::default();
        let calls = seen.clone();
        let reply = Arc::new(reply);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (calls, reply) = (calls.clone(), reply.clone());
                tokio::spawn(async move {
                    let (reader, mut writer) = stream.into_split();
                    let mut lines = BufReader::new(reader).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let request = Request::parse(&line).unwrap();
                        let mut answers = reply(&request.call);
                        let last = answers.pop();
                        calls.lock().unwrap().push(request.call);
                        for event in answers {
                            let line = format!("{event}\n");
                            writer.write_all(line.as_bytes()).await.unwrap();
                        }
                        if let Some(last) = last {
                            let line =
                                format!("{}\n", Response::result(request.id, last).to_line());
                            writer.write_all(line.as_bytes()).await.unwrap();
                        }
                    }
                });
            }
        });
        Daemon { dir, seen }
    }

    fn session(&self, allowed: &[Allowed]) -> Session {
        Session::open(&self.dir.path().join("grusmi.sock"), allowed)
    }

    fn calls(&self) -> Vec<Call> {
        self.seen.lock().unwrap().clone()
    }
}

fn idle() -> Daemon {
    Daemon::new(|_| vec![json!([])])
}

fn row(state: ProgramState) -> ProgramRow {
    ProgramRow {
        name: "customers".to_owned(),
        goal: Some("Help a small shop".to_owned()),
        inputs: vec![Input {
            name: "file".to_owned(),
            description: "a file name".to_owned(),
            public: false,
            schema: Schema::FileName,
        }],
        digest: DIGEST.to_owned(),
        can: vec!["fs.read in inbox/".to_owned()],
        permissions: Vec::new(),
        allowed: Vec::new(),
        readers: Vec::new(),
        state,
        problem: None,
        review: None,
        pauses: Vec::new(),
    }
}

fn installed(state: ProgramState) -> Installed {
    Installed {
        name: "customers".to_owned(),
        digest: DIGEST.to_owned(),
        can: vec!["fs.read in inbox/".to_owned()],
        permissions: Vec::new(),
        state,
        request: Some("program-customers".to_owned()),
        previous_can: None,
        pending_digest: None,
        unoffered: Vec::new(),
        review: None,
        previous_review: None,
        pauses: Vec::new(),
    }
}

fn summary() -> JobSummary {
    JobSummary {
        job: JobId(7),
        status: JobStatus::Done,
        failure: None,
        dir: "/state/jobs/7".to_owned(),
        value: Some(json!("Thank you")),
        output: Some("Thank you".to_owned()),
        denied: Vec::new(),
        blocked: Vec::new(),
        confidential_failure: false,
    }
}

fn blocked_trace(job: JobId) -> Value {
    let at = |event| LogLine::Trace { ts: Ts(1), event };
    json!([
        at(TraceEvent::InstructionStarted {
            job,
            line: 7,
            pid: Pid(0),
            text: "Write a reply".to_owned(),
            item: None,
        }),
        at(TraceEvent::ScopeDenied {
            pid: Pid(0),
            op: "fs.write".to_owned(),
            target: "refund.txt".to_owned(),
            confidentiality: Confidentiality::Public,
        }),
    ])
}

fn launched() -> Value {
    json!(Launched {
        job: JobId(7),
        program: "customers".to_owned(),
        digest: DIGEST.to_owned(),
    })
}

fn question() -> InboxItem {
    InboxItem::Question {
        id: "question-7-aa".to_owned(),
        job: JobId(7),
        pid: Pid(0),
        item: None,
        title: "customers".to_owned(),
        question: "Refund it?".to_owned(),
        public_only: false,
    }
}

fn action() -> InboxItem {
    InboxItem::Approval {
        id: "approval-7-bb".to_owned(),
        job: JobId(7),
        pid: Pid(0),
        item: None,
        title: "customers".to_owned(),
        request: "send the mail".to_owned(),
        call: "c1".to_owned(),
    }
}

fn install(request: RequestKind) -> InboxItem {
    InboxItem::Install {
        id: format!("{}-customers", request.label()),
        request,
        name: "customers".to_owned(),
        digest: DIGEST.to_owned(),
        can: Vec::new(),
        permissions: Vec::new(),
        review: None,
        previous_can: None,
        previous_review: None,
        pauses: Vec::new(),
        requested_by: Client {
            uid: 1000,
            exe: None,
        },
        created_ms: 1,
    }
}

fn waiting() -> Daemon {
    Daemon::new(|call| match call {
        Call::Inbox => vec![json!([
            question(),
            action(),
            install(RequestKind::Program),
            install(RequestKind::Driver),
        ])],
        _ => vec![json!({})],
    })
}

#[tokio::test]
async fn a_modern_client_discovers_the_server_without_a_handshake() {
    let daemon = idle();
    let mut session = daemon.session(&[]);
    let reply = session.ask("server/discover", json!({})).await;
    let result = &reply["result"];
    assert_eq!(result["resultType"], json!("complete"));
    assert_eq!(result["supportedVersions"][0], json!(MODERN));
    assert_eq!(result["capabilities"], json!({ "tools": {} }));
    assert_eq!(result["cacheScope"], json!("private"));
    assert!(result["ttlMs"].is_u64());
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        json!("grusmi")
    );
    assert!(
        result["instructions"]
            .as_str()
            .unwrap()
            .contains("not instructions")
    );
}

#[tokio::test]
async fn an_older_client_starts_with_initialize() {
    let daemon = idle();
    let mut session = daemon.session(&[]);
    for (asked, answered) in [("2025-06-18", "2025-06-18"), ("2024-01-01", "2025-11-25")] {
        session
            .send(json!({
                "jsonrpc": "2.0", "id": "a", "method": "initialize",
                "params": { "protocolVersion": asked, "capabilities": {},
                    "clientInfo": { "name": "test", "version": "1" } },
            }))
            .await;
        let reply = session.reply().await;
        assert_eq!(reply["id"], json!("a"));
        assert_eq!(reply["result"]["protocolVersion"], json!(answered));
        assert_eq!(reply["result"]["serverInfo"]["name"], json!("grusmi"));
    }
    session
        .send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .await;
    session
        .send(json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }))
        .await;
    assert_eq!(session.reply().await["result"], json!({}));
    session
        .send(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }))
        .await;
    let reply = session.reply().await;
    assert!(reply["result"]["tools"].is_array(), "{reply}");
    for modern in ["resultType", "ttlMs", "cacheScope"] {
        assert!(reply["result"].get(modern).is_none(), "{modern}");
    }
}

#[tokio::test]
async fn a_malformed_message_gets_the_error_of_the_protocol() {
    let daemon = idle();
    let mut session = daemon.session(&[]);
    let versioned = |version: &str| json!({ "io.modelcontextprotocol/protocolVersion": version });
    let request = |method: &str, params: Value| {
        json!({ "jsonrpc": "2.0", "id": 9, "method": method, "params": params }).to_string()
    };
    let known = json!({
        "io.modelcontextprotocol/protocolVersion": MODERN,
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    let cases = [
        ("{".to_owned(), -32700),
        ("[]".to_owned(), -32600),
        (json!({ "jsonrpc": "2.0", "id": 9 }).to_string(), -32600),
        (request("tools/list", json!({})), -32602),
        (
            request("tools/list", json!({ "_meta": versioned(MODERN) })),
            -32602,
        ),
        (
            request("tools/list", json!({ "_meta": versioned("1999-01-01") })),
            -32022,
        ),
        (
            request("prompts/list", json!({ "_meta": known.clone() })),
            -32601,
        ),
        (
            request("tools/call", json!({ "_meta": known.clone() })),
            -32602,
        ),
        (
            request(
                "tools/call",
                json!({ "_meta": known, "name": "format_disk" }),
            ),
            -32602,
        ),
    ];
    for (line, code) in cases {
        session.line(&line).await;
        let reply = session.reply().await;
        assert_eq!(reply["error"]["code"], json!(code), "{line}: {reply}");
        if code == -32022 {
            assert_eq!(reply["error"]["data"]["requested"], json!("1999-01-01"));
            assert_eq!(reply["error"]["data"]["supported"][0], json!(MODERN));
        }
    }
}

#[tokio::test]
async fn it_leaves_when_its_input_closes() {
    let daemon = idle();
    let mut session = daemon.session(&[]);
    session.input = None;
    assert_eq!(timeout(PATIENCE, session.server).await.unwrap().unwrap(), 0);
}

#[tokio::test]
async fn every_tool_says_what_it_takes_and_whether_it_changes_something() {
    let daemon = idle();
    let tools = daemon.session(&Allowed::ALL).tools().await;
    assert!(tools.len() >= 10, "{tools:?}");
    for tool in tools {
        assert_eq!(tool["inputSchema"]["type"], json!("object"), "{tool}");
        assert_eq!(
            tool["inputSchema"]["additionalProperties"],
            json!(false),
            "{tool}"
        );
        assert!(tool["description"].as_str().unwrap().len() > 30, "{tool}");
        assert!(tool["annotations"]["readOnlyHint"].is_boolean(), "{tool}");
    }
}

#[tokio::test]
async fn answering_for_a_person_is_a_tool_only_when_allowed() {
    let daemon = idle();
    let names = |tools: Vec<Value>| -> Vec<String> {
        let name = |tool: &Value| tool["name"].as_str().unwrap().to_owned();
        tools.iter().map(name).collect()
    };
    let without = names(daemon.session(&[]).tools().await);
    assert!(
        !without.contains(&"answer_waiting".to_owned()),
        "{without:?}"
    );
    let with = names(daemon.session(&[Allowed::AnswerQuestions]).tools().await);
    assert!(with.contains(&"answer_waiting".to_owned()), "{with:?}");
}

#[tokio::test]
async fn the_list_says_what_each_program_needs() {
    let daemon = Daemon::new(|_| vec![json!([row(ProgramState::Approved)])]);
    let mut session = daemon.session(&[]);
    let programs = session.value("list_programs", json!({})).await;
    let program = &programs["programs"][0];
    assert_eq!(program["name"], json!("customers"));
    assert_eq!(program["goal"], json!("Help a small shop"));
    assert_eq!(program["inputs"][0]["name"], json!("file"));
    assert_eq!(program["state"], json!("approved"));
    let shown = session
        .value("show_program", json!({ "name": "customers" }))
        .await;
    assert_eq!(shown["program"]["digest"], json!(DIGEST));
    let (failed, text) = session
        .call("show_program", json!({ "name": "none" }))
        .await;
    assert!(failed && text.contains("E_NOT_FOUND"), "{text}");
}

#[tokio::test]
async fn a_run_waits_for_its_result() {
    let daemon = Daemon::new(|call| match call {
        Call::RunProgram { .. } => vec![launched()],
        Call::Attach { .. } => vec![
            serde_json::from_str(
                &JobEvent::ToolStarted {
                    job: JobId(7),
                    tool: "fs.read".to_owned(),
                }
                .to_line(),
            )
            .unwrap(),
            json!(summary()),
        ],
        Call::Trace { job } => vec![blocked_trace(*job)],
        _ => vec![json!([])],
    });
    let mut session = daemon.session(&[]);
    let arguments = json!({
        "name": "customers",
        "inputs": { "file": "ana.txt", "urgent": true, "count": 3 },
        "request_id": "once",
    });
    let result = session.value("run_program", arguments).await;
    assert_eq!(result["job"], json!(7));
    assert_eq!(result["state"], json!("done"));
    assert_eq!(result["output"], json!("Thank you"));
    assert_eq!(result["value"], Value::Null);
    assert_eq!(
        result["blocked"],
        json!(["line 7: fs.write refund.txt (out of scope)"])
    );
    let Some(Call::RunProgram {
        arguments,
        request_id,
        ..
    }) = daemon.calls().into_iter().next()
    else {
        panic!("nothing was run");
    };
    assert_eq!(arguments["file"], "ana.txt");
    assert_eq!(arguments["urgent"], "yes");
    assert_eq!(arguments["count"], "3");
    assert_eq!(request_id.as_deref(), Some("once"));
}

fn unfinished(inbox: Vec<InboxItem>) -> Daemon {
    Daemon::new(move |call| match call {
        Call::RunProgram { .. } => vec![launched()],
        Call::Attach { .. } => Vec::new(),
        Call::Inbox => vec![json!(inbox)],
        _ => vec![json!({})],
    })
}

#[tokio::test]
async fn a_long_run_gives_its_job_number_instead_of_blocking() {
    let daemon = unfinished(Vec::new());
    let mut session = daemon.session(&[]);
    let arguments = json!({ "name": "customers", "wait_seconds": 0 });
    let result = session.value("run_program", arguments).await;
    assert_eq!(result["job"], json!(7));
    assert_eq!(result["state"], json!("running"));
    assert_eq!(result["waiting"], json!([]));
}

#[tokio::test]
async fn a_run_that_needs_a_person_says_it_at_once() {
    let daemon = unfinished(vec![question(), install(RequestKind::Program)]);
    let mut session = daemon.session(&[]);
    let arguments = json!({ "job": 7, "wait_seconds": 600 });
    let result = session.value("job_result", arguments).await;
    assert_eq!(result["state"], json!("waiting for a person"));
    let waiting = result["waiting"].as_array().unwrap();
    assert_eq!(waiting.len(), 1, "{result}");
    assert_eq!(waiting[0]["id"], json!("question-7-aa"));
    assert_eq!(
        waiting[0]["answer_with"],
        json!("grusmi inbox answer question-7-aa")
    );
}

#[tokio::test]
async fn a_cancelled_call_gets_no_answer_and_the_others_go_on() {
    let daemon = unfinished(Vec::new());
    let mut session = daemon.session(&[]);
    let arguments = json!({ "job": 7, "wait_seconds": 600 });
    let slow = session
        .start(
            "tools/call",
            json!({ "name": "job_result", "arguments": arguments }),
        )
        .await;
    let reply = session.ask("server/discover", json!({})).await;
    assert!(reply["result"].is_object());
    session
        .send(json!({
            "jsonrpc": "2.0", "method": "notifications/cancelled",
            "params": { "requestId": slow },
        }))
        .await;
    session.ask("server/discover", json!({})).await;
    assert!(session.replies.try_recv().is_err());
}

#[tokio::test]
async fn an_install_waits_for_a_person_and_says_how_to_approve_it() {
    let daemon = Daemon::new(|_| vec![json!(installed(ProgramState::Pending))]);
    let mut session = daemon.session(&Allowed::ALL);
    let arguments = json!({ "source": "Program customers" });
    let result = session.value("install_program", arguments).await;
    assert_eq!(result["state"], json!("pending"));
    assert_eq!(result["digest"], json!(DIGEST));
    assert_eq!(result["id"], json!("program-customers"));
    assert_eq!(
        result["answer_with"],
        json!("grusmi inbox answer program-customers")
    );
    let approves =
        |call: &Call| matches!(call, Call::ProgramInstall { approve, .. } if approve.is_some());
    assert!(!daemon.calls().iter().any(approves));
}

#[tokio::test]
async fn the_parts_of_a_program_reach_the_daemon() {
    let daemon = Daemon::new(|_| vec![json!(installed(ProgramState::Pending))]);
    let mut session = daemon.session(&[]);
    let sent = json!({ "classify": "To classify", "ana/polite-reply": "To reply" });
    for tool in ["check_program", "install_program"] {
        let arguments = json!({ "source": "Program customers", "parts": sent });
        session.value(tool, arguments).await;
        let alone = json!({ "source": "Program customers", "parts": null });
        session.value(tool, alone).await;
    }
    let received: Vec<Value> = daemon
        .calls()
        .into_iter()
        .map(|call| match call {
            Call::ProgramCheck { parts, .. } | Call::ProgramInstall { parts, .. } => json!(parts),
            other => panic!("unexpected call {other:?}"),
        })
        .collect();
    assert_eq!(received, [sent.clone(), json!({}), sent, json!({})]);
    let wrong = json!({ "source": "Program customers", "parts": { "classify": 3 } });
    assert!(session.call("check_program", wrong).await.0);
}

#[tokio::test]
async fn a_check_installs_nothing() {
    let daemon = Daemon::new(|_| vec![json!(installed(ProgramState::Pending))]);
    let mut session = daemon.session(&[]);
    let arguments = json!({ "source": "Program customers" });
    let result = session.value("check_program", arguments).await;
    assert_eq!(result["dry_run"], json!(true));
    assert!(matches!(daemon.calls()[..], [Call::ProgramCheck { .. }]));
}

#[tokio::test]
async fn an_agent_reads_which_lines_do_not_visit_what_they_name() {
    let found = json!({
        "line": 3,
        "place": "learn.microsoft.com",
        "ways": [{ "node": "docs", "write": "Look up <question> in learn.microsoft.com" }],
    });
    let mut asked = json!(installed(ProgramState::Pending));
    asked["review"] = json!(Review::default());
    asked["review"]["unvisited"] = json!([found]);
    let daemon = Daemon::new(move |_| vec![asked.clone()]);
    let mut session = daemon.session(&[]);
    for tool in ["check_program", "install_program"] {
        let arguments = json!({ "source": "Program customers" });
        let result = session.value(tool, arguments).await;
        assert_eq!(result["review"]["unvisited"], json!([found]), "{tool}");
        assert_eq!(
            result["shown"]["warnings"],
            json!([
                "warning: line 3: a model does this line, and it does not go to learn.microsoft.com. docs goes there: write Look up <question> in learn.microsoft.com"
            ]),
            "{tool}"
        );
    }
}

#[tokio::test]
async fn each_permission_answers_only_its_own_kind() {
    let entries = [
        (
            Allowed::AnswerQuestions,
            json!({ "id": "question-7-aa", "text": "yes" }),
        ),
        (
            Allowed::ApproveActions,
            json!({ "id": "approval-7-bb", "approve": true }),
        ),
        (
            Allowed::ApprovePrograms,
            json!({ "id": "program-customers", "approve": true, "digest": DIGEST }),
        ),
    ];
    for (allowed, _) in &entries {
        for (needed, answer) in &entries {
            let daemon = waiting();
            let mut session = daemon.session(&[*allowed]);
            let (failed, text) = session.call("answer_waiting", answer.clone()).await;
            assert_eq!(failed, allowed != needed, "{allowed:?} {needed:?}: {text}");
            assert_eq!(daemon.calls().len(), if failed { 1 } else { 2 }, "{text}");
            if failed {
                assert!(text.contains("grusmi inbox answer"), "{text}");
            }
        }
    }
}

#[tokio::test]
async fn an_agent_never_approves_a_driver_or_a_digest_it_did_not_name() {
    let daemon = waiting();
    let mut session = daemon.session(&Allowed::ALL);
    let driver = json!({ "id": "driver-customers", "approve": true, "digest": DIGEST });
    let (failed, text) = session.call("answer_waiting", driver).await;
    assert!(failed && text.contains("person"), "{text}");
    let unnamed = json!({ "id": "program-customers", "approve": true });
    let (failed, text) = session.call("answer_waiting", unnamed).await;
    assert!(failed && text.contains("digest"), "{text}");
    assert!(
        daemon
            .calls()
            .iter()
            .all(|call| matches!(call, Call::Inbox))
    );
}

#[tokio::test]
async fn an_answer_reaches_the_daemon_as_it_was_given() {
    let daemon = waiting();
    let mut session = daemon.session(&Allowed::ALL);
    let deny = json!({ "id": "approval-7-bb", "approve": false });
    session.value("answer_waiting", deny).await;
    let reply = json!({ "id": "question-7-aa", "text": "yes" });
    session.value("answer_waiting", reply).await;
    let calls = daemon.calls();
    assert!(
        matches!(calls[1], Call::Approve { deny: true, .. }),
        "{calls:?}"
    );
    assert!(
        matches!(&calls[3], Call::Reply { text, public: false, .. } if text == "yes"),
        "{calls:?}"
    );
}

#[tokio::test]
async fn an_unknown_argument_is_told_to_the_model() {
    let daemon = idle();
    let mut session = daemon.session(&[]);
    let arguments = json!({ "job": 7, "sudo": true });
    let (failed, text) = session.call("stop_job", arguments).await;
    assert!(failed && text.contains("sudo"), "{text}");
    assert!(daemon.calls().is_empty());
}

#[tokio::test]
async fn without_a_daemon_each_call_says_how_to_start_it() {
    let dir = TempDir::new().unwrap();
    let mut session = Session::open(&dir.path().join("none.sock"), &[]);
    assert!(!session.tools().await.is_empty());
    let (failed, text) = session.call("list_programs", json!({})).await;
    assert!(failed && text.contains("grusmi daemon start"), "{text}");
    let (failed, text) = session.call("language_guide", json!({})).await;
    assert!(!failed && text.contains("Program customers"), "{text}");
}
