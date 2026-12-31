#[path = "support/nodes.rs"]
mod nodes;
#[path = "support/provider.rs"]
mod provider;
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use grusmi_abi::control::{Call, JobStatus, JobSummary, Launched};
use grusmi_abi::{ImageRef, JobId};
use grusmi_testkit::images::png;
use grusmid::{Handle, Started};
use nodes::{ask, core, launch, stopped, web};
use provider::{Provider, Turn};
use serde_json::Value;
use support::{crash, files_node, finished, install_driver, install_program, openai, packaged};
use tempfile::TempDir;
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

const PHOTOS: [&str; 2] = ["intact.png", "damaged.png"];

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/inspect")
}

fn photo(name: &str) -> Vec<u8> {
    fs::read(example().join("files/photos").join(name)).unwrap()
}

fn seeing(port: u16) -> String {
    core("eyes", port).replace("concurrency = 1\n", "concurrency = 1\nimages = true\n")
}

async fn run(handle: &Handle, name: &str, file: Option<&str>) -> (JobId, JobSummary) {
    let job = launched(handle, name, file).await;
    (job, finished(handle.attach(job).await.unwrap()).await)
}

async fn launched(handle: &Handle, name: &str, file: Option<&str>) -> JobId {
    let call = Call::RunProgram {
        name: name.to_owned(),
        digest: None,
        arguments: file
            .map(|file| ("file".to_owned(), file.to_owned()))
            .into_iter()
            .collect(),
        confidential: Vec::new(),
        request_id: None,
    };
    let launched: Launched = serde_json::from_value(ask(handle, call).await).unwrap();
    launched.job
}

fn shown(body: &Value) -> (String, String, String) {
    let messages = body["messages"].as_array().unwrap();
    let parts = messages[1]["content"].as_array().unwrap();
    assert_eq!(parts.len(), 3, "{parts:?}");
    let text = |index: usize| parts[index]["text"].as_str().unwrap().to_owned();
    let url = parts[1]["image_url"]["url"].as_str().unwrap().to_owned();
    (text(0), url, text(2))
}

#[test]
fn the_script_draws_the_photos_of_the_example() {
    let folder = TempDir::new().unwrap();
    let output = Command::new("python3")
        .arg("-B")
        .arg(example().join("make_photos.py"))
        .arg(folder.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    for name in PHOTOS {
        assert!(fs::read(folder.path().join(name)).unwrap() == photo(name));
        assert!(ImageRef::of(&photo(name)).is_ok(), "{name}");
    }
    assert!(photo(PHOTOS[0]) != photo(PHOTOS[1]));
}

async fn started(state: &TempDir, root: &TempDir, file: &str) -> Started {
    fs::create_dir(root.path().join("photos")).unwrap();
    for name in PHOTOS {
        fs::write(root.path().join("photos").join(name), photo(name)).unwrap();
    }
    let daemon = launch(state, &format!("{file}{}", files_node(root.path()))).await;
    install_driver(&daemon.handle, openai()).await;
    daemon
}

#[tokio::test]
async fn a_damaged_box_is_seen_and_leaves_a_claim() {
    let (state, root) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let provider = Provider::start([Turn::Exit("damaged"), Turn::Exit("A tear")]).await;
    let daemon = started(&state, &root, &seeing(provider.port)).await;
    let source = fs::read_to_string(example().join("inspect.grus")).unwrap();
    install_program(&daemon.handle, &source).await;
    let (job, summary) = run(&daemon.handle, "inspect", Some("damaged.png")).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert_eq!(summary.output.as_deref(), Some("damaged"));
    let claim = root.path().join("claims/damaged.png.txt");
    assert_eq!(fs::read_to_string(claim).unwrap(), "A tear");

    let bodies = provider.bodies();
    assert_eq!(bodies.len(), 2);
    let url = format!(
        "data:image/png;base64,{}",
        STANDARD.encode(photo("damaged.png"))
    );
    for body in &bodies {
        let (before, image, after) = shown(body);
        assert!(before.ends_with("(image photo)\n"), "{before}");
        assert!(after.contains("(image photo)"), "{after}");
        assert!(image == url);
    }
    assert!(!images_of(&state, job).exists());
    let log = fs::read_to_string(state.path().join("wal.jsonl")).unwrap();
    assert!(!log.contains("IHDR") && !log.contains("base64,"));
    stopped(daemon).await;
}

fn images_of(state: &TempDir, job: JobId) -> PathBuf {
    state.path().join(format!("jobs/{}/images", job.0))
}

#[tokio::test]
async fn a_restart_keeps_the_images_of_the_open_jobs_only() {
    let (state, root) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let turns = [Turn::Exit("intact"), Turn::Hang("so"), Turn::Exit("intact")];
    let provider = Provider::start(turns).await;
    let file = seeing(provider.port);
    let first = started(&state, &root, &file).await;
    let source = fs::read_to_string(example().join("inspect.grus")).unwrap();
    install_program(&first.handle, &source).await;
    let (closed, _) = run(&first.handle, "inspect", Some("intact.png")).await;
    let open = launched(&first.handle, "inspect", Some("intact.png")).await;
    provider.hangs().await;
    let lost = JobId(open.0 + 1);
    for job in [closed, lost] {
        fs::create_dir_all(images_of(&state, job)).unwrap();
        fs::write(images_of(&state, job).join("left"), "pixels").unwrap();
    }
    crash(first).await;
    assert_eq!(fs::read_dir(images_of(&state, open)).unwrap().count(), 1);

    let second = launch(&state, &format!("{file}{}", files_node(root.path()))).await;
    let summary = finished(second.handle.attach(open).await.unwrap()).await;
    assert_eq!(summary.output.as_deref(), Some("intact"), "{summary:?}");
    for job in [closed, open, lost] {
        assert!(!images_of(&state, job).exists(), "{job:?}");
    }
    stopped(second).await;
}

#[tokio::test]
async fn without_eyes_the_example_does_not_start() {
    let (state, root) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let provider = Provider::start([]).await;
    let daemon = started(&state, &root, &core("blind", provider.port)).await;
    let source = fs::read_to_string(example().join("inspect.grus")).unwrap();
    install_program(&daemon.handle, &source).await;
    let (job, summary) = run(&daemon.handle, "inspect", Some("damaged.png")).await;
    assert_eq!(summary.status, JobStatus::Failed);
    assert_eq!(
        summary.failure.as_deref(),
        Some("line 6 looks at an image and no core allowed here accepts images")
    );
    assert_eq!(provider.asked(), 0);
    assert!(!state.path().join(format!("jobs/{}/images", job.0)).exists());
    stopped(daemon).await;
}

#[tokio::test]
async fn a_photo_from_a_site_reaches_the_model() {
    let (state, root) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let content = png(&vec![0xff; 2 * 1024 * 1024]);
    let site = MockServer::start().await;
    for (name, content) in [
        ("/box.png", content.clone()),
        ("/huge.png", png(&vec![0; 9 << 20])),
    ] {
        Mock::given(path(name))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(content))
            .mount(&site)
            .await;
    }
    let provider = Provider::start([Turn::Exit("a box")]).await;
    let file = seeing(provider.port) + &web("web", &site.address().to_string());
    let daemon = started(&state, &root, &file).await;
    install_driver(&daemon.handle, packaged("grusmi-driver-http", "http")).await;
    let source = format!(
        "Program watch\n\nFetch {}/box.png, as an image, into photo\nDescribe {{photo}}, into words\nReturn words\n",
        site.uri()
    );
    install_program(&daemon.handle, &source).await;
    let (_, summary) = run(&daemon.handle, "watch", None).await;
    assert_eq!(summary.output.as_deref(), Some("a box"), "{summary:?}");
    let (_, image, _) = shown(&provider.bodies()[0]);
    assert!(image == format!("data:image/png;base64,{}", STANDARD.encode(&content)));

    install_program(&daemon.handle, &source.replace("box.png", "huge.png")).await;
    let (_, summary) = run(&daemon.handle, "watch", None).await;
    assert_eq!(
        summary.failure.as_deref(),
        Some("line 3: `127.0.0.1` is larger than 8 MiB")
    );
    stopped(daemon).await;
}
