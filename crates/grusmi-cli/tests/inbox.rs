use std::io::{self, BufRead, Cursor, Read};
use std::path::Path;

use clap::Parser;
use grusmi_abi::Permission;
use grusmi_abi::control::{Call, Client, NOT_WAITING, Request, Response, RpcError};
use grusmi_abi::device::OpClass;
use grusmi_abi::inbox::{InboxItem, approval_id, question_id};
use grusmi_abi::registry::{RegistryView, RequestKind};
use grusmi_abi::review::{Action, DataFlow, ModelStep, Review};
use grusmi_abi::schedule::Pausing;
use grusmi_abi::{Item, JobId, Pid};
use grusmi_cli::{Cli, Context, ErrorCode, Failure, execute};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::task::JoinHandle;

const QUESTION: &str = "Which file?";
const WRITE: &str = "fs.write a.txt (rule ask-writes)";
const INSTALL: &str = "program-notes-abcdef123456";
const DIGEST: &str = "abcdef1234567890abcdef1234567890abcdef1234567890abcdef1234567890";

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

fn asked() -> String {
    question_id(JobId(3), Pid(2), QUESTION)
}

fn wanted() -> String {
    approval_id(JobId(4), Pid(2), WRITE, "call_1")
}

fn permission(can: &str) -> Permission {
    Permission {
        can: can.to_owned(),
        lines: vec![5, 8],
        repeats: Vec::new(),
    }
}

fn items() -> Vec<InboxItem> {
    vec![
        InboxItem::Question {
            id: asked(),
            job: JobId(3),
            pid: Pid(2),
            item: None,
            title: "fix".to_owned(),
            question: QUESTION.to_owned(),
            public_only: false,
        },
        InboxItem::Approval {
            id: wanted(),
            job: JobId(4),
            pid: Pid(2),
            item: None,
            title: "migrate".to_owned(),
            request: WRITE.to_owned(),
            call: "call_1".to_owned(),
        },
        InboxItem::Install {
            id: INSTALL.to_owned(),
            request: RequestKind::Program,
            name: "notes".to_owned(),
            digest: DIGEST.to_owned(),
            can: vec!["fs.write in notes/".to_owned()],
            permissions: vec![permission("fs.write in notes/")],
            review: None,
            previous_can: None,
            previous_review: None,
            requested_by: Client {
                uid: 1000,
                exe: Some("/usr/bin/agent".to_owned()),
            },
            created_ms: 1,
            pauses: Vec::new(),
        },
    ]
}

fn daemon(socket: &Path, items: Vec<InboxItem>, refuse: bool) -> JoinHandle<Vec<Call>> {
    let listener = UnixListener::bind(socket).unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let mut seen = Vec::new();
        while let Ok(Some(line)) = lines.next_line().await {
            let request = Request::parse(&line).unwrap();
            let reply = match &request.call {
                Call::Inbox => Response::result(request.id, json!(items)),
                Call::Registry => Response::result(request.id, json!(RegistryView::default())),
                _ if refuse => Response::error(
                    json!(request.id),
                    RpcError::new(NOT_WAITING, "nobody is waiting"),
                ),
                _ => Response::result(request.id, json!({})),
            };
            writer
                .write_all(format!("{}\n", reply.to_line()).as_bytes())
                .await
                .unwrap();
            seen.push(request.call);
        }
        seen
    })
}

struct Ran {
    result: Result<u8, Failure>,
    out: String,
    decided: Vec<Call>,
}

async fn ran(
    args: &[&str],
    items: Vec<InboxItem>,
    refuse: bool,
    terminal: bool,
    input: &mut (dyn BufRead + Send),
) -> Ran {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let server = daemon(&socket, items, refuse);
    let cli = Cli::try_parse_from(std::iter::once("grusmi").chain(args.iter().copied())).unwrap();
    let mut out = Vec::new();
    let context = Context {
        environment: grusmi_cli::Environment::default(),
        answers: None,
        socket: socket.clone(),
        json: cli.json,
        terminal,
        display: grusmi_cli::Display {
            size: grusmi_cli::Size {
                width: 500,
                height: 24,
            },
            ..grusmi_cli::Display::default()
        },
        input,
    };
    let result = execute(cli.command, context, &mut out, &mut io::sink()).await;
    let decided = server
        .await
        .unwrap()
        .into_iter()
        .filter(|call| !matches!(call, Call::Inbox | Call::Registry))
        .collect();
    Ran {
        result,
        out: String::from_utf8(out).unwrap(),
        decided,
    }
}

async fn answer(args: &[&str]) -> Ran {
    let args: Vec<&str> = ["inbox", "answer"]
        .into_iter()
        .chain(args.iter().copied())
        .collect();
    ran(&args, items(), false, false, &mut Untouchable).await
}

async fn typed(id: &str, input: &str) -> Ran {
    let mut input = Cursor::new(input.as_bytes().to_vec());
    ran(&["inbox", "answer", id], items(), false, true, &mut input).await
}

fn reply() -> Call {
    Call::Reply {
        job: JobId(3),
        text: "notes.txt".to_owned(),
        question: Some(QUESTION.to_owned()),
        pid: Some(Pid(2)),
        public: false,
    }
}

fn public_reply() -> Call {
    Call::Reply {
        job: JobId(3),
        text: "notes.txt".to_owned(),
        question: Some(QUESTION.to_owned()),
        pid: Some(Pid(2)),
        public: true,
    }
}

fn decision(deny: bool) -> Call {
    Call::Approve {
        job: JobId(4),
        pid: Pid(2),
        request: WRITE.to_owned(),
        call: "call_1".to_owned(),
        deny,
    }
}

fn install() -> Call {
    Call::RequestApprove {
        id: INSTALL.to_owned(),
        digest: DIGEST.to_owned(),
    }
}

#[tokio::test]
async fn an_empty_inbox_says_so() {
    let ran = ran(&["inbox"], Vec::new(), false, false, &mut Untouchable).await;
    assert_eq!(ran.result, Ok(0));
    assert_eq!(ran.out, "nothing is waiting for you\n");
}

#[tokio::test]
async fn the_inbox_lists_what_waits_and_how_to_answer() {
    let ran = ran(&["inbox"], items(), false, false, &mut Untouchable).await;
    assert_eq!(ran.result, Ok(0));
    let lines: Vec<&str> = ran.out.lines().collect();
    assert!(lines[0].starts_with("ID "), "{}", ran.out);
    for (line, id, text) in [
        (lines[1], asked(), "job 3 (fix) asks: Which file?"),
        (
            lines[2],
            wanted(),
            "job 4 (migrate) wants to fs.write a.txt (rule ask-writes)",
        ),
        (
            lines[3],
            INSTALL.to_owned(),
            "install program notes: fs.write in notes/ (lines 5, 8)",
        ),
    ] {
        assert!(line.starts_with(&id), "{line}");
        assert!(line.ends_with(text), "{line}");
    }
    assert!(
        ran.out.ends_with("next: grusmi inbox answer <id>\n"),
        "{}",
        ran.out
    );
}

#[tokio::test]
async fn the_inbox_never_prints_control_characters() {
    let hostile = vec![InboxItem::Question {
        id: asked(),
        job: JobId(3),
        pid: Pid(2),
        item: None,
        title: "fix\x1b[2J".to_owned(),
        question: "why\x1b[1F\n?".to_owned(),
        public_only: false,
    }];
    let ran = ran(&["inbox"], hostile, false, false, &mut Untouchable).await;
    assert!(
        !ran.out.chars().any(|c| c.is_control() && c != '\n'),
        "{:?}",
        ran.out
    );
    assert_eq!(ran.out.lines().count(), 3, "{:?}", ran.out);
}

#[tokio::test]
async fn the_inbox_json_has_the_items() {
    let ran = ran(
        &["--json", "inbox"],
        items(),
        false,
        false,
        &mut Untouchable,
    )
    .await;
    let value: Value = serde_json::from_str(&ran.out).unwrap();
    assert_eq!(value["schema"], json!(1));
    for (told, item) in value["items"].as_array().unwrap().iter().zip(items()) {
        for (key, wanted) in json!(item).as_object().unwrap() {
            assert_eq!(told[key], *wanted, "{key}");
        }
    }
}

#[tokio::test]
async fn each_kind_is_answered_with_its_options() {
    let cases: [(Vec<String>, Call, &str); 5] = [
        (vec![asked(), "notes.txt".to_owned()], reply(), "replied"),
        (
            vec![wanted(), "--approve".to_owned()],
            decision(false),
            "approved",
        ),
        (
            vec![wanted(), "--deny".to_owned()],
            decision(true),
            "denied",
        ),
        (
            vec![INSTALL.to_owned(), "--digest".to_owned(), DIGEST.to_owned()],
            install(),
            "approved",
        ),
        (
            vec![INSTALL.to_owned(), "--deny".to_owned()],
            Call::RequestDeny {
                id: INSTALL.to_owned(),
            },
            "denied",
        ),
    ];
    for (args, call, verdict) in cases {
        let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
        let text = answer(&args).await;
        assert_eq!(text.result, Ok(0), "{args:?}");
        assert_eq!(text.decided, [call], "{args:?}");
        assert!(text.out.contains(verdict), "{args:?}: {}", text.out);
        args.push("--json");
        let value: Value = serde_json::from_str(&answer(&args).await.out).unwrap();
        assert_eq!(
            value,
            json!({ "schema": 1, "answered": args[0], "verdict": verdict })
        );
    }
}

#[tokio::test]
async fn a_wrong_kind_of_answer_is_a_usage_error() {
    let (asked, wanted) = (asked(), wanted());
    for args in [
        vec![asked.as_str(), "--approve"],
        vec![asked.as_str()],
        vec![wanted.as_str(), "yes"],
        vec![wanted.as_str()],
        vec![wanted.as_str(), "--digest", DIGEST],
        vec![INSTALL, "yes"],
        vec![INSTALL],
    ] {
        let ran = answer(&args).await;
        assert_eq!(ran.result.unwrap_err().code, ErrorCode::Usage, "{args:?}");
        assert!(ran.decided.is_empty(), "{args:?}: {:?}", ran.decided);
    }
}

#[tokio::test]
async fn an_install_needs_its_digest_without_a_terminal() {
    let ran = answer(&[INSTALL, "--approve"]).await;
    let failure = ran.result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::Usage);
    assert_eq!(
        failure.hint,
        Some(format!(
            "approve with: grusmi inbox answer {INSTALL} --digest {DIGEST}"
        ))
    );
    assert!(ran.decided.is_empty());
}

#[tokio::test]
async fn an_unknown_id_is_not_found() {
    let ran = answer(&["question-9-ffffff", "yes"]).await;
    assert_eq!(ran.result.unwrap_err().code, ErrorCode::NotFound);
    assert!(ran.decided.is_empty());
}

#[tokio::test]
async fn an_answer_the_daemon_refuses_is_a_failure() {
    let id = asked();
    let args = ["inbox", "answer", &id, "notes.txt"];
    let ran = ran(&args, items(), true, false, &mut Untouchable).await;
    let failure = ran.result.unwrap_err();
    assert_eq!(failure.message, "nobody is waiting");
    assert_eq!(failure.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn on_a_terminal_each_kind_is_shown_and_asked() {
    let question = typed(&asked(), "notes.txt\n").await;
    assert_eq!(question.decided, [reply()], "{}", question.out);
    assert!(question.out.contains(QUESTION), "{}", question.out);
    let approved = typed(&wanted(), "y\n").await;
    assert_eq!(approved.decided, [decision(false)]);
    assert!(approved.out.contains(WRITE), "{}", approved.out);
    assert_eq!(typed(&wanted(), "no\n").await.decided, [decision(true)]);
    let program = typed(INSTALL, "yes\n").await;
    assert_eq!(program.decided, [install()]);
    for part in [
        "    fs.write in notes/  lines 5, 8",
        DIGEST,
        "uid 1000 running /usr/bin/agent",
        "next: grusmi run notes",
    ] {
        assert!(program.out.contains(part), "{part}: {}", program.out);
    }
}

#[tokio::test]
async fn an_empty_line_leaves_it_pending() {
    for id in [asked(), wanted(), INSTALL.to_owned()] {
        for input in ["", "\n"] {
            let ran = typed(&id, input).await;
            let failure = ran.result.unwrap_err();
            assert_eq!(failure.code, ErrorCode::PendingApproval, "{id}");
            assert_eq!(failure.code.exit(), 3);
            assert!(ran.decided.is_empty(), "{id}: {:?}", ran.decided);
        }
    }
}

#[tokio::test]
async fn an_answer_is_public_only_when_the_person_says_so() {
    let id = asked();
    let quiet = answer(&[&id, "notes.txt"]).await;
    assert_eq!(quiet.decided, [reply()]);
    let public = answer(&[&id, "notes.txt", "--public"]).await;
    assert_eq!(public.result, Ok(0));
    assert_eq!(public.decided, [public_reply()]);
    assert!(public.out.contains("replied as public"), "{}", public.out);
}

#[tokio::test]
async fn only_the_answer_to_a_question_can_be_public() {
    for args in [
        vec![wanted(), "--public".to_owned()],
        vec![INSTALL.to_owned(), "--public".to_owned()],
    ] {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let ran = answer(&args).await;
        let failure = ran.result.unwrap_err();
        assert_eq!(failure.code, ErrorCode::Usage, "{args:?}");
        assert!(ran.decided.is_empty());
    }
}

#[tokio::test]
async fn a_terminal_asks_whether_the_answer_is_public() {
    for (input, call) in [
        ("notes.txt\n", reply()),
        ("notes.txt\n\n", reply()),
        ("notes.txt\nn\n", reply()),
        ("notes.txt\ny\n", public_reply()),
        ("notes.txt\nYes\n", public_reply()),
    ] {
        let ran = typed(&asked(), input).await;
        assert_eq!(ran.decided, [call], "{input:?}");
        assert!(
            ran.out.contains("is it public? [y/N"),
            "{input:?}: {}",
            ran.out
        );
    }
}

#[tokio::test]
async fn a_terminal_does_not_ask_what_the_option_already_says() {
    let mut input = Cursor::new(b"notes.txt\n".to_vec());
    let id = asked();
    let args = ["inbox", "answer", &id, "--public"];
    let ran = ran(&args, items(), false, true, &mut input).await;
    assert_eq!(ran.decided, [public_reply()]);
    assert!(!ran.out.contains("is it public?"), "{}", ran.out);
}

#[tokio::test]
async fn a_question_that_needs_a_public_answer_says_it_before_the_answer() {
    let needy = || {
        vec![InboxItem::Question {
            id: asked(),
            job: JobId(3),
            pid: Pid(2),
            item: None,
            title: "fix".to_owned(),
            question: QUESTION.to_owned(),
            public_only: true,
        }]
    };
    let warning = "the job fails unless the answer is public";
    let listed = ran(&["inbox"], needy(), false, false, &mut Untouchable).await;
    assert!(listed.out.contains(warning), "{}", listed.out);
    let mut input = Cursor::new(b"notes.txt\ny\n".to_vec());
    let id = asked();
    let args = ["inbox", "answer", &id];
    let shown = ran(&args, needy(), false, true, &mut input).await;
    assert!(
        shown.out.find(warning).unwrap() < shown.out.find("is it public?").unwrap(),
        "{}",
        shown.out
    );
    assert_eq!(shown.decided, [public_reply()]);
}

fn sharing_items() -> Vec<InboxItem> {
    let mut items = items();
    if let InboxItem::Install {
        review,
        previous_review,
        ..
    } = &mut items[2]
    {
        *previous_review = Some(Box::default());
        *review = Some(Box::new(Review {
            actions: vec![Action {
                class: Some(OpClass::Emit),
                can: "mail.send".to_owned(),
                destinations: vec!["team@example.com".to_owned()],
                lines: vec![6],
            }],
            flows: vec![DataFlow {
                source: "reports/".to_owned(),
                destination: "team@example.com".to_owned(),
                confidential: true,
                untrusted: true,
                shares: vec!["Share reports/ with team@example.com".to_owned()],
                lines: vec![6],
            }],
            ..Review::default()
        }));
    }
    items
}

#[tokio::test]
async fn the_inbox_says_where_confidential_data_would_go() {
    let ran = ran(&["inbox"], sharing_items(), false, false, &mut Untouchable).await;
    let line = ran.out.lines().nth(3).unwrap();
    assert!(
        line.ends_with(
            "install program notes: fs.write in notes/ (lines 5, 8); CONFIDENTIAL data goes to team@example.com; untrusted text goes to team@example.com"
        ),
        "{line}"
    );
}

#[tokio::test]
async fn the_inbox_says_every_risk_and_the_answer_warns_of_what_no_node_offers() {
    let mut items = sharing_items();
    let InboxItem::Install {
        review: Some(review),
        ..
    } = &mut items[2]
    else {
        panic!("not an install");
    };
    let action = |class: Option<OpClass>, can: &str| Action {
        class,
        can: can.to_owned(),
        destinations: Vec::new(),
        lines: vec![7],
    };
    review.actions.extend([
        action(Some(OpClass::Commit), "bank.pay"),
        action(None, "chat.post in a/"),
        action(None, "sys_tell"),
    ]);
    review.models.push(ModelStep {
        line: 7,
        tools: vec!["mail.send".to_owned()],
        can_send: true,
        agent: None,
    });
    let listed = ran(&["inbox"], items.clone(), false, false, &mut Untouchable).await;
    let line = listed.out.lines().nth(3).unwrap();
    assert!(
        line.ends_with(
            "; CONFIDENTIAL data goes to team@example.com; untrusted text goes to team@example.com; cannot be undone: bank.pay; a model can send data out by its own choice; no active node offers chat.post"
        ),
        "{line}"
    );
    let args = ["inbox", "answer", INSTALL];
    let mut input = Cursor::new(b"no\n".to_vec());
    let answered = ran(&args, items, false, true, &mut input).await;
    let warning = "warning: no active node offers chat.post";
    assert!(answered.out.contains(warning), "{}", answered.out);
    assert!(
        !answered.out.contains("offers sys_tell"),
        "{}",
        answered.out
    );
}

#[tokio::test]
async fn an_answer_in_the_inbox_shows_the_review_and_what_changed() {
    let args = ["inbox", "answer", INSTALL];
    let mut input = Cursor::new(b"no\n".to_vec());
    let ran = ran(&args, sharing_items(), false, true, &mut input).await;
    for part in [
        "    emit  mail.send to team@example.com  line 6",
        "                  allowed by: Share reports/ with team@example.com",
        "    warning: what goes to team@example.com is mixed with untrusted text",
        "  + does: emit mail.send to team@example.com",
        "  + leaves: CONFIDENTIAL reports/ to team@example.com, untrusted (Share reports/ with team@example.com)",
    ] {
        assert!(ran.out.contains(part), "{part}: {}", ran.out);
    }
}

#[tokio::test]
async fn a_question_of_a_loop_names_its_item_and_is_answered_to_it() {
    let question = |pid: u64, number: u32| InboxItem::Question {
        id: question_id(JobId(3), Pid(pid), QUESTION),
        job: JobId(3),
        pid: Pid(pid),
        item: Some(Item { number, total: 2 }),
        title: "fix".to_owned(),
        question: QUESTION.to_owned(),
        public_only: false,
    };
    let waiting = || vec![question(5, 1), question(6, 2)];
    let Ran { out, .. } = ran(&["inbox"], waiting(), false, false, &mut Untouchable).await;
    for number in [1, 2] {
        let told = format!("job 3 (fix), item {number} of 2, asks: {QUESTION}");
        assert!(out.contains(&told), "{out}");
    }
    let id = question_id(JobId(3), Pid(6), QUESTION);
    let args = ["inbox", "answer", &id, "notes.txt"];
    let Ran { decided, .. } = ran(&args, waiting(), false, false, &mut Untouchable).await;
    let answered = decided.iter().any(
        |call| matches!(call, Call::Reply { pid: Some(Pid(6)), text, .. } if text == "notes.txt"),
    );
    assert!(answered, "{decided:?}");
}

#[tokio::test]
async fn the_inbox_names_the_schedules_that_an_update_pauses() {
    let mut items = items();
    if let InboxItem::Install { pauses, .. } = &mut items[2] {
        pauses.push(Pausing {
            schedule: "rain".to_owned(),
            reason: "`notes` now asks for input `day`".to_owned(),
        });
    }
    let listed = ran(&["inbox"], items.clone(), false, false, &mut Untouchable).await;
    let line = listed.out.lines().nth(3).unwrap();
    assert!(line.ends_with("; pauses schedule `rain`"), "{line}");
    let mut input = Cursor::new(b"no\n".to_vec());
    let args = ["inbox", "answer", INSTALL];
    let asked = ran(&args, items, false, true, &mut input).await;
    let warning = "warning: this version pauses schedule `rain`: `notes` now asks for input `day`";
    assert!(asked.out.contains(warning), "{}", asked.out);
}

#[tokio::test]
async fn an_approval_from_a_loop_says_which_item_asks() {
    let mut items = items();
    items.truncate(2);
    let InboxItem::Approval { item, .. } = &mut items[1] else {
        panic!("{items:?}");
    };
    *item = Some(Item {
        number: 2,
        total: 3,
    });
    let Ran { out, .. } = ran(&["inbox"], items, false, false, &mut Untouchable).await;
    let told = format!("job 4 (migrate), item 2 of 3, wants to {WRITE}");
    assert!(out.contains(&told), "{out}");
}
