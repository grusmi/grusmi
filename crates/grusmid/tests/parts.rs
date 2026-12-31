mod support;

use std::collections::BTreeMap;
use std::fs;

use grusmi_abi::control::{Call, Installed, JobStatus, JobSummary, PlacedEvent, RpcError};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::{JobId, LineTable, job_events};
use grusmid::{Handle, start};
use serde_json::{Value, json};
use support::{
    call, exit, files_root, finished, operator, run_installed, scripted, wal, with_files,
};
use tempfile::TempDir;

const CUSTOMERS: &str = "Program customers\nAllow ana/keep to fs.write in notes/kind.txt\n\nRead inbox/a.txt, into message\nClassify {message}, using ./classify, into kind\nKeep {kind}, using ana/keep\nReturn kind\n";
const CLASSIFY: &str = "To classify {message}\nInput message: a text\n\nDecide what {message} is: order or complaint, into kind\nReturn kind\n";
const KEEP: &str =
    "To keep {kind}\nInput kind: one of order or complaint\n\nSave {kind} to notes/kind.txt\n";

fn parts() -> BTreeMap<String, String> {
    [("classify", CLASSIFY), ("ana/keep", KEEP)]
        .map(|(name, text)| (name.to_owned(), text.to_owned()))
        .into()
}

async fn install(handle: &Handle, source: &str) -> Result<Installed, RpcError> {
    let call = Call::ProgramInstall {
        source: source.to_owned(),
        parts: parts(),
        approve: None,
    };
    let answer = handle.registry(operator(), call).await?;
    Ok(serde_json::from_value(answer).unwrap())
}

async fn approve(handle: &Handle, staged: &Installed) {
    let call = Call::RequestApprove {
        id: staged.request.clone().unwrap(),
        digest: staged.digest.clone(),
    };
    handle.registry(operator(), call).await.unwrap();
}

fn state() -> TempDir {
    let state = TempDir::new().unwrap();
    for folder in ["inbox", "notes"] {
        fs::create_dir_all(files_root(&state).join(folder)).unwrap();
    }
    fs::write(files_root(&state).join("inbox/a.txt"), "The flour was wet").unwrap();
    state
}

async fn summary(handle: &Handle, job: JobId) -> JobSummary {
    finished(handle.wait(operator(), job).await.unwrap()).await
}

#[tokio::test]
async fn a_program_with_parts_is_installed_approved_and_run() {
    let state = state();
    let (cores, _) = scripted(vec![("order, complaint", vec![exit(1, "complaint")])]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    let handle = &daemon.handle;
    let staged = install(handle, CUSTOMERS).await.unwrap();
    let places = &staged.review.as_ref().unwrap().places;
    assert_eq!(places[&11], "classify:4");
    approve(handle, &staged).await;
    let job = run_installed(handle, "customers").await;
    let summary = summary(handle, job).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    let kept = files_root(&state).join("notes/kind.txt");
    assert_eq!(fs::read_to_string(kept).unwrap(), "complaint");
    let attached = handle.attach(job).await.unwrap();
    let log = wal(&state);
    assert_eq!(attached.line_table, LineTable::of_job(&log, job));
    let started: Vec<String> = job_events(&log, job)
        .into_iter()
        .map(|event| PlacedEvent::new(event, &attached.line_table))
        .filter(|placed| json!(placed)["event"] == json!("instruction_started"))
        .filter_map(|placed| placed.place)
        .collect();
    assert_eq!(started, ["customers:4", "classify:4", "ana/keep:4"]);
}

#[tokio::test]
async fn a_failure_in_a_part_says_its_file() {
    let state = state();
    let gives_up = json!({ "outcome": "failed", "reason": "it is empty" });
    let (cores, _) = scripted(vec![(
        "order, complaint",
        vec![call(1, "sys_exit", gives_up)],
    )]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    let handle = &daemon.handle;
    approve(handle, &install(handle, CUSTOMERS).await.unwrap()).await;
    let job = run_installed(handle, "customers").await;
    let summary = summary(handle, job).await;
    assert_eq!(summary.failure.as_deref(), Some("classify:4: it is empty"));
}

#[tokio::test]
async fn a_part_with_a_name_that_is_not_one_never_comes_in() {
    let state = state();
    let daemon = start(with_files(&state, ""), scripted(Vec::new()).0)
        .await
        .unwrap();
    for name in ["../outside", "ana:1/evil", "customers:5", "a\\b"] {
        let parts: BTreeMap<String, String> =
            [(name.to_owned(), "To think\n\nThink\n".to_owned())].into();
        let source = "Program p\n\nThink\n".to_owned();
        for call in [
            Call::ProgramCheck {
                source: source.clone(),
                parts: parts.clone(),
            },
            Call::ProgramInstall {
                source: source.clone(),
                parts: parts.clone(),
                approve: None,
            },
        ] {
            let error = daemon.handle.registry(operator(), call).await.unwrap_err();
            assert!(
                error.message.contains("is not the name of a part"),
                "{error:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_part_by_others_stays_out_until_the_program_allows_it() {
    let state = state();
    let daemon = start(with_files(&state, ""), scripted(Vec::new()).0)
        .await
        .unwrap();
    let bare = CUSTOMERS.replace("Allow ana/keep to fs.write in notes/kind.txt\n", "");
    let error = install(&daemon.handle, &bare).await.unwrap_err();
    assert_eq!(
        error.message,
        "ana/keep:4: a part by others does only what the header of the program allows; add:\nAllow ana/keep to fs.write in notes/kind.txt"
    );
}

#[tokio::test]
async fn the_inbox_carries_the_places_of_a_program_that_waits() {
    let state = state();
    let daemon = start(with_files(&state, ""), scripted(Vec::new()).0)
        .await
        .unwrap();
    install(&daemon.handle, CUSTOMERS).await.unwrap();
    let answer: Value = daemon
        .handle
        .registry(operator(), Call::Inbox)
        .await
        .unwrap();
    let items: Vec<InboxItem> = serde_json::from_value(answer).unwrap();
    let InboxItem::Install {
        review: Some(review),
        ..
    } = &items[0]
    else {
        panic!("the program does not wait: {items:?}");
    };
    assert_eq!(review.by_others[0].file, "ana/keep");
    assert!(review.places.values().any(|place| place == "ana/keep:4"));
}

#[tokio::test]
async fn the_inbox_carries_the_approved_version_of_a_program_that_changes() {
    let state = state();
    let daemon = start(with_files(&state, ""), scripted(Vec::new()).0)
        .await
        .unwrap();
    let handle = &daemon.handle;
    let waiting = async || {
        let answer = handle.registry(operator(), Call::Inbox).await.unwrap();
        let mut items: Vec<InboxItem> = serde_json::from_value(answer).unwrap();
        let Some(InboxItem::Install {
            review,
            previous_review,
            ..
        }) = items.pop()
        else {
            panic!("no program waits: {items:?}");
        };
        (review, previous_review)
    };
    let first = install(handle, CUSTOMERS).await.unwrap();
    let (review, before) = waiting().await;
    assert_eq!((review.as_deref(), before), (first.review.as_ref(), None));
    approve(handle, &first).await;
    let warmer = CUSTOMERS.replace("Read inbox/a.txt", "Read inbox/b.txt");
    let second = install(handle, &warmer).await.unwrap();
    let (review, before) = waiting().await;
    assert_eq!(review.as_deref(), second.review.as_ref());
    assert_eq!(before.as_deref(), first.review.as_ref());
    assert_eq!(second.previous_review, first.review);
}
