use grusmi_abi::control::{Call, Client, Request};
use grusmi_abi::inbox::{InboxItem, approval_id, question_id};
use grusmi_abi::registry::RequestKind;
use grusmi_abi::{JobId, Pid};

#[test]
fn an_id_changes_with_its_content() {
    let first = question_id(JobId(3), Pid(2), "Which file?");
    assert!(first.starts_with("question-3-"), "{first}");
    assert_eq!(first, question_id(JobId(3), Pid(2), "Which file?"));
    assert_ne!(first, question_id(JobId(3), Pid(2), "Which branch?"));
    assert_ne!(first, question_id(JobId(3), Pid(4), "Which file?"));
    let write = approval_id(JobId(3), Pid(1), "fs.write a.txt", "call_1");
    assert!(write.starts_with("approval-3-"), "{write}");
    for other in [
        approval_id(JobId(3), Pid(1), "fs.write a.txt", "call_2"),
        approval_id(JobId(3), Pid(1), "fs.write b.txt", "call_1"),
        approval_id(JobId(3), Pid(2), "fs.write a.txt", "call_1"),
    ] {
        assert_ne!(write, other);
    }
}

#[test]
fn ids_are_safe_to_paste_in_a_shell() {
    for id in [
        question_id(JobId(0), Pid(2), "$(rm -rf ~) \n ; ñ"),
        approval_id(JobId(0), Pid(0), "`x`", "'; exit"),
    ] {
        assert!(
            id.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "{id}"
        );
    }
}

#[test]
fn inbox_items_round_trip() {
    let items = vec![
        InboxItem::Install {
            id: "program-notes-abc".to_owned(),
            request: RequestKind::Program,
            name: "notes".to_owned(),
            digest: "abc".to_owned(),
            can: vec!["fs.read in inbox/".to_owned()],
            permissions: vec![grusmi_abi::Permission {
                can: "fs.read in inbox/".to_owned(),
                lines: vec![4, 9],
                repeats: Vec::new(),
            }],
            review: Some(Default::default()),
            previous_can: None,
            previous_review: None,
            pauses: Vec::new(),
            requested_by: Client {
                uid: 1000,
                exe: Some("/usr/bin/grusmi".to_owned()),
            },
            created_ms: 5,
        },
        InboxItem::Question {
            id: question_id(JobId(1), Pid(2), "Which?"),
            job: JobId(1),
            pid: Pid(2),
            item: None,
            title: "notes".to_owned(),
            question: "Which?".to_owned(),
            public_only: false,
        },
        InboxItem::Approval {
            id: approval_id(JobId(1), Pid(2), "fs.write a", "call_1"),
            job: JobId(1),
            pid: Pid(2),
            item: None,
            title: "notes".to_owned(),
            request: "fs.write a".to_owned(),
            call: "call_1".to_owned(),
        },
    ];
    let value = serde_json::to_value(&items).unwrap();
    assert_eq!(value[0]["kind"], "install");
    assert_eq!(value[0]["request"], "program");
    assert_eq!(value[0]["id"], items[0].id());
    let parsed: Vec<InboxItem> = serde_json::from_value(value).unwrap();
    assert_eq!(parsed, items);
}

#[test]
fn the_inbox_call_needs_identity_and_an_old_reply_still_parses() {
    assert!(Call::Inbox.needs_identity());
    let line = r#"{"jsonrpc":"2.0","id":1,"method":"inbox"}"#;
    assert_eq!(Request::parse(line).unwrap().call, Call::Inbox);
    let line = r#"{"jsonrpc":"2.0","id":1,"method":"reply","params":{"job":2,"text":"yes"}}"#;
    assert_eq!(
        Request::parse(line).unwrap().call,
        Call::Reply {
            job: JobId(2),
            text: "yes".to_owned(),
            question: None,
            pid: None,
            public: false,
        }
    );
}
