mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use grusmi_abi::JobId;
use grusmi_abi::control::{Call, JobRow, JobStatus, PsResult};
use grusmi_core::{Admission, AdmissionView, Registry};
use grusmi_sched::default_registry;
use grusmid::{Handle, start};
use serde_json::json;
use support::{assert_replays, calls, crash, files_root, finished, run_task, scripted, with_files};
use tempfile::TempDir;

struct Refuses {
    inner: Box<dyn Admission>,
    job: JobId,
}

impl Admission for Refuses {
    fn admit(&mut self, view: &AdmissionView) -> Vec<JobId> {
        assert!(
            view.queue.iter().all(|queued| queued.job != self.job),
            "broken admission policy"
        );
        self.inner.admit(view)
    }
}

fn refusing(job: JobId) -> Registry {
    let mut registry = default_registry();
    registry.register_admission("fifo", move |params| {
        Ok(Box::new(Refuses {
            inner: default_registry().admission("fifo", params)?,
            job,
        }))
    });
    registry
}

struct Explodes {
    inner: Box<dyn Admission>,
    held: JobId,
    armed: Arc<AtomicBool>,
}

impl Admission for Explodes {
    fn admit(&mut self, view: &AdmissionView) -> Vec<JobId> {
        assert!(
            !self.armed.load(Ordering::SeqCst),
            "broken admission policy"
        );
        let mut chosen = self.inner.admit(view);
        chosen.retain(|job| *job != self.held);
        chosen
    }
}

fn exploding(held: JobId, armed: Arc<AtomicBool>) -> Registry {
    let mut registry = default_registry();
    registry.register_admission("fifo", move |params| {
        Ok(Box::new(Explodes {
            inner: default_registry().admission("fifo", params)?,
            held,
            armed: Arc::clone(&armed),
        }))
    });
    registry
}

struct Late {
    inner: Box<dyn Admission>,
    after: Arc<AtomicU64>,
}

impl Admission for Late {
    fn admit(&mut self, view: &AdmissionView) -> Vec<JobId> {
        assert!(
            view.now.0 <= self.after.load(Ordering::SeqCst),
            "broken admission policy"
        );
        self.inner.admit(view)
    }
}

fn late(after: Arc<AtomicU64>) -> Registry {
    let mut registry = default_registry();
    registry.register_admission("fifo", move |params| {
        Ok(Box::new(Late {
            inner: default_registry().admission("fifo", params)?,
            after: Arc::clone(&after),
        }))
    });
    registry
}

fn fix() -> Vec<support::Reply> {
    vec![
        calls(
            0,
            vec![(
                "fs.write",
                json!({ "path": "notes.txt", "content": "fixed\n" }),
            )],
        ),
        calls(1, vec![("sys_exit", json!({ "result": "fixed" }))]),
    ]
}

async fn wait_for(handle: &Handle, state: &str) -> JobRow {
    for _ in 0..500 {
        let ps: PsResult = serde_json::from_value(handle.call(Call::Ps).await.unwrap()).unwrap();
        if let Some(row) = ps.jobs.into_iter().find(|row| row.state == state) {
            return row;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no job reached `{state}`");
}

#[tokio::test]
async fn a_job_the_kernel_rejects_fails_with_the_reason_and_the_daemon_keeps_running() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![("Alpha", fix()), ("Beta", fix())]);
    let mut options = with_files(&state, "[kernel]\nmultiprogramming = 2\n");
    options.registry = Arc::new(refusing(JobId(2)));
    let daemon = start(options, cores).await.unwrap();
    run_task(&daemon.handle, "alpha", "fs.write", "Alpha notes").await;
    let beta = run_task(&daemon.handle, "beta", "fs.write", "Beta notes").await;
    assert_eq!(beta, JobId(2));
    let rejected = finished(daemon.handle.attach(JobId(2)).await.unwrap()).await;
    assert_eq!(rejected.status, JobStatus::Failed);
    let failure = rejected.failure.unwrap();
    assert!(
        failure.starts_with("the kernel rejected an input: the kernel panicked"),
        "{failure}"
    );
    let done = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(done.status, JobStatus::Done);
    assert!(files_root(&state).join("notes.txt").exists());
    let ps: PsResult = serde_json::from_value(daemon.handle.call(Call::Ps).await.unwrap()).unwrap();
    let states: Vec<(JobId, String)> = ps
        .jobs
        .into_iter()
        .map(|row| (row.job, row.state))
        .collect();
    assert_eq!(
        states,
        vec![
            (JobId(1), "done".to_owned()),
            (JobId(2), "failed".to_owned())
        ]
    );
    crash(daemon).await;
    assert_replays(&state);
}

#[tokio::test]
async fn a_kernel_that_cannot_take_the_kill_archives_the_log_and_loses_the_live_jobs() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![("Alpha", Vec::new())]);
    let armed = Arc::new(AtomicBool::new(false));
    let mut options = with_files(&state, "[kernel]\nmultiprogramming = 2\n");
    options.registry = Arc::new(exploding(JobId(2), Arc::clone(&armed)));
    let daemon = start(options, cores).await.unwrap();
    run_task(&daemon.handle, "alpha", "fs.write", "Alpha notes").await;
    run_task(&daemon.handle, "beta", "fs.write", "Beta notes").await;
    wait_for(&daemon.handle, "calling").await;
    armed.store(true, Ordering::SeqCst);
    assert!(
        daemon
            .handle
            .call(Call::Kill { job: JobId(1) })
            .await
            .is_err()
    );
    let stopped = tokio::time::timeout(Duration::from_secs(10), daemon.task)
        .await
        .expect("the daemon kept running")
        .unwrap();
    let error = stopped.unwrap_err();
    assert!(!error.contains("broken admission policy"), "{error}");
    assert!(error.contains("the reason is confidential"), "{error}");
    assert!(!state.path().join("wal.jsonl").exists());
    let archived = std::fs::read_dir(state.path())
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("wal-"))
        .count();
    assert_eq!(archived, 1);
    for job in ["1", "2"] {
        let lost = state.path().join("jobs").join(job).join("lost.json");
        let reason = std::fs::read_to_string(lost).unwrap();
        assert!(reason.contains("the kernel could not recover"), "{reason}");
        assert!(reason.contains("broken admission policy"), "{reason}");
    }
    let (cores, _) = scripted(Vec::new());
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    let ps: PsResult = serde_json::from_value(daemon.handle.call(Call::Ps).await.unwrap()).unwrap();
    let states: Vec<(JobId, String)> = ps
        .jobs
        .into_iter()
        .map(|row| (row.job, row.state))
        .collect();
    assert_eq!(
        states,
        vec![(JobId(1), "lost".to_owned()), (JobId(2), "lost".to_owned())]
    );
}

#[tokio::test]
async fn a_kill_the_kernel_rejects_while_starting_archives_the_log() {
    let state = TempDir::new().unwrap();
    let after = Arc::new(AtomicU64::new(u64::MAX));
    let (cores, _) = scripted(vec![("Alpha", Vec::new())]);
    let mut options = with_files(&state, "[kernel]\nmultiprogramming = 1\n");
    options.registry = Arc::new(late(Arc::clone(&after)));
    let daemon = start(options, cores).await.unwrap();
    run_task(&daemon.handle, "alpha", "fs.write", "Alpha notes").await;
    run_task(&daemon.handle, "beta", "fs.write", "Beta notes").await;
    wait_for(&daemon.handle, "calling").await;
    crash(daemon).await;
    std::fs::remove_file(state.path().join("jobs/1/owner.json")).unwrap();
    let text = std::fs::read_to_string(state.path().join("wal.jsonl")).unwrap();
    let last = grusmi_abi::from_jsonl(&text)
        .unwrap()
        .iter()
        .filter_map(grusmi_abi::LogLine::ts)
        .max()
        .unwrap();
    after.store(last.0, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(5)).await;
    let mut options = with_files(&state, "[kernel]\nmultiprogramming = 1\n");
    options.registry = Arc::new(late(Arc::clone(&after)));
    let (cores, _) = scripted(Vec::new());
    let error = start(options, cores).await.err().unwrap();
    assert!(!error.contains("broken admission policy"), "{error}");
    assert!(!state.path().join("wal.jsonl").exists());
    for job in ["1", "2"] {
        let lost = state.path().join("jobs").join(job).join("lost.json");
        let reason = std::fs::read_to_string(lost).unwrap();
        assert!(reason.contains("broken admission policy"), "{reason}");
    }
    let (cores, _) = scripted(Vec::new());
    let daemon = start(
        with_files(&state, "[kernel]\nmultiprogramming = 1\n"),
        cores,
    )
    .await
    .unwrap();
    let ps: PsResult = serde_json::from_value(daemon.handle.call(Call::Ps).await.unwrap()).unwrap();
    assert!(
        ps.jobs.iter().all(|row| row.state == "lost"),
        "{:?}",
        ps.jobs
    );
    assert_eq!(ps.jobs.len(), 2);
}
