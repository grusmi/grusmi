mod support;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::JobId;
use grusmi_abi::control::{Call, JobStatus, JobSummary, Launched};
use grusmi_sandbox::fingerprint;
use grusmid::{Started, start};
use serde_json::{from_value, json};
use support::{
    Reply, Script, call, exit, files_node, finished, install_program, operator, scripted, with_file,
};
use tempfile::TempDir;
use tokio::time::{Instant, sleep};

const IMAGE: &str = "docker.io/library/alpine:3.20";
const LIMITS: &str = "[copies]\nmax_bytes = 2000000\nmax_files = 30\n";
const TWENTY_MEGABYTES: &str = "i=0; while [ $i -lt 20 ]; do head -c 1000000 /dev/urandom > big$i; i=$((i+1)); sleep 0.3; done; sleep 300";
const SIXTY_FILES: &str =
    "i=0; while [ $i -lt 60 ]; do : > small$i; i=$((i+1)); sleep 0.05; done; sleep 300";
const WELL_BEFORE_IT_ENDS: Duration = Duration::from_secs(60);

fn podman(arguments: &[&str]) -> String {
    let output = Command::new("podman").args(arguments).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

struct Shop {
    state: TempDir,
    root: TempDir,
    file: String,
}

impl Shop {
    fn new(command: &str) -> Shop {
        let root = TempDir::new().unwrap();
        fs::create_dir(root.path().join("src")).unwrap();
        fs::write(root.path().join("src/kept"), "x\n").unwrap();
        let image = podman(&["image", "inspect", "--format={{.Id}}", IMAGE]);
        let file = format!(
            "{LIMITS}\n[commands.shell]\nimage = \"sha256:{image}\"\non = \"copy\"\nseconds = 600\n{command}\n{}",
            files_node(root.path())
        );
        Shop {
            state: TempDir::new().unwrap(),
            root,
            file,
        }
    }

    async fn start(&self, replies: Vec<Reply>) -> (Started, Arc<Script>) {
        let (cores, script) = scripted(vec![("Fill it", replies)]);
        let daemon = start(with_file(&self.state, &self.file), cores)
            .await
            .unwrap();
        (daemon, script)
    }

    async fn launch(&self, daemon: &Started, body: &str) -> JobId {
        let source = format!("Program filler\n\nCopy src/, into work\n{body}\n");
        install_program(&daemon.handle, &source).await;
        let call = Call::RunProgram {
            name: "filler".to_owned(),
            digest: None,
            arguments: Default::default(),
            confidential: Vec::new(),
            request_id: None,
        };
        let launched = daemon.handle.registry(operator(), call).await.unwrap();
        from_value::<Launched>(launched).unwrap().job
    }

    async fn ended(&self, daemon: &Started, job: JobId) -> JobSummary {
        finished(daemon.handle.attach(job).await.unwrap()).await
    }

    fn boxes(&self) -> String {
        let kernel = fingerprint(self.state.path());
        let filter = format!("--filter=label=grusmi.kernel={kernel}");
        podman(&["ps", "--all", &filter, "--format={{.Names}} {{.Status}}"])
    }

    fn copies(&self) -> Vec<PathBuf> {
        fs::read_dir(self.state.path().join("copies"))
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                let is_of_the_boxes =
                    path.ends_with("boxes") || path.to_string_lossy().contains("/boxes-");
                !is_of_the_boxes || fs::read_dir(path).unwrap().next().is_some()
            })
            .collect()
    }

    async fn is_left_clean(&self) {
        let limit = Instant::now() + Duration::from_secs(30);
        while !self.boxes().is_empty() || !self.copies().is_empty() {
            let left = (self.boxes(), self.copies());
            assert!(Instant::now() < limit, "{left:?}");
            sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(fs::read(self.root.path().join("src/kept")).unwrap(), b"x\n");
        assert_eq!(
            fs::read_dir(self.root.path().join("src")).unwrap().count(),
            1
        );
    }
}

fn working(step: usize, text: &str) -> Reply {
    call(step, "run.shell", json!({ "command": text }))
}

const FREE: &str = "free = true";
const AGENT: &str = "Agent using work to change, shell to run, up to 5 actions, into said:\n  Fill it.\nReturn said";

#[tokio::test]
#[ignore = "starts containers with podman"]
async fn a_free_command_that_fills_the_disk_is_stopped() {
    for (fill, excess) in [
        (TWENTY_MEGABYTES, "takes more than 2000000 bytes"),
        (SIXTY_FILES, "holds more than 30 files, links and folders"),
    ] {
        let shop = Shop::new(FREE);
        let replies = vec![working(0, fill), working(1, "ls"), exit(2, "it is full")];
        let (daemon, script) = shop.start(replies).await;
        let began = Instant::now();
        let job = shop.launch(&daemon, AGENT).await;
        let ended = shop.ended(&daemon, job).await;
        assert!(began.elapsed() < WELL_BEFORE_IT_ENDS);
        assert_eq!(ended.output.as_deref(), Some("it is full"), "{ended:?}");
        let answers = script.answers("Fill it");
        let excess = format!("the copy `work` {excess}, the limit of a copy");
        for (answer, start) in answers.iter().zip(["was stopped", "could not run"]) {
            let problem = format!("`shell` {start}: {excess}");
            assert!(answer.contains(&problem), "{answer}");
        }
        assert_eq!(answers.len(), 2);
        shop.is_left_clean().await;
        daemon.handle.stop();
    }
}

#[tokio::test]
#[ignore = "starts containers with podman"]
async fn a_command_that_fills_what_is_thrown_away_is_stopped() {
    let shop = Shop::new(&format!("run = [\"sh\", \"-c\", {TWENTY_MEGABYTES:?}]"));
    let (daemon, _) = shop.start(Vec::new()).await;
    let began = Instant::now();
    let job = shop
        .launch(&daemon, "Run shell on {work}, into said\nReturn said")
        .await;
    let ended = shop.ended(&daemon, job).await;
    assert!(began.elapsed() < WELL_BEFORE_IT_ENDS);
    assert_eq!(ended.status, JobStatus::Failed);
    assert_eq!(
        ended.failure.as_deref(),
        Some(
            "line 4: `shell` was stopped: what it writes over the copy `work` takes more than 2000000 bytes, the limit of a copy"
        )
    );
    shop.is_left_clean().await;
    daemon.handle.stop();
}

#[tokio::test]
#[ignore = "starts containers with podman"]
async fn a_job_that_ends_with_a_box_at_work_does_not_wait_for_it() {
    let shop = Shop::new(FREE);
    let (daemon, _) = shop
        .start(vec![working(0, "echo x > mark; sleep 300")])
        .await;
    let job = shop.launch(&daemon, AGENT).await;
    let mark = shop
        .state
        .path()
        .join(format!("copies/{}/work/mark", job.0));
    let limit = Instant::now() + WELL_BEFORE_IT_ENDS;
    while !mark.exists() {
        assert!(Instant::now() < limit, "the box never ran");
        sleep(Duration::from_millis(50)).await;
    }
    daemon.handle.call(Call::Kill { job }).await.unwrap();
    assert_eq!(shop.ended(&daemon, job).await.status, JobStatus::Killed);
    shop.is_left_clean().await;
    daemon.handle.stop();
}
