use grusmi_abi::control::{Client, JobEvent, JobStatus, JobSummary};
use grusmi_abi::{
    CloneMode, Confidentiality, Input, JobId, LogLine, Output, Pid, TraceEvent, Trust, Ts,
};
use grusmi_runtime::LostJob;
use grusmid::{
    JobObservers, JobTrackers, Next, Observed, OwnerRecord, closed_jobs, job_lines, lost_jobs,
    next_job,
};

fn trace(event: TraceEvent) -> LogLine {
    LogLine::Trace { ts: Ts(0), event }
}

#[test]
fn a_job_log_follows_its_cloned_processes() {
    let log = vec![
        trace(TraceEvent::Admitted {
            job: JobId(1),
            pid: Pid(0),
        }),
        trace(TraceEvent::Admitted {
            job: JobId(2),
            pid: Pid(1),
        }),
        trace(TraceEvent::Cloned {
            parent: Pid(0),
            child: Pid(2),
            mode: CloneMode::Fork,
        }),
        LogLine::Output {
            ts: Ts(1),
            output: Output::AskOperator {
                pid: Pid(2),
                question: "which one?".to_owned(),
            },
        },
        LogLine::Input {
            ts: Ts(2),
            input: Input::NoteWritten {
                pid: Pid(2),
                call_id: "c".to_owned(),
                note: "1-0".to_owned(),
            },
        },
        LogLine::Input {
            ts: Ts(3),
            input: Input::NoteWritten {
                pid: Pid(1),
                call_id: "c".to_owned(),
                note: "2-0".to_owned(),
            },
        },
        trace(TraceEvent::Reaped {
            parent: Pid(0),
            child: Pid(2),
        }),
        trace(TraceEvent::BudgetWarned { job: JobId(2) }),
    ];
    let lines = job_lines(&log, JobId(1));
    assert_eq!(lines.len(), 5);
    assert!(lines.iter().all(|line| !matches!(
        line,
        LogLine::Input {
            input: Input::NoteWritten { pid: Pid(1), .. },
            ..
        } | LogLine::Trace {
            event: TraceEvent::BudgetWarned { .. },
            ..
        }
    )));
    assert_eq!(job_lines(&log, JobId(2)).len(), 3);
}

#[test]
fn a_job_log_follows_the_processes_of_its_instructions() {
    let log = vec![
        trace(TraceEvent::InstructionStarted {
            job: JobId(1),
            line: 4,
            pid: Pid(7),
            text: "Greet".to_owned(),
            item: None,
        }),
        trace(TraceEvent::InstructionEnded {
            job: JobId(1),
            line: 4,
            pid: Pid(7),
            ok: true,
            core: None,
            elapsed_ms: 0,
            cost_micros: 0,
            excerpt: "done".to_owned(),
            confidential: false,
            trust: Trust::Untrusted,
        }),
        trace(TraceEvent::ProgramFinished {
            job: JobId(1),
            ok: true,
            output: "done".to_owned(),
            blocked: Vec::new(),
        }),
        trace(TraceEvent::ProgramFinished {
            job: JobId(2),
            ok: true,
            output: "other".to_owned(),
            blocked: Vec::new(),
        }),
        trace(TraceEvent::StateChanged {
            pid: Pid(7),
            from: grusmi_abi::ProcessState::New,
            to: grusmi_abi::ProcessState::Ready,
        }),
    ];
    assert_eq!(job_lines(&log, JobId(1)).len(), 4);
    assert_eq!(job_lines(&log, JobId(2)).len(), 1);
}

#[test]
fn job_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::TempDir::new().unwrap();
    let file = OwnerRecord {
        client: Client {
            uid: 1_000,
            exe: None,
        },
        request_id: "one".to_owned(),
        program: "review".to_owned(),
        digest: "abc".to_owned(),
        arguments: Default::default(),
        public: Vec::new(),
        confidential: Vec::new(),
    };
    file.write(dir.path()).unwrap();
    let mode = std::fs::metadata(dir.path().join("owner.json"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn lost_jobs_are_read_in_order_from_their_directories() {
    let state = tempfile::TempDir::new().unwrap();
    for (job, reason) in [(11, Some("gone")), (3, Some("replay diverged")), (4, None)] {
        let dir = state.path().join("jobs").join(job.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        if let Some(reason) = reason {
            let text = serde_json::json!({ "reason": reason }).to_string();
            std::fs::write(dir.join("lost.json"), text).unwrap();
        }
    }
    assert_eq!(
        lost_jobs(state.path()),
        vec![
            (
                JobId(3),
                LostJob::new("replay diverged", Confidentiality::Confidential)
            ),
            (
                JobId(11),
                LostJob::new("gone", Confidentiality::Confidential)
            )
        ]
    );
}

#[test]
fn a_recorded_result_wins_over_a_lost_mark() {
    let state = tempfile::TempDir::new().unwrap();
    let text = serde_json::to_string(&summary(1)).unwrap();
    for (job, recorded) in [(1, Some(text.as_str())), (2, Some("{")), (3, None)] {
        let dir = state.path().join("jobs").join(job.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("lost.json"), r#"{"reason":"gone"}"#).unwrap();
        if let Some(recorded) = recorded {
            std::fs::write(dir.join("summary.json"), recorded).unwrap();
        }
    }
    let lost: Vec<JobId> = lost_jobs(state.path())
        .into_iter()
        .map(|(job, _)| job)
        .collect();
    assert_eq!(lost, [JobId(2), JobId(3)]);
}

#[test]
fn the_first_job_is_number_one_and_the_next_follows_the_highest() {
    let state = tempfile::TempDir::new().unwrap();
    assert_eq!(next_job(state.path(), std::iter::empty()), JobId(1));
    std::fs::create_dir_all(state.path().join("jobs").join("4")).unwrap();
    assert_eq!(next_job(state.path(), std::iter::empty()), JobId(5));
    assert_eq!(next_job(state.path(), [JobId(7)].into_iter()), JobId(8));
}

#[test]
fn trackers_are_dropped_when_a_job_settles() {
    let mut trackers = JobTrackers::default();
    trackers.start(JobId(1));
    let started = TraceEvent::InstructionStarted {
        job: JobId(1),
        line: 3,
        pid: Pid(0),
        text: "Say hello".to_owned(),
        item: None,
    };
    assert!(matches!(
        trackers.event(&started, |_| None),
        Some(JobEvent::InstructionStarted { line: 3, .. })
    ));
    let denied = TraceEvent::ScopeDenied {
        pid: Pid(0),
        op: "fs.write".to_owned(),
        target: "note.txt".to_owned(),
        confidentiality: grusmi_abi::Confidentiality::Public,
    };
    assert!(matches!(
        trackers.event(&denied, |_| Some(JobId(1))),
        Some(JobEvent::ScopeDenied { line: Some(3), .. })
    ));
    assert!(trackers.tracks(JobId(1)));
    trackers.stop(JobId(1));
    assert!(!trackers.tracks(JobId(1)));
    assert_eq!(trackers.event(&started, |_| None), None);
}

#[test]
fn a_resumed_tracker_remembers_the_lines_already_logged() {
    let mut trackers = JobTrackers::default();
    let started = |job: u64, line: u32, pid: u64| {
        trace(TraceEvent::InstructionStarted {
            job: JobId(job),
            line,
            pid: Pid(pid),
            text: "Write".to_owned(),
            item: None,
        })
    };
    let past = trackers.resume(
        [JobId(1), JobId(2)],
        &[started(1, 9, 4), started(2, 3, 5), started(3, 3, 6)],
        |_| None,
    );
    let jobs: Vec<JobId> = past.iter().map(JobEvent::job).collect();
    assert_eq!(jobs, [JobId(1), JobId(2)]);
    let denied = TraceEvent::ScopeDenied {
        pid: Pid(4),
        op: "fs.write".to_owned(),
        target: "note.txt".to_owned(),
        confidentiality: grusmi_abi::Confidentiality::Public,
    };
    assert!(matches!(
        trackers.event(&denied, |_| Some(JobId(1))),
        Some(JobEvent::ScopeDenied { line: Some(9), .. })
    ));
}

fn summary(job: u64) -> JobSummary {
    JobSummary {
        job: JobId(job),
        status: JobStatus::Done,
        failure: None,
        dir: String::new(),
        value: None,
        output: Some("hi".to_owned()),
        denied: Vec::new(),
        blocked: Vec::new(),
        confidential_failure: false,
    }
}

fn tool(job: u64) -> JobEvent {
    JobEvent::ToolStarted {
        job: JobId(job),
        tool: "fs.read".to_owned(),
    }
}

#[test]
fn waiting_does_not_buffer_events() {
    let mut observers = JobObservers::default();
    let mut waiting = observers.wait(JobId(1));
    for _ in 0..5_000 {
        observers.forward(&tool(1), None);
        assert_eq!(observers.watchers(JobId(1)), 0);
    }
    observers.settle(&summary(1), None);
    assert_eq!(waiting.try_recv(), Ok(summary(1)));
}

#[test]
fn an_abandoned_wait_is_dropped() {
    let mut observers = JobObservers::default();
    for _ in 0..10 {
        drop(observers.wait(JobId(1)));
    }
    let _alive = observers.wait(JobId(1));
    assert_eq!(observers.waiters(JobId(1)), 1);
}

#[tokio::test]
async fn every_queued_event_comes_before_the_summary() {
    let mut observers = JobObservers::default();
    let mut attached = observers.observe(JobId(1), vec![tool(1)], None);
    observers.forward(&tool(1), None);
    observers.forward(&tool(2), None);
    observers.settle(&summary(1), None);
    assert_eq!(attached.next().await, Next::Event(tool(1)));
    assert_eq!(attached.next().await, Next::Event(tool(1)));
    assert_eq!(attached.next().await, Next::Finished(Box::new(summary(1))));
    assert_eq!(attached.next().await, Next::Stopped);
}

#[tokio::test]
async fn an_observer_of_a_dropped_daemon_is_stopped() {
    let mut observers = JobObservers::default();
    let mut attached = observers.observe(JobId(1), Vec::new(), None);
    drop(observers);
    assert_eq!(attached.next().await, Next::Stopped);
}

#[test]
fn a_closed_job_without_a_readable_summary_is_lost() {
    let state = tempfile::TempDir::new().unwrap();
    let owner = OwnerRecord {
        client: Client {
            uid: 1000,
            exe: Some("/usr/bin/caller".to_owned()),
        },
        request_id: "once".to_owned(),
        program: "hello".to_owned(),
        digest: "abc".to_owned(),
        arguments: Default::default(),
        public: Vec::new(),
        confidential: Vec::new(),
    };
    let whole = |job| serde_json::to_string(&summary(job)).unwrap();
    for (job, owned, text) in [
        (12, true, Some(whole(12))),
        (3, true, Some(whole(3))),
        (4, true, None),
        (5, false, Some(whole(5))),
        (6, true, Some(whole(6)[..20].to_owned())),
        (7, true, Some(String::new())),
    ] {
        let dir = state.path().join("jobs").join(job.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        if owned {
            owner.write(&dir).unwrap();
        }
        if let Some(text) = text {
            std::fs::write(dir.join("summary.json"), text).unwrap();
        }
    }
    let closed = closed_jobs(state.path());
    assert!(closed.iter().all(|(_, recorded, _)| *recorded == owner));
    let ended: Vec<_> = closed
        .iter()
        .map(|(job, _, summary)| (job.0, summary.job.0, summary.status))
        .collect();
    assert_eq!(
        ended,
        [
            (3, 3, JobStatus::Done),
            (4, 4, JobStatus::Lost),
            (6, 6, JobStatus::Lost),
            (7, 7, JobStatus::Lost),
            (12, 12, JobStatus::Done),
        ]
    );
    assert_eq!(closed[0].2, summary(3));
    assert!(closed[1].2.failure.is_some());
}

#[test]
fn a_record_is_replaced_whole() {
    use std::io::Read;
    let dir = tempfile::TempDir::new().unwrap();
    let mut owner = OwnerRecord {
        client: caller(1),
        request_id: "first".to_owned(),
        program: "hello".to_owned(),
        digest: "abc".to_owned(),
        arguments: Default::default(),
        public: Vec::new(),
        confidential: Vec::new(),
    };
    owner.write(dir.path()).unwrap();
    let path = dir.path().join("owner.json");
    let before = std::fs::read_to_string(&path).unwrap();
    let mut reader = std::fs::File::open(&path).unwrap();
    owner.request_id = "second".to_owned();

    owner.write(dir.path()).unwrap();

    let mut seen = String::new();
    reader.read_to_string(&mut seen).unwrap();
    assert_eq!(seen, before);
    assert_eq!(OwnerRecord::read(dir.path()).unwrap(), owner);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

fn caller(uid: u32) -> Client {
    Client {
        uid,
        exe: Some("/usr/bin/caller".to_owned()),
    }
}

#[test]
fn a_subscriber_only_gets_the_jobs_of_its_client() {
    let mut observers = JobObservers::default();
    let mut mine = observers.subscribe(caller(1));
    for owner in [Some(&caller(2)), None, Some(&caller(1))] {
        let job = owner.map_or(0, |owner| u64::from(owner.uid));
        observers.forward(&tool(job), owner);
        observers.settle(&summary(job), owner);
    }
    assert_eq!(mine.try_recv(), Ok(Observed::Event(tool(1))));
    let without_output = JobSummary {
        output: None,
        value: None,
        ..summary(1)
    };
    assert_eq!(
        mine.try_recv(),
        Ok(Observed::Finished(Box::new(without_output)))
    );
    assert!(mine.try_recv().is_err());
}

#[test]
fn observers_that_left_are_dropped_without_waiting_for_an_event() {
    let mut observers = JobObservers::default();
    for _ in 0..10 {
        drop(observers.observe(JobId(1), Vec::new(), None));
        drop(observers.subscribe(caller(1)));
    }
    let _attached = observers.observe(JobId(1), Vec::new(), None);
    let _subscribed = observers.subscribe(caller(1));
    assert_eq!(observers.watchers(JobId(1)), 1);
    assert_eq!(observers.subscribers(), 1);
}

#[test]
fn a_subscriber_that_left_is_dropped_by_the_events_of_anyone() {
    let mut observers = JobObservers::default();
    drop(observers.subscribe(caller(1)));
    observers.forward(&tool(2), Some(&caller(2)));
    assert_eq!(observers.subscribers(), 0);
}

#[test]
fn a_subscriber_whose_executable_is_unknown_gets_only_the_jobs_of_an_unknown_one() {
    let mut observers = JobObservers::default();
    let unknown = |uid| Client { uid, exe: None };
    let mut mine = observers.subscribe(unknown(1));
    observers.forward(&tool(2), Some(&unknown(2)));
    observers.forward(&tool(3), Some(&caller(1)));
    observers.forward(&tool(1), Some(&unknown(1)));
    assert_eq!(mine.try_recv(), Ok(Observed::Event(tool(1))));
    assert!(mine.try_recv().is_err());
}
