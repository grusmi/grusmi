mod support;

use grusmi_abi::control::{Call, Client, Installed, JobStatus, NOT_WAITING, RpcError};
use grusmi_abi::inbox::{InboxItem, approval_id, question_id};
use grusmi_abi::registry::RequestKind;
use grusmi_abi::{JobId, Pid};
use grusmi_runtime::Cores;
use grusmid::{Handle, start};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use support::{
    call, configured, crash, exit, finished, run, run_task, scripted, wait_until, with_file,
    with_files, write,
};
use tempfile::TempDir;

const NOTES: &str = "Program notes\nCan sys_mem_write\n\nWrite a note, into t\nReturn t\n";
const GUARDED: &str = "[profiles.guarded]\n[[profiles.guarded.rules]]\nname = \"migrations\"\nop = \"fs.write\"\npath = \"migrations/**\"\naction = \"ask\"\ntimeout = \"10m\"\n\n[users.cli]\ncapabilities = [\"tool:*\", \"resource:*\"]\nprofile = \"guarded\"\n";
const MIGRATION: &str = "fs.write migrations/001.sql (rule migrations)";

fn operator() -> Client {
    Client {
        uid: 1000,
        exe: Some("/usr/bin/grusmi".to_owned()),
    }
}

async fn registry(handle: &Handle, call: Call) -> Result<Value, RpcError> {
    handle.registry(operator(), call).await
}

async fn inbox(handle: &Handle) -> Vec<InboxItem> {
    serde_json::from_value(registry(handle, Call::Inbox).await.unwrap()).unwrap()
}

async fn asking(count: usize) -> (TempDir, grusmid::Started) {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![
        (
            "Consult",
            vec![
                call(0, "sys_request_human", json!({ "question": "Which file?" })),
                exit(1, "ok"),
            ],
        ),
        (
            "Migrate",
            vec![write(0, "migrations/001.sql", "x"), exit(1, "done")],
        ),
    ]);
    let daemon = start(with_files(&state, GUARDED), cores).await.unwrap();
    let programs = [
        ("ask", "sys_request_human", "Consult first"),
        ("migrate", "fs.write", "Migrate"),
    ];
    for (name, can, instruction) in programs.into_iter().take(count) {
        run_task(&daemon.handle, name, can, instruction).await;
    }
    wait_until(&daemon.handle, |result| {
        result
            .jobs
            .iter()
            .filter(|row| row.question.is_some())
            .count()
            == count
    })
    .await;
    (state, daemon)
}

#[tokio::test]
async fn the_inbox_lists_questions_approvals_and_installs() {
    let (_state, daemon) = asking(2).await;
    let handle = &daemon.handle;
    let staged: Installed = serde_json::from_value(
        registry(
            handle,
            Call::ProgramInstall {
                source: NOTES.to_owned(),
                approve: None,
                parts: BTreeMap::new(),
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();

    let items = inbox(handle).await;

    assert_eq!(items.len(), 3, "{items:?}");
    assert_eq!(
        items[0],
        InboxItem::Question {
            id: question_id(JobId(1), grusmi_abi::Pid(0), "Which file?"),
            job: JobId(1),
            pid: grusmi_abi::Pid(0),
            item: None,
            title: "ask".to_owned(),
            question: "Which file?".to_owned(),
            public_only: false,
        }
    );
    assert_eq!(
        items[1],
        InboxItem::Approval {
            id: approval_id(JobId(2), Pid(1), MIGRATION, "call_0_0"),
            job: JobId(2),
            pid: Pid(1),
            item: None,
            title: "migrate".to_owned(),
            request: MIGRATION.to_owned(),
            call: "call_0_0".to_owned(),
        }
    );
    let InboxItem::Install {
        id,
        request,
        name,
        digest,
        can,
        permissions,
        requested_by,
        ..
    } = &items[2]
    else {
        panic!("{:?}", items[2]);
    };
    assert_eq!(Some(id), staged.request.as_ref());
    assert_eq!(*request, RequestKind::Program);
    assert_eq!((name.as_str(), digest), ("notes", &staged.digest));
    assert_eq!(can, &["sys_mem_write"]);
    assert_eq!(permissions, &staged.permissions);
    assert_eq!(permissions[0].can, "sys_mem_write");
    assert_eq!(permissions[0].lines.len(), 1);
    assert_eq!(requested_by, &operator());
}

#[tokio::test]
async fn an_answered_item_leaves_the_inbox() {
    let (_state, daemon) = asking(1).await;
    let handle = &daemon.handle;
    assert_eq!(inbox(handle).await.len(), 1);
    handle
        .call(Call::Reply {
            job: JobId(1),
            text: "notes.txt".to_owned(),
            question: Some("Which file?".to_owned()),
            pid: None,
            public: false,
        })
        .await
        .unwrap();
    assert!(inbox(handle).await.is_empty());
}

#[tokio::test]
async fn a_reply_to_a_question_that_changed_is_refused() {
    let (_state, daemon) = asking(1).await;
    let handle = &daemon.handle;
    let error = handle
        .call(Call::Reply {
            job: JobId(1),
            text: "main".to_owned(),
            question: Some("Which branch?".to_owned()),
            pid: None,
            public: false,
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, NOT_WAITING, "{error:?}");
    assert_eq!(inbox(handle).await.len(), 1);
}

#[tokio::test]
async fn the_job_list_names_the_command_that_answers_an_approval() {
    let (_state, daemon) = asking(2).await;
    let result = support::ps(&daemon.handle).await;
    let id = approval_id(JobId(2), Pid(1), MIGRATION, "call_0_0");
    assert_eq!(
        result.jobs[1].question,
        Some(format!(
            "approve {MIGRATION}? (grusmi inbox answer {id} --approve)"
        ))
    );
}

const BRANCHES: &str = "Program branches\nCan fs.write in notes/\n\nIn parallel:\n  Write the danger\n  Write the safe one, into b\nReturn b\n";

#[tokio::test]
async fn an_approval_only_reaches_the_branch_that_asked() {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let file = format!(
        "[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n\n[profiles.guarded]\n[[profiles.guarded.rules]]\nname = \"writes\"\nop = \"fs.write\"\naction = \"ask\"\ntimeout = \"10m\"\n\n[users.cli]\ncapabilities = [\"tool:*\", \"resource:*\"]\nprofile = \"guarded\"\n",
        root.path()
    );
    let branch = |path: &str| {
        vec![
            call(0, "fs.write", json!({ "path": path, "content": "x" })),
            exit(1, "written"),
        ]
    };
    let (cores, _) = scripted(vec![
        ("Program branches, line 5", branch("notes/danger.txt")),
        ("Program branches, line 6", branch("notes/safe.txt")),
    ]);
    let daemon = start(with_file(&state, &file), cores).await.unwrap();
    let handle = &daemon.handle;
    support::install_program(handle, BRANCHES).await;
    let run = Call::RunProgram {
        name: "branches".to_owned(),
        digest: None,
        arguments: Default::default(),
        confidential: Vec::new(),
        request_id: None,
    };
    registry(handle, run).await.unwrap();
    let mut items = Vec::new();
    for _ in 0..500 {
        items = inbox(handle).await;
        if items.len() == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let approvals: Vec<(Pid, &str, &str)> = items
        .iter()
        .filter_map(|item| match item {
            InboxItem::Approval {
                pid, request, call, ..
            } => Some((*pid, request.as_str(), call.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(approvals.len(), 2, "{items:?}");
    assert_ne!(approvals[0].0, approvals[1].0);
    assert_eq!(approvals[0].2, approvals[1].2);
    let (pid, request, call) = *approvals
        .iter()
        .find(|(_, request, _)| request.contains("safe.txt"))
        .unwrap();

    handle
        .call(Call::Approve {
            job: JobId(1),
            pid,
            request: request.to_owned(),
            call: call.to_owned(),
            deny: false,
        })
        .await
        .unwrap();

    let safe = root.path().join("notes/safe.txt");
    for _ in 0..500 {
        if safe.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(safe.exists());
    assert!(!root.path().join("notes/danger.txt").exists());
    let left = inbox(handle).await;
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(
        matches!(&left[0], InboxItem::Approval { request, .. } if request.contains("danger.txt")),
        "{left:?}"
    );
}

const QUESTIONS: &str = "Program branches\nCan sys_request_human\n\nIn parallel:\n  Consult red\n  Consult blue, into blue\n\nReturn blue\n";

fn asks(question: &str) -> support::Reply {
    call(0, "sys_request_human", json!({ "question": question }))
}

async fn two_questions(first: &str, second: &str) -> (TempDir, grusmid::Started) {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![
        ("Consult red", vec![asks(first), exit(1, "red done")]),
        ("Consult blue", vec![asks(second), exit(1, "blue done")]),
    ]);
    let daemon = start(configured(&state, ""), cores).await.unwrap();
    run(&daemon.handle, "branches", QUESTIONS).await;
    for _ in 0..500 {
        if inbox(&daemon.handle).await.len() == 2 {
            return (state, daemon);
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("{:?}", inbox(&daemon.handle).await);
}

async fn answer(handle: &Handle, question: &str) -> Result<Value, RpcError> {
    handle
        .call(Call::Reply {
            job: JobId(1),
            text: "yes".to_owned(),
            question: Some(question.to_owned()),
            pid: None,
            public: false,
        })
        .await
}

#[tokio::test]
async fn two_branches_that_ask_at_once_each_get_their_answer() {
    let (_state, daemon) = two_questions("red?", "blue?").await;
    answer(&daemon.handle, "blue?").await.unwrap();
    let left = inbox(&daemon.handle).await;
    assert!(
        matches!(&left[..], [InboxItem::Question { question, .. }] if question == "red?"),
        "{left:?}"
    );
    answer(&daemon.handle, "red?").await.unwrap();
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
}

#[tokio::test]
async fn the_same_question_from_two_branches_is_answered_twice() {
    let (_state, daemon) = two_questions("sure?", "sure?").await;
    answer(&daemon.handle, "sure?").await.unwrap();
    assert_eq!(inbox(&daemon.handle).await.len(), 1);
    answer(&daemon.handle, "sure?").await.unwrap();
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
}

const ASKING_LOOP: &str = "Program asking\nInput names: x, as a list of text\n\nFor each name in {names}, up to 2 at once, collecting reply into replies:\n  Tell the operator {name}\n  Ask the operator \"Proceed?\", into reply\nReturn replies\n";

#[tokio::test]
async fn the_same_question_of_two_items_is_answered_to_each_one() {
    let state = TempDir::new().unwrap();
    let options = configured(&state, "[kernel]\nmultiprogramming = 2\n");
    let daemon = start(options, Cores::new()).await.unwrap();
    let handle = &daemon.handle;
    support::install_program(handle, ASKING_LOOP).await;
    let run = Call::RunProgram {
        name: "asking".to_owned(),
        digest: None,
        arguments: [("names".to_owned(), r#"["one","two"]"#.to_owned())].into(),
        confidential: Vec::new(),
        request_id: None,
    };
    registry(handle, run).await.unwrap();
    let asked = |items: &[InboxItem]| -> Vec<(String, u64, u32)> {
        let items = items.iter();
        items
            .map(|item| match item {
                InboxItem::Question {
                    id,
                    pid,
                    item: Some(item),
                    ..
                } => (id.clone(), pid.0, item.number),
                other => panic!("{other:?}"),
            })
            .collect()
    };
    let waiting = asked(&inbox(handle).await);
    assert_eq!(waiting.len(), 2, "{waiting:?}");
    assert_ne!(waiting[0].0, waiting[1].0);
    let reply = |pid: u64, text: &str| Call::Reply {
        job: JobId(1),
        text: text.to_owned(),
        question: Some("Proceed?".to_owned()),
        pid: Some(Pid(pid)),
        public: false,
    };
    let (_, second, number) = waiting[1];
    assert_eq!(number, 2);
    handle.call(reply(second, "to two")).await.unwrap();
    assert_eq!(asked(&inbox(handle).await), [waiting[0].clone()]);
    let gone = handle.call(reply(second, "again")).await.unwrap_err();
    assert_eq!(gone.code, NOT_WAITING);
    handle.call(reply(waiting[0].1, "to one")).await.unwrap();
    let summary = finished(handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.output.as_deref(), Some(r#"["to one","to two"]"#));
}

const PUBLIC_CORE: &str = "[[nodes]]\nname = \"ollama-small\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"public\"\n[nodes.settings]\nbase_url = \"http://localhost:11434/v1\"\nmodel = \"m\"\n[nodes.core]\nconcurrency = 4\n";
const WARNING: &str = "the job fails unless the answer is public";

async fn asking_a_public_core() -> (TempDir, grusmid::Started) {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![(
        "Consult",
        vec![
            call(0, "sys_request_human", json!({ "question": "Which file?" })),
            exit(1, "ok"),
        ],
    )]);
    let options = grusmid::DaemonOptions {
        file: grusmi_runtime::DaemonFile::parse(PUBLIC_CORE).unwrap(),
        ..support::options(state.path())
    };
    let daemon = start(options, cores).await.unwrap();
    run_task(&daemon.handle, "ask", "sys_request_human", "Consult first").await;
    wait_until(&daemon.handle, |result| result.jobs[0].question.is_some()).await;
    (state, daemon)
}

#[tokio::test]
async fn a_question_that_needs_a_public_answer_says_it_everywhere() {
    let (_state, daemon) = asking_a_public_core().await;
    let handle = &daemon.handle;
    assert!(matches!(
        inbox(handle).await[..],
        [InboxItem::Question {
            public_only: true,
            ..
        }]
    ));
    let row = support::ps(handle).await.jobs.remove(0);
    assert!(row.question.unwrap().contains(WARNING));
}

#[tokio::test]
async fn a_confidential_answer_ends_a_job_that_only_has_public_cores() {
    for (public, status) in [(false, JobStatus::Failed), (true, JobStatus::Done)] {
        let (_state, daemon) = asking_a_public_core().await;
        let ending = daemon.handle.attach(JobId(1)).await.unwrap();
        daemon
            .handle
            .call(Call::Reply {
                job: JobId(1),
                text: "hunter2".to_owned(),
                question: None,
                pid: None,
                public,
            })
            .await
            .unwrap();
        let summary = finished(ending).await;
        assert_eq!(summary.status, status, "{summary:?}");
        if !public {
            let failure = summary.failure.unwrap();
            assert!(failure.contains("answer with --public"), "{failure}");
        }
    }
}

#[tokio::test]
async fn a_question_of_an_item_keeps_its_place_after_a_restart() {
    let state = TempDir::new().unwrap();
    let settings = "[kernel]\nmultiprogramming = 2\n";
    let first = start(configured(&state, settings), Cores::new())
        .await
        .unwrap();
    support::install_program(&first.handle, ASKING_LOOP).await;
    let run = Call::RunProgram {
        name: "asking".to_owned(),
        digest: None,
        arguments: [("names".to_owned(), r#"["one","two","three"]"#.to_owned())].into(),
        confidential: Vec::new(),
        request_id: None,
    };
    registry(&first.handle, run).await.unwrap();
    let before = inbox(&first.handle).await;
    assert_eq!(numbers(&before), [1, 2]);
    reply_to(&first.handle, &before[0], "to one").await;
    let before = inbox(&first.handle).await;
    assert_eq!(numbers(&before), [2, 3]);
    crash(first).await;

    let second = start(configured(&state, settings), Cores::new())
        .await
        .unwrap();
    let after = inbox(&second.handle).await;
    assert_eq!(after, before);
    reply_to(&second.handle, &after[1], "to three").await;
    assert_eq!(numbers(&inbox(&second.handle).await), [2]);
    reply_to(&second.handle, &after[0], "to two").await;
    let summary = finished(second.handle.attach(JobId(1)).await.unwrap()).await;
    let replies = r#"["to one","to two","to three"]"#;
    assert_eq!(summary.output.as_deref(), Some(replies), "{summary:?}");
}

fn numbers(items: &[InboxItem]) -> Vec<u32> {
    let numbers = items.iter().map(|item| match item {
        InboxItem::Question {
            item: Some(item), ..
        } => item.number,
        other => panic!("{other:?}"),
    });
    numbers.collect()
}

async fn reply_to(handle: &Handle, item: &InboxItem, text: &str) {
    let InboxItem::Question {
        job, pid, question, ..
    } = item
    else {
        panic!("{item:?}");
    };
    let reply = Call::Reply {
        job: *job,
        text: text.to_owned(),
        question: Some(question.clone()),
        pid: Some(*pid),
        public: false,
    };
    handle.call(reply).await.unwrap();
}
