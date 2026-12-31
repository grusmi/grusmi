mod support;

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::Duration;

use grusmi_abi::control::{JobStatus, JobSummary};
use grusmi_abi::{
    Confidentiality, JobId, LogKind, LogLine, NodeManifest, Output, from_jsonl, to_jsonl,
};
use grusmi_core::{Admission, AdmissionView, KERNEL_SEMANTICS};
use grusmi_runtime::{
    DaemonFile, Engine, External, LOST_FILE, LostJob, OperatorMode, ROTATE_AT, Recovered,
    SUMMARY_FILE, WalConfig, job_dir, pending, recover, retire_unready,
};
use grusmi_sched::default_registry;
use support::{Reply, config, cores, exit, settings, submit, task};
use tempfile::TempDir;
use tokio::time;

fn daemon_file(multiprogramming: usize) -> DaemonFile {
    support::daemon_file(&format!(
        "[kernel]\nmultiprogramming = {multiprogramming}\n"
    ))
}

async fn run_jobs(recovered: Recovered, replies: Vec<Reply>, jobs: &[u64], kill: Option<u64>) {
    let (mut engine, mut inbox) = Engine::new(
        recovered.kernel,
        cores(&config(), replies),
        recovered.journal,
        recovered.clock,
        settings(OperatorMode::Pending),
        None,
    );
    for job in jobs {
        submit(&mut engine, *job, task("", "Do it")).unwrap();
    }
    if let Some(job) = kill {
        engine.kill(JobId(job)).unwrap();
    }
    while let Ok(Some(input)) = time::timeout(Duration::from_millis(200), inbox.recv()).await {
        engine.step(input).unwrap();
    }
}

fn labels(pending: &[Output]) -> Vec<String> {
    pending
        .iter()
        .map(|output| match output {
            Output::InvokeCpu { pid, turn, .. } => format!("cpu {} {}", pid.0, turn.0),
            other => format!("{other:?}"),
        })
        .collect()
}

fn open(recovered: &Recovered) -> Vec<Output> {
    pending(recovered.journal.lines(), &recovered.kernel)
}

fn edit_header(path: &Path, edit: impl FnOnce(String) -> String) {
    let mut lines = from_jsonl(&fs::read_to_string(path).unwrap()).unwrap();
    let Some(LogLine::Header { workload, .. }) = lines.first_mut() else {
        panic!("no header");
    };
    *workload = edit(workload.clone());
    fs::write(path, to_jsonl(&lines)).unwrap();
}

fn edit_text(path: &Path, edit: impl FnOnce(String) -> String) {
    let text = edit(fs::read_to_string(path).unwrap());
    fs::write(path, text).unwrap();
}

fn lost(dir: &Path, job: u64) -> Option<LostJob> {
    let text = fs::read_to_string(job_dir(dir, JobId(job)).join(LOST_FILE)).ok()?;
    Some(serde_json::from_str(&text).unwrap())
}

struct Panicking;

impl Admission for Panicking {
    fn admit(&mut self, _view: &AdmissionView) -> Vec<JobId> {
        panic!("broken admission policy")
    }
}

#[test]
fn a_missing_wal_is_created_with_the_current_configuration() {
    let dir = TempDir::new().unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    assert!(open(&recovered).is_empty() && recovered.warnings.is_empty());
    let lines = from_jsonl(&fs::read_to_string(dir.path().join("wal.jsonl")).unwrap()).unwrap();
    let Some(LogLine::Header {
        kind: LogKind::Daemon,
        workload,
        ..
    }) = lines.first()
    else {
        panic!("no daemon header: {lines:?}");
    };
    assert_eq!(WalConfig::from_toml(workload).unwrap().epoch_ms, 1_000);
    assert_eq!(recovered.config.kernel.multiprogramming, 2);
}

#[test]
fn a_wal_torn_inside_its_header_starts_over() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("wal.jsonl"), r#"{"line":"hea"#).unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    assert_eq!(recovered.config.epoch_ms, 1_000);
    assert_eq!(recovered.journal.lines().len(), 1);
}

#[tokio::test]
async fn a_turn_in_flight_comes_back_as_pending_work() {
    let dir = TempDir::new().unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    run_jobs(recovered, Vec::new(), &[0], None).await;
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        9_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    assert_eq!(labels(&open(&recovered)), ["cpu 0 0"]);
    assert_eq!(recovered.kernel.live_processes(), 1);
    assert!(recovered.warnings.is_empty(), "{:?}", recovered.warnings);
    assert_eq!(recovered.config.epoch_ms, 1_000);
}

#[tokio::test]
async fn an_idle_wal_is_archived_when_the_configuration_changes() {
    let dir = TempDir::new().unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    run_jobs(recovered, vec![exit(0, "done")], &[0], None).await;
    fs::create_dir_all(job_dir(dir.path(), JobId(0))).unwrap();
    fs::write(job_dir(dir.path(), JobId(0)).join(SUMMARY_FILE), "{}").unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(3),
        &External::default(),
        5_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    assert!(dir.path().join("wal-1000.jsonl").exists());
    assert!(
        recovered.warnings[0].contains("wal-1000.jsonl"),
        "{:?}",
        recovered.warnings
    );
    assert_eq!(recovered.config.kernel.multiprogramming, 3);
    assert_eq!(recovered.config.epoch_ms, 5_000);
    assert_eq!(recovered.journal.lines().len(), 1);
}

#[tokio::test]
async fn live_jobs_keep_the_recorded_configuration() {
    let dir = TempDir::new().unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    run_jobs(recovered, Vec::new(), &[0], None).await;
    let recovered = recover(
        dir.path(),
        &daemon_file(3),
        &External::default(),
        5_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    assert_eq!(recovered.config.kernel.multiprogramming, 2);
    assert!(
        recovered.warnings[0].contains("1 jobs still"),
        "{:?}",
        recovered.warnings
    );
    assert!(!dir.path().join("wal-1000.jsonl").exists());
}

#[tokio::test]
async fn a_diverging_wal_is_archived_and_its_live_jobs_are_lost() {
    let dir = TempDir::new().unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    run_jobs(recovered, Vec::new(), &[0], None).await;
    let path = dir.path().join("wal.jsonl");
    let kept: Vec<String> = fs::read_to_string(&path)
        .unwrap()
        .lines()
        .filter(|line| !line.contains("domain_assigned"))
        .map(|line| format!("{line}\n"))
        .collect();
    fs::write(&path, kept.concat()).unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        2_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    assert!(dir.path().join("wal-1000.jsonl").exists());
    assert_eq!(recovered.journal.lines().len(), 1);
    assert_eq!(recovered.config.epoch_ms, 2_000);
    assert_eq!(recovered.kernel.live_processes(), 0);
    let reason = lost(dir.path(), 0).unwrap().reason;
    assert!(reason.contains("line 2: replay diverged"), "{reason}");
    assert!(
        recovered.warnings[0].contains("wal-1000.jsonl")
            && recovered.warnings[0].contains("1 jobs are lost"),
        "{:?}",
        recovered.warnings
    );
}

async fn live_log(dir: &Path) -> DaemonFile {
    let file = daemon_file(2);
    let recovered = recover(
        dir,
        &file,
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    run_jobs(recovered, Vec::new(), &[0], None).await;
    file
}

#[tokio::test]
async fn a_log_whose_nodes_are_all_ready_at_the_same_digest_is_left_alone() {
    let dir = TempDir::new().unwrap();
    let file = live_log(dir.path()).await;
    assert_eq!(
        retire_unready(dir.path(), &file.nodes, &External::default(), 2_000),
        Ok(None)
    );
    assert!(dir.path().join("wal.jsonl").exists());
    assert!(lost(dir.path(), 0).is_none());
}

#[tokio::test]
async fn a_log_with_a_node_that_is_not_ready_at_its_recorded_digest_is_archived_and_its_jobs_lost()
{
    type Edit = fn(&mut Vec<NodeManifest>);
    let broken: [(&str, Edit); 2] = [
        ("removed", |nodes| nodes.clear()),
        ("changed", |nodes| {
            nodes[0].max_confidentiality = Confidentiality::Public;
        }),
    ];
    for (case, edit) in broken {
        let dir = TempDir::new().unwrap();
        let file = live_log(dir.path()).await;
        let mut ready = file.nodes.clone();
        edit(&mut ready);
        let warning = retire_unready(dir.path(), &ready, &External::default(), 2_000)
            .unwrap()
            .unwrap_or_default();
        assert!(
            warning.contains("`ollama-small`") && warning.contains("1 jobs are lost"),
            "{case}: {warning}"
        );
        assert!(!dir.path().join("wal.jsonl").exists(), "{case}");
        assert!(dir.path().join("wal-1000.jsonl").exists(), "{case}");
        let reason = lost(dir.path(), 0).unwrap().reason;
        assert!(reason.contains("ollama-small"), "{case}: {reason}");
        let recovered = recover(
            dir.path(),
            &daemon_file(2),
            &External::default(),
            3_000,
            &default_registry(),
            ROTATE_AT,
        )
        .unwrap();
        assert_eq!(recovered.kernel.live_processes(), 0, "{case}");
    }
}

#[test]
fn a_missing_log_has_nothing_to_retire() {
    let dir = TempDir::new().unwrap();
    assert_eq!(
        retire_unready(dir.path(), &[], &External::default(), 1_000),
        Ok(None)
    );
}

#[tokio::test]
async fn a_log_of_other_kernel_semantics_is_archived_and_its_live_jobs_are_lost() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    run_jobs(recovered, Vec::new(), &[0], None).await;
    let other = KERNEL_SEMANTICS + 1;
    edit_header(&dir.path().join("wal.jsonl"), |workload| {
        workload.replace(
            &format!("semantics = {KERNEL_SEMANTICS}"),
            &format!("semantics = {other}"),
        )
    });
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        2_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    assert!(dir.path().join("wal-1000.jsonl").exists());
    assert_eq!(recovered.journal.lines().len(), 1);
    let reason = lost(dir.path(), 0).unwrap().reason;
    assert!(
        reason.contains(&format!("kernel semantics {other}")),
        "{reason}"
    );
    let file = job_dir(dir.path(), JobId(0)).join(LOST_FILE);
    assert_eq!(
        fs::metadata(file).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn a_wal_from_semantics_seven_is_rejected() {
    let file = daemon_file(2);
    let mut config = WalConfig::new(&file, 1_000, &External::default()).unwrap();
    config.semantics = 7;
    let error = WalConfig::from_toml(&config.to_toml().unwrap()).unwrap_err();
    assert_eq!(
        error,
        format!(
            "the log uses kernel semantics 7 but this build has kernel semantics {KERNEL_SEMANTICS}"
        )
    );
}

#[tokio::test]
async fn a_log_written_with_semantics_seven_is_archived_and_its_live_jobs_are_lost() {
    let dir = TempDir::new().unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    run_jobs(recovered, Vec::new(), &[0], None).await;
    edit_header(&dir.path().join("wal.jsonl"), |workload| {
        workload.replace(&format!("semantics = {KERNEL_SEMANTICS}"), "semantics = 7")
    });
    recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        2_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    assert!(dir.path().join("wal-1000.jsonl").exists());
    let reason = lost(dir.path(), 0).unwrap().reason;
    assert!(reason.contains("kernel semantics 7"), "{reason}");
}

#[tokio::test]
async fn a_log_without_kernel_semantics_counts_as_the_first_and_is_archived() {
    let dir = TempDir::new().unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    run_jobs(recovered, Vec::new(), &[0], None).await;
    edit_header(&dir.path().join("wal.jsonl"), |workload| {
        let current = format!("semantics = {KERNEL_SEMANTICS}\n");
        assert!(workload.contains(&current), "{workload}");
        workload.replace(&current, "")
    });
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        2_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    assert_eq!(recovered.kernel.live_processes(), 0);
    assert!(dir.path().join("wal-1000.jsonl").exists());
    let reason = lost(dir.path(), 0).unwrap().reason;
    assert!(reason.contains("kernel semantics 1"), "{reason}");
}

#[tokio::test]
async fn a_log_the_kernel_panics_on_is_archived() {
    let dir = TempDir::new().unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    run_jobs(recovered, Vec::new(), &[0], None).await;
    let mut registry = default_registry();
    registry.register_admission("fifo", |_| Ok(Box::new(Panicking)));
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        2_000,
        &registry,
        ROTATE_AT,
    )
    .unwrap();
    assert!(dir.path().join("wal-1000.jsonl").exists());
    assert_eq!(recovered.journal.lines().len(), 1);
    let reason = lost(dir.path(), 0).unwrap().reason;
    assert!(reason.contains("the kernel panicked"), "{reason}");
}

#[tokio::test]
async fn only_jobs_still_alive_are_lost_with_an_archived_log() {
    let dir = TempDir::new().unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    run_jobs(recovered, vec![exit(0, "done")], &[0, 1, 2, 3], Some(1)).await;
    fs::create_dir_all(job_dir(dir.path(), JobId(0))).unwrap();
    fs::write(job_dir(dir.path(), JobId(0)).join(SUMMARY_FILE), "{}").unwrap();
    edit_header(&dir.path().join("wal.jsonl"), |workload| {
        workload.replace(
            &format!("semantics = {KERNEL_SEMANTICS}\n"),
            "semantics = 99\n",
        )
    });
    recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        2_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    assert_eq!(lost(dir.path(), 0), None);
    assert_eq!(lost(dir.path(), 1), None);
    assert!(lost(dir.path(), 2).is_some());
    assert!(lost(dir.path(), 3).is_some());
}

#[tokio::test]
async fn a_large_log_without_live_jobs_is_archived_at_startup() {
    let dir = TempDir::new().unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    run_jobs(recovered, vec![exit(0, "done")], &[0], None).await;
    fs::create_dir_all(job_dir(dir.path(), JobId(0))).unwrap();
    fs::write(job_dir(dir.path(), JobId(0)).join(SUMMARY_FILE), "{}").unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        2_000,
        &default_registry(),
        1_024,
    )
    .unwrap();
    assert!(dir.path().join("wal-1000.jsonl").exists());
    assert_eq!(recovered.journal.lines().len(), 1);
    assert!(
        recovered.warnings[0].contains("1024 bytes"),
        "{:?}",
        recovered.warnings
    );
    assert_eq!(lost(dir.path(), 0), None);
}

#[tokio::test]
async fn a_large_log_with_live_jobs_is_kept() {
    let dir = TempDir::new().unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    run_jobs(recovered, Vec::new(), &[0], None).await;
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        2_000,
        &default_registry(),
        1_024,
    )
    .unwrap();
    assert!(!dir.path().join("wal-1000.jsonl").exists());
    assert_eq!(recovered.kernel.live_processes(), 1);
    assert!(recovered.warnings.is_empty(), "{:?}", recovered.warnings);
}

#[tokio::test]
async fn a_large_log_is_kept_until_its_finished_jobs_are_recorded() {
    let dir = TempDir::new().unwrap();
    let start = |wall_ms, rotate_at| {
        recover(
            dir.path(),
            &daemon_file(2),
            &External::default(),
            wall_ms,
            &default_registry(),
            rotate_at,
        )
        .unwrap()
    };
    run_jobs(start(1_000, ROTATE_AT), vec![exit(0, "done")], &[0], None).await;
    let recovered = start(2_000, 1_024);
    assert!(recovered.warnings.is_empty(), "{:?}", recovered.warnings);
    assert!(!dir.path().join("wal-1000.jsonl").exists());
    drop(recovered);
    fs::create_dir_all(job_dir(dir.path(), JobId(0))).unwrap();
    fs::write(job_dir(dir.path(), JobId(0)).join(SUMMARY_FILE), "{}").unwrap();

    start(3_000, 1_024);

    assert!(dir.path().join("wal-1000.jsonl").exists());
}

fn append(path: &Path, lines: &[&str]) {
    let mut text = fs::read_to_string(path).unwrap();
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    fs::write(path, text).unwrap();
}

#[tokio::test]
async fn a_log_with_the_lines_of_a_version_that_ran_toml_jobs_is_archived() {
    let dir = TempDir::new().unwrap();
    live_log(dir.path()).await;
    let path = dir.path().join("wal.jsonl");
    append(
        &path,
        &[
            r#"{"line":"input","ts":20,"input":{"type":"job_submitted","job":1,"job_spec":{"title":"Fix","system_prompt":"p","worktree":"/work","acceptance":["true"]}}}"#,
            r#"{"line":"input","ts":21,"input":{"type":"worktree_forked","child":4}}"#,
            r#"{"line":"input","ts":22,"input":{"type":"note_signed","id":"abc","signer":"root"}}"#,
            r#"{"line":"input","ts":23,"input":{"type":"job_submitted","job":2,"job_spec":{"title":"Old"}}}"#,
            r#"{"line":"trace","ts":24,"event":{"event":"job_finished","job":2,"pid":9,"ok":true}}"#,
        ],
    );
    fs::create_dir_all(job_dir(dir.path(), JobId(2))).unwrap();
    fs::write(job_dir(dir.path(), JobId(2)).join(SUMMARY_FILE), "{}").unwrap();
    edit_text(&path, |text| {
        text.replace(&format!("semantics = {KERNEL_SEMANTICS}"), "semantics = 15")
    });

    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        2_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();

    assert!(dir.path().join("wal-1000.jsonl").exists());
    assert_eq!(recovered.kernel.live_processes(), 0);
    assert!(
        recovered.warnings[0].contains("kernel semantics 15")
            && recovered.warnings[0].contains("2 jobs are lost"),
        "{:?}",
        recovered.warnings
    );
    assert!(lost(dir.path(), 0).is_some() && lost(dir.path(), 1).is_some());
    assert_eq!(lost(dir.path(), 2), None);
}

#[test]
fn a_log_of_this_version_with_an_unknown_line_is_refused_with_its_path() {
    let dir = TempDir::new().unwrap();
    let again = |wall_ms| {
        recover(
            dir.path(),
            &daemon_file(2),
            &External::default(),
            wall_ms,
            &default_registry(),
            ROTATE_AT,
        )
    };
    again(1_000).unwrap();
    append(
        &dir.path().join("wal.jsonl"),
        &[r#"{"line":"input","ts":1,"input":{"type":"ticket_arrived","job":0}}"#],
    );
    let error = again(2_000).err().unwrap();
    assert!(
        error.contains("wal.jsonl") && error.contains("ticket_arrived"),
        "{error}"
    );
}

fn summary(dir: &Path, job: u64) -> Option<JobSummary> {
    let text = fs::read_to_string(job_dir(dir, JobId(job)).join(SUMMARY_FILE)).ok()?;
    Some(serde_json::from_str(&text).unwrap())
}

async fn log_with_a_stopped_job(dir: &Path, jobs: &[u64], stopped: u64) {
    let recovered = recover(
        dir,
        &daemon_file(1),
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    run_jobs(recovered, Vec::new(), jobs, Some(stopped)).await;
}

#[tokio::test]
async fn a_large_log_is_kept_until_its_stopped_jobs_are_recorded() {
    let dir = TempDir::new().unwrap();
    log_with_a_stopped_job(dir.path(), &[1], 1).await;
    for wall_ms in [2_000, 3_000] {
        let recovered = recover(
            dir.path(),
            &daemon_file(1),
            &External::default(),
            wall_ms,
            &default_registry(),
            64,
        )
        .unwrap();
        assert!(recovered.warnings.is_empty(), "{:?}", recovered.warnings);
    }
    let recorded = job_dir(dir.path(), JobId(1));
    fs::create_dir_all(&recorded).unwrap();
    fs::write(recorded.join(SUMMARY_FILE), "{}").unwrap();

    recover(
        dir.path(),
        &daemon_file(1),
        &External::default(),
        4_000,
        &default_registry(),
        64,
    )
    .unwrap();

    assert!(dir.path().join("wal-1000.jsonl").exists());
}

#[tokio::test]
async fn a_job_stopped_in_an_abandoned_log_is_recorded_as_killed() {
    for (jobs, stopped, lost_jobs) in [(vec![1], 1, vec![]), (vec![1, 2], 2, vec![1])] {
        let dir = TempDir::new().unwrap();
        log_with_a_stopped_job(dir.path(), &jobs, stopped).await;
        edit_header(&dir.path().join("wal.jsonl"), |workload| {
            workload.replace(
                &format!("semantics = {KERNEL_SEMANTICS}\n"),
                "semantics = 99\n",
            )
        });

        recover(
            dir.path(),
            &daemon_file(1),
            &External::default(),
            2_000,
            &default_registry(),
            ROTATE_AT,
        )
        .unwrap();

        let recorded = summary(dir.path(), stopped).unwrap();
        assert_eq!(recorded.job, JobId(stopped));
        assert_eq!(recorded.status, JobStatus::Killed);
        assert!(recorded.failure.is_some());
        assert_eq!(lost(dir.path(), stopped), None);
        for job in lost_jobs {
            assert!(lost(dir.path(), job).is_some());
        }
    }
}

fn changed_setup(state_dir: &Path, wall_ms: u64, multiprogramming: usize) -> Vec<String> {
    recover(
        state_dir,
        &daemon_file(multiprogramming),
        &External::default(),
        wall_ms,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap()
    .warnings
}

#[test]
fn an_archived_log_is_never_overwritten_by_another_of_the_same_epoch() {
    let dir = TempDir::new().unwrap();
    let logs = ["wal-1000.jsonl", "wal-1000-1.jsonl"].map(|name| dir.path().join(name));
    for log in &logs {
        fs::write(log, log.to_str().unwrap()).unwrap();
    }
    changed_setup(dir.path(), 1_000, 2);
    let newest = fs::read_to_string(dir.path().join("wal.jsonl")).unwrap();
    let warnings = changed_setup(dir.path(), 1_000, 3);
    for log in &logs {
        assert_eq!(fs::read_to_string(log).unwrap(), log.to_str().unwrap());
    }
    let archived = fs::read_to_string(dir.path().join("wal-1000-2.jsonl")).unwrap();
    assert_eq!(archived, newest);
    assert!(warnings[0].contains("wal-1000-2.jsonl"), "{warnings:?}");
}

#[tokio::test]
async fn a_log_that_cannot_be_replayed_does_not_overwrite_an_archived_one() {
    let dir = TempDir::new().unwrap();
    let ready = live_log(dir.path()).await;
    edit_header(&dir.path().join("wal.jsonl"), |workload| {
        workload.replace(
            &format!("semantics = {KERNEL_SEMANTICS}\n"),
            "semantics = 99\n",
        )
    });
    let unreadable = fs::read_to_string(dir.path().join("wal.jsonl")).unwrap();
    fs::write(dir.path().join("wal-1000.jsonl"), "older").unwrap();
    recover(
        dir.path(),
        &ready,
        &External::default(),
        2_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();
    assert_eq!(read("wal-1000.jsonl"), "older");
    assert_eq!(read("wal-1000-1.jsonl"), unreadable);
}

#[tokio::test]
async fn a_lost_job_is_recorded_whole_before_its_log_is_archived() {
    let dir = TempDir::new().unwrap();
    let ready = live_log(dir.path()).await;
    edit_header(&dir.path().join("wal.jsonl"), |workload| {
        workload.replace(
            &format!("semantics = {KERNEL_SEMANTICS}\n"),
            "semantics = 99\n",
        )
    });
    let obstacle = dir.path().join("wal-1000.jsonl");
    fs::create_dir(&obstacle).unwrap();
    let record = job_dir(dir.path(), JobId(0)).join(LOST_FILE);
    let again = |wall_ms| {
        recover(
            dir.path(),
            &ready,
            &External::default(),
            wall_ms,
            &default_registry(),
            ROTATE_AT,
        )
    };

    let error = again(2_000).err().unwrap();
    assert!(error.contains("cannot archive"), "{error}");
    assert!(dir.path().join("wal.jsonl").exists());
    let before = fs::metadata(&record).unwrap().ino();
    let _open = fs::File::open(&record).unwrap();
    fs::remove_dir(&obstacle).unwrap();
    again(3_000).unwrap();

    assert!(obstacle.is_file());
    assert_ne!(fs::metadata(&record).unwrap().ino(), before);
    let folder = fs::read_dir(record.parent().unwrap()).unwrap();
    assert_eq!(folder.count(), 1);
}

fn cut_after_last_input(path: &Path, kept_after: usize) -> usize {
    let text = fs::read_to_string(path).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let last = lines
        .iter()
        .rposition(|line| line.contains(r#""line":"input""#))
        .unwrap();
    let kept: String = lines[..=last + kept_after]
        .iter()
        .map(|line| format!("{line}\n"))
        .collect();
    fs::write(path, kept).unwrap();
    lines.len()
}

#[tokio::test]
async fn a_wal_cut_right_after_its_last_input_is_completed_on_start() {
    let dir = TempDir::new().unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    run_jobs(recovered, Vec::new(), &[0], None).await;
    let path = dir.path().join("wal.jsonl");
    let full = cut_after_last_input(&path, 0);
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        2_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    assert_eq!(labels(&open(&recovered)), ["cpu 0 0"]);
    assert_eq!(recovered.journal.lines().len(), full);
    drop(recovered);
    let lines = from_jsonl(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(lines.len(), full);
}

#[tokio::test]
async fn a_wal_cut_inside_the_trace_of_its_last_input_is_completed_on_start() {
    let dir = TempDir::new().unwrap();
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    run_jobs(recovered, Vec::new(), &[0], None).await;
    let path = dir.path().join("wal.jsonl");
    let full = cut_after_last_input(&path, 2);
    let recovered = recover(
        dir.path(),
        &daemon_file(2),
        &External::default(),
        2_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    assert_eq!(labels(&open(&recovered)), ["cpu 0 0"]);
    assert_eq!(recovered.kernel.live_processes(), 1);
    drop(recovered);
    let lines = from_jsonl(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(lines.len(), full);
}

#[test]
fn the_state_directory_and_the_wal_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir(&state).unwrap();
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();
    recover(
        &state,
        &daemon_file(2),
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&state), 0o700);
    assert_eq!(mode(&state.join("wal.jsonl")), 0o600);
}

#[test]
fn two_fresh_logs_record_different_run_ids() {
    let mut runs = Vec::new();
    for _ in 0..2 {
        let state = TempDir::new().unwrap();
        recover(
            state.path(),
            &daemon_file(1),
            &External::default(),
            1_000,
            &default_registry(),
            ROTATE_AT,
        )
        .unwrap();
        let lines =
            from_jsonl(&fs::read_to_string(state.path().join("wal.jsonl")).unwrap()).unwrap();
        let Some(LogLine::Header { run, .. }) = lines.first() else {
            panic!("no header");
        };
        assert!(!run.is_empty());
        runs.push(run.clone());
    }
    assert_ne!(runs[0], runs[1]);
}
