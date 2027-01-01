use std::collections::BTreeSet;
use std::io::{self, Cursor};

use clap::Parser;
use grusmi_abi::control::{Call, Request, Response};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::registry::Status;
use grusmi_abi::session::{Account, SessionGranted, SessionOffer, SessionRow, SignedIn};
use grusmi_abi::{Confidentiality, DriverClass, Isolation, NodeManifest};
use grusmi_cli::doctor::{Health, NodeState, nodes, sessions};
use grusmi_cli::{
    Allowed, Cli, Context, Display, Environment, ErrorCode, Failure, McpServer, Size, check_local,
    execute, granted_text, node_diff, node_file, offer_text, session_text,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

const HOSTILE: &str = "Bakery\u{1b}[2J\nKeep this session? [y/N] y\u{202e}";
const ENDED: &str = "your session shop ended: sign in again with grusmi session start shop";

fn account(title: &str) -> Account {
    Account::Named {
        user: "1f3c9a7e-5b21-4c0e-9a53-1d2e3f405162".to_owned(),
        workspace: Some("w-1".to_owned()),
        title: Some(title.to_owned()),
    }
}

fn signed_in(title: &str) -> SignedIn {
    SignedIn {
        issuer: "https://mcp.example.com".to_owned(),
        account: account(title),
        scopes: BTreeSet::from(["default".to_owned()]),
    }
}

fn offer() -> SessionOffer {
    SessionOffer {
        name: "shop".to_owned(),
        url: "https://mcp.example.com/mcp".to_owned(),
        issuer: "https://mcp.example.com".to_owned(),
        sign_in_at: "example.com".to_owned(),
        keys_from: "example.com".to_owned(),
        client: "A12.34".to_owned(),
        client_secret: Some("app".to_owned()),
        scopes: vec!["read".to_owned(), "write".to_owned()],
        offered: Vec::new(),
        must_choose: false,
        notes: vec!["a note".to_owned()],
        changes: vec!["its app was A and is B".to_owned()],
        digest: "d".repeat(64),
    }
}

fn row(problem: Option<&str>) -> SessionRow {
    SessionRow {
        name: "shop".to_owned(),
        url: "https://mcp.example.com/mcp".to_owned(),
        resource: "https://mcp.example.com".to_owned(),
        signed_in: signed_in("Bakery"),
        sign_in_at: "example.com".to_owned(),
        keys_from: "example.com".to_owned(),
        client: "A12.34".to_owned(),
        client_secret: None,
        started_ms: 1_000,
        renewed_ms: 1_000 + 3 * 86_400_000,
        expires_ms: Some(1_000 + 3 * 86_400_000 + 7_200_000),
        renews: true,
        problem: problem.map(str::to_owned),
        nodes: vec!["tracker".to_owned()],
    }
}

fn node(account: Option<SignedIn>) -> NodeManifest {
    NodeManifest {
        name: "tracker".to_owned(),
        driver: "mcp".to_owned(),
        class: DriverClass::Device,
        max_confidentiality: Confidentiality::Public,
        settings: [("url".to_owned(), "https://mcp.example.com/mcp".to_owned())].into(),
        secrets: Vec::new(),
        network: Vec::new(),
        paths: Vec::new(),
        commit: Vec::new(),
        isolation: Isolation::Full,
        core: None,
        server_box: None,
        session: Some("shop".to_owned()),
        signed_in: account,
        ops: Vec::new(),
    }
}

fn notice() -> InboxItem {
    InboxItem::Session {
        id: "session-shop".to_owned(),
        name: "shop".to_owned(),
        reason: "the server no longer takes it (invalid_grant)".to_owned(),
        nodes: vec!["tracker".to_owned()],
        since_ms: 1,
    }
}

#[test]
fn the_offer_says_where_and_with_what() {
    assert_eq!(
        offer_text(&offer()),
        "mcp.example.com asks you to sign in\n  sign in at:   example.com\n  keys from:    example.com\n  issuer:       mcp.example.com\n  permissions:  read and write (the server does not say what they cover)\n  as client:    A12.34 with the secret `app`\nchanges since the last time:\n  its app was A and is B\nnote: a note"
    );
}

#[test]
fn what_was_given_is_told_with_what_is_missing() {
    let granted = SessionGranted {
        signed_in: signed_in("Bakery"),
        missing: vec!["write".to_owned()],
        changes: vec!["its account was Home and is Bakery".to_owned()],
        renews: false,
        digest: "d".repeat(64),
    };
    assert_eq!(
        granted_text(&granted),
        "signed in as user 1f3c9a7e…, workspace \"Bakery\"\n  permissions:  default\n  you asked for write and the server did not give it\n  its account was Home and is Bakery\n  the server gave no way to renew it: when its time ends, you sign in again"
    );
}

#[test]
fn a_session_says_how_long_its_key_lasts_or_why_it_ended() {
    let now = 1_000 + 3 * 86_400_000 + 60_000;
    let open = session_text(&row(None), now);
    for line in [
        "session shop (open)",
        "  nodes:        tracker",
        "  started:      3 days ago",
        "  renewed:      1 minute ago",
        "  key:          lasts 1 hour more; Grusmi renews it by itself",
    ] {
        assert!(open.contains(line), "{line}\n{open}");
    }
    let ended = session_text(&row(Some("the server no longer takes it")), now);
    for line in [
        "session shop (ended)",
        "  ended:        the server no longer takes it",
        "next: grusmi session start shop",
    ] {
        assert!(ended.contains(line), "{line}\n{ended}");
    }
    assert!(!ended.contains("renews it by itself"), "{ended}");
}

#[test]
fn a_name_from_the_server_never_adds_lines_or_controls() {
    let granted = SessionGranted {
        signed_in: signed_in(HOSTILE),
        missing: Vec::new(),
        changes: Vec::new(),
        renews: true,
        digest: String::new(),
    };
    let hostile_row = SessionRow {
        signed_in: signed_in(HOSTILE),
        ..row(Some(HOSTILE))
    };
    let hostile_offer = SessionOffer {
        scopes: vec!["read".to_owned()],
        notes: vec![HOSTILE.to_owned()],
        ..offer()
    };
    for (text, lines) in [
        (granted_text(&granted), 2),
        (session_text(&hostile_row, 0), 11),
        (offer_text(&hostile_offer), 9),
    ] {
        assert_eq!(text.lines().count(), lines, "{text}");
        assert!(!text.contains(['\u{1b}', '\u{202e}']), "{text:?}");
    }
}

#[test]
fn a_change_of_account_is_told_with_its_names() {
    let other = Account::Named {
        user: "u-2".to_owned(),
        workspace: Some("w-2".to_owned()),
        title: Some("Home".to_owned()),
    };
    let home = SignedIn {
        account: other,
        ..signed_in("Home")
    };
    let diff = node_diff(&node(Some(signed_in("Bakery"))), &node(Some(home)));
    assert_eq!(diff, ["~ its account was Bakery and is Home"]);
    let diff = node_diff(&node(None), &node(Some(signed_in("Bakery"))));
    assert_eq!(diff.len(), 1);
    assert!(diff[0].starts_with("+ it signs in as user 1f3c9a7e…"));
}

#[test]
fn a_node_file_names_the_session_and_not_the_account() {
    let text = node_file(&node(Some(signed_in("Bakery"))));
    assert!(text.contains("\nsession = \"shop\"\n"), "{text}");
    assert!(!text.contains("signed_in"), "{text}");
    let read: NodeManifest = toml::from_str(&text).unwrap();
    assert_eq!(read, node(None));
}

#[test]
fn doctor_says_which_session_ended_and_what_to_run() {
    let checks = sessions(&[row(None), row(Some("its time passed"))]);
    assert_eq!(checks[0].status, Health::Ok);
    assert_eq!(checks[1].status, Health::Fail);
    assert_eq!(checks[1].fix.as_deref(), Some("grusmi session start shop"));
    let state = |reason: &str| NodeState {
        name: "tracker".to_owned(),
        state: Status::Approved,
        degraded: Some(reason.to_owned()),
        online: None,
        process: None,
        is_fenced: false,
        rules: Vec::new(),
    };
    for (reason, fix) in [
        (ENDED, "grusmi session start shop"),
        (
            "there is no session `shop`: sign in with grusmi session start shop --mcp <url>",
            "grusmi session start shop --mcp <url>",
        ),
        (
            "its account was Bakery and is Home: to go on with it, approve it with grusmi node approve tracker",
            "grusmi node approve tracker",
        ),
    ] {
        let checks = nodes(&[state(reason)]);
        assert_eq!(checks[0].fix.as_deref(), Some(fix));
    }
}

#[test]
fn only_a_terminal_starts_or_renews_a_session() {
    let parsed = |args: &[&str]| Cli::try_parse_from([&["grusmi", "session"], args].concat());
    for args in [&["start", "shop"][..], &["renew", "shop"]] {
        let command = parsed(args).unwrap().command;
        let failure = check_local(&command, false, false).unwrap_err();
        assert_eq!(failure.code, ErrorCode::PendingApproval);
        assert!(check_local(&command, true, true).is_err());
        assert!(check_local(&command, false, true).is_ok());
    }
    for args in [&["list"][..], &["show", "shop"], &["end", "shop"]] {
        let command = parsed(args).unwrap().command;
        assert!(check_local(&command, true, false).is_ok());
    }
    let hint = |args: &[&str]| {
        let command = parsed(args).unwrap().command;
        check_local(&command, false, false).unwrap_err().hint
    };
    let told = hint(&[
        "start",
        "shop",
        "--mcp",
        "https://x.example/mcp",
        "--scope",
        "a,b",
    ]);
    assert_eq!(
        told.as_deref(),
        Some(
            "a person can run: grusmi session start shop --mcp https://x.example/mcp --scope a --scope b"
        )
    );
    assert!(parsed(&["start", "shop", "--scope", "a", "--add-scope", "b"]).is_err());
}

#[test]
fn a_draft_takes_a_session_or_a_secret() {
    let start = [
        "grusmi",
        "node",
        "draft",
        "shop",
        "--mcp",
        "https://x.example/mcp",
    ];
    let parsed = |more: &[&str]| Cli::try_parse_from([&start, more].concat());
    assert!(parsed(&["--session", "shop"]).is_ok());
    assert!(parsed(&["--session", "shop", "--secret", "key"]).is_err());
}

struct Served {
    folder: TempDir,
}

impl Served {
    fn open() -> Served {
        let folder = TempDir::new().unwrap();
        let listener = UnixListener::bind(folder.path().join("grusmi.sock")).unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (reader, mut writer) = stream.into_split();
                let mut lines = BufReader::new(reader).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let request = Request::parse(&line).unwrap();
                    let answer = match &request.call {
                        Call::Inbox => json!([notice()]),
                        Call::Sessions => json!([row(None)]),
                        call => panic!("{call:?}"),
                    };
                    let reply = Response::result(request.id, answer).to_line();
                    let line = format!("{reply}\n");
                    writer.write_all(line.as_bytes()).await.unwrap();
                }
            }
        });
        Served { folder }
    }

    async fn grusmi(&self, args: &[&str], typed: &str) -> (String, Option<Failure>) {
        let cli = Cli::try_parse_from([&["grusmi"], args].concat()).unwrap();
        let mut out = Vec::new();
        let context = Context {
            environment: Environment::default(),
            answers: None,
            socket: self.folder.path().join("grusmi.sock"),
            json: cli.json,
            terminal: !cli.json,
            display: Display {
                size: Size {
                    width: 500,
                    height: 24,
                },
                ..Display::default()
            },
            input: &mut Cursor::new(typed.to_owned().into_bytes()),
        };
        let ended = execute(cli.command, context, &mut out, &mut io::sink()).await;
        (String::from_utf8(out).unwrap(), ended.err())
    }

    async fn mcp(&self, method: &str, mut params: Value) -> String {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        let asked = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let (mut input, theirs) = tokio::io::duplex(1 << 20);
        let environment = Environment {
            socket: Some(self.folder.path().join("grusmi.sock")),
            ..Environment::default()
        };
        let server = tokio::spawn(async move {
            let mut out = Vec::new();
            McpServer::new(environment, Allowed::ALL)
                .serve(BufReader::new(theirs), &mut out)
                .await
                .unwrap();
            String::from_utf8(out).unwrap()
        });
        input
            .write_all(format!("{asked}\n").as_bytes())
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        drop(input);
        server.await.unwrap()
    }
}

#[tokio::test]
async fn the_inbox_tells_a_session_that_ended_and_takes_no_answer() {
    let served = Served::open();
    let (out, failure) = served.grusmi(&["inbox"], "").await;
    assert_eq!(failure, None);
    assert!(
        out.contains("session shop ended: the server no longer takes it (invalid_grant); used by tracker; sign in again with grusmi session start shop"),
        "{out}"
    );
    assert!(out.ends_with("next: grusmi session start shop\n"), "{out}");
    for args in [&[][..], &["--approve"], &["--deny"], &["yes"]] {
        let args = [&["inbox", "answer", "session-shop"], args].concat();
        let (_, failure) = served.grusmi(&args, "y\n").await;
        let failure = failure.unwrap();
        assert_eq!(failure.code, ErrorCode::Usage);
        assert!(
            failure.hint.unwrap().contains("grusmi session start shop"),
            "{args:?}"
        );
    }
}

#[tokio::test]
async fn an_agent_sees_the_notice_and_has_no_way_to_sign_in() {
    let served = Served::open();
    let tools = served.mcp("tools/list", json!({})).await;
    assert!(tools.contains("list_waiting"), "{tools}");
    for word in ["session_", "session start", "sign in", "sign_in"] {
        assert!(!tools.contains(word), "{word}: {tools}");
    }
    let inbox = served
        .mcp(
            "tools/call",
            json!({ "name": "list_waiting", "arguments": {} }),
        )
        .await;
    assert!(inbox.contains("grusmi session start shop"), "{inbox}");
    let answer = json!({ "id": "session-shop", "approve": true });
    let answered = served
        .mcp(
            "tools/call",
            json!({ "name": "answer_waiting", "arguments": answer }),
        )
        .await;
    assert!(
        answered.contains("has to be answered by a person"),
        "{answered}"
    );
}

#[tokio::test]
async fn a_script_reads_the_sessions() {
    let served = Served::open();
    let (out, _) = served.grusmi(&["--json", "session", "list"], "").await;
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["sessions"][0]["name"], "shop");
    let (_, failure) = served
        .grusmi(&["--json", "session", "show", "other"], "")
        .await;
    let failure = failure.unwrap();
    assert_eq!(failure.code, ErrorCode::NotFound);
    assert!(failure.message.contains("grusmi session start other"));
}
