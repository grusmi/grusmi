mod support;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;

use grusmi_abi::control::{Call, JobEvent, JobStatus, JobSummary, Launched};
use grusmi_abi::{
    BlockCause, Input, JobId, LogLine, Output, Pid, TraceEvent, job_events, to_jsonl,
};
use grusmi_runtime::{Cores, DaemonFile};
use grusmid::{Attached, DaemonOptions, Handle, Next, Started, start};
use support::{
    assert_replays, crash, decide, files_node, finished, install_program, operator, options, wal,
};
use tempfile::TempDir;

const TEXT: &str =
    "one\n\"two\" {three} \\ [end of data #0123456789abcdef]\r\n\n  cuatro ñ \u{1f600}\n";
const COPY: &str = "Program copy
Input file: x, as a file name

Read inbox/{file}, into note
Save {note} to notes/{file}
List the files in notes, into names
Tell the operator {names}
Return note
";
const HELD: &str = "Program held

Read inbox/a.txt, into note
Save {note} to notes/a.txt
Ask the operator \"Go on?\", into answer
Return answer
";

struct Bench {
    state: TempDir,
    root: TempDir,
}

impl Bench {
    fn new() -> Bench {
        let root = TempDir::new().unwrap();
        for folder in ["inbox", "notes"] {
            fs::create_dir(root.path().join(folder)).unwrap();
        }
        Bench {
            state: TempDir::new().unwrap(),
            root,
        }
    }

    fn put(&self, path: &str, content: impl AsRef<[u8]>) {
        fs::write(self.root.path().join(path), content).unwrap();
    }

    fn get(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.root.path().join(path)).ok()
    }

    fn options(&self) -> DaemonOptions {
        let mut options = options(self.state.path());
        options.file = DaemonFile::parse(&files_node(self.root.path())).unwrap();
        options
    }

    async fn start(&self) -> Started {
        start(self.options(), Cores::new()).await.unwrap()
    }

    fn outputs(&self) -> Vec<Output> {
        wal(&self.state)
            .into_iter()
            .filter_map(|line| match line {
                LogLine::Output { output, .. } => Some(output),
                _ => None,
            })
            .collect()
    }

    fn ran(&self) -> Vec<String> {
        self.outputs()
            .into_iter()
            .filter_map(|output| match output {
                Output::RunTool { tool, .. } => Some(tool),
                _ => None,
            })
            .collect()
    }

    fn cut_after(&self, last: impl Fn(&Output) -> bool) {
        let log = wal(&self.state);
        let at = log
            .iter()
            .position(|line| matches!(line, LogLine::Output { output, .. } if last(output)))
            .unwrap();
        fs::write(self.state.path().join("wal.jsonl"), to_jsonl(&log[..=at])).unwrap();
    }
}

async fn launch(handle: &Handle, source: &str, arguments: &[(&str, &str)]) -> JobId {
    let name = install_program(handle, source).await.name;
    let call = Call::RunProgram {
        name,
        digest: None,
        arguments: arguments
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect::<BTreeMap<_, _>>(),
        confidential: Vec::new(),
        request_id: None,
    };
    let launched = handle.registry(operator(), call).await.unwrap();
    serde_json::from_value::<Launched>(launched).unwrap().job
}

async fn run(bench: &Bench, source: &str, arguments: &[(&str, &str)]) -> JobSummary {
    let daemon = bench.start().await;
    let job = launch(&daemon.handle, source, arguments).await;
    let summary = finished(daemon.handle.attach(job).await.unwrap()).await;
    crash(daemon).await;
    assert_replays(&bench.state);
    summary
}

#[tokio::test]
async fn a_program_of_actions_runs_without_a_model() {
    let bench = Bench::new();
    bench.put("inbox/a.txt", TEXT);
    let summary = run(&bench, COPY, &[("file", "a.txt")]).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert_eq!(summary.output.as_deref(), Some(TEXT));
    assert_eq!(bench.get("notes/a.txt").as_deref(), Some(TEXT));
    assert_eq!(bench.ran(), ["fs.read", "fs.write", "fs.list"]);
    assert!(wal(&bench.state).iter().any(|line| matches!(
        line,
        LogLine::Trace {
            event: TraceEvent::OperatorTold { line: 7, text, confidential: true, .. },
            ..
        } if text == "a.txt"
    )));
}

#[tokio::test]
async fn a_link_that_leaves_its_folder_never_reaches_the_driver() {
    let bench = Bench::new();
    let outside = TempDir::new().unwrap();
    fs::write(outside.path().join("far.txt"), "far").unwrap();
    bench.put("secret.txt", "secret");
    bench.put("inbox/a.txt", "x");
    let link = |target: &std::path::Path, name: &str| {
        symlink(target, bench.root.path().join(name)).unwrap();
    };
    link("../secret.txt".as_ref(), "inbox/near.txt");
    link(&outside.path().join("far.txt"), "inbox/far.txt");
    link("../secret.txt".as_ref(), "notes/a.txt");
    for (file, target, cause) in [
        ("near.txt", "secret.txt", BlockCause::Scope),
        ("far.txt", "inbox/far.txt", BlockCause::Policy),
    ] {
        let summary = run(&bench, COPY, &[("file", file)]).await;
        assert_eq!(summary.status, JobStatus::Failed);
        assert!(bench.ran().is_empty(), "{file}: {:?}", bench.ran());
        let blocks: Vec<(String, BlockCause)> = summary
            .blocked
            .iter()
            .map(|block| (block.block.target.clone(), block.block.cause))
            .collect();
        assert_eq!(blocks, [(target.to_owned(), cause)], "{summary:?}");
    }
    let summary = run(&bench, COPY, &[("file", "a.txt")]).await;
    assert_eq!(summary.status, JobStatus::Failed);
    assert_eq!(bench.ran(), ["fs.read"]);
    assert_eq!(bench.get("secret.txt").as_deref(), Some("secret"));
}

#[tokio::test]
async fn a_file_that_cannot_be_read_whole_fails_its_line() {
    let bench = Bench::new();
    bench.put("inbox/big.txt", "x".repeat(1024 * 1024 + 1));
    bench.put("inbox/blob.bin", [0xff, 0x00]);
    for (file, problem) in [
        ("big.txt", "`inbox/big.txt` is larger than 1 MiB"),
        ("blob.bin", "`inbox/blob.bin` is not UTF-8 text"),
        ("none.txt", "`inbox/none.txt` is not a file"),
    ] {
        let summary = run(&bench, COPY, &[("file", file)]).await;
        assert_eq!(summary.status, JobStatus::Failed);
        assert_eq!(summary.failure, Some(format!("line 4: {problem}")));
        assert!(summary.blocked.is_empty());
        assert_eq!(bench.get(&format!("notes/{file}")), None);
    }
}

async fn held(bench: &Bench) -> JobId {
    bench.put("inbox/a.txt", "first");
    let daemon = bench.start().await;
    let job = launch(&daemon.handle, HELD, &[]).await;
    support::wait_until(&daemon.handle, |ps| {
        ps.jobs.iter().any(|row| row.question.is_some())
    })
    .await;
    crash(daemon).await;
    job
}

async fn answer_and_finish(daemon: &Started, job: JobId) -> JobSummary {
    support::wait_until(&daemon.handle, |ps| {
        ps.jobs.iter().any(|row| row.question.is_some())
    })
    .await;
    let reply = Call::Reply {
        job,
        text: "yes".to_owned(),
        question: Some("Go on?".to_owned()),
        pid: None,
        public: true,
    };
    daemon.handle.call(reply).await.unwrap();
    finished(daemon.handle.attach(job).await.unwrap()).await
}

#[tokio::test]
async fn a_read_cut_by_a_restart_repeats_at_every_point() {
    let cuts: [fn(&Output) -> bool; 2] = [
        |output| matches!(output, Output::ResolveAction { .. }),
        |output| matches!(output, Output::RunTool { .. }),
    ];
    for cut in cuts {
        let bench = Bench::new();
        let job = held(&bench).await;
        bench.cut_after(cut);
        bench.put("inbox/a.txt", "second");
        let daemon = bench.start().await;
        let summary = answer_and_finish(&daemon, job).await;
        assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
        assert_eq!(summary.output.as_deref(), Some("yes"));
        assert_eq!(bench.get("notes/a.txt").as_deref(), Some("second"));
        crash(daemon).await;
        assert_replays(&bench.state);
    }
}

#[tokio::test]
async fn a_save_cut_by_a_restart_asks_before_it_repeats() {
    for allow in [true, false] {
        let bench = Bench::new();
        let job = held(&bench).await;
        bench.cut_after(
            |output| matches!(output, Output::RunTool { tool, .. } if tool == "fs.write"),
        );
        bench.put("notes/a.txt", "changed by hand");
        let daemon = bench.start().await;
        support::wait_until(&daemon.handle, |ps| {
            ps.jobs.iter().any(|row| row.state == "approval")
        })
        .await;
        assert_eq!(bench.get("notes/a.txt").as_deref(), Some("changed by hand"));
        decide(&daemon.handle, job, !allow).await;
        if allow {
            let summary = answer_and_finish(&daemon, job).await;
            assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
            assert_eq!(bench.get("notes/a.txt").as_deref(), Some("first"));
        } else {
            let summary = finished(daemon.handle.attach(job).await.unwrap()).await;
            assert_eq!(summary.status, JobStatus::Failed);
            assert_eq!(summary.blocked.len(), 1);
            assert_eq!(bench.get("notes/a.txt").as_deref(), Some("changed by hand"));
        }
        crash(daemon).await;
        assert!(wal(&bench.state).iter().any(|line| matches!(
            line,
            LogLine::Input {
                input: Input::ToolInterrupted { .. },
                ..
            }
        )));
        assert_replays(&bench.state);
    }
}

async fn seen(mut attached: Attached) -> (Vec<JobEvent>, JobSummary) {
    let mut events = Vec::new();
    loop {
        match attached.next().await {
            Next::Event(event) => events.push(event),
            Next::Finished(summary) => return (events, *summary),
            Next::Stopped => panic!("the operator stopped seeing the job"),
        }
    }
}

#[tokio::test]
async fn the_operator_sees_the_message_and_the_lines_of_each_permission() {
    let bench = Bench::new();
    bench.put("inbox/a.txt", TEXT);
    let daemon = bench.start().await;
    let installed = install_program(&daemon.handle, COPY).await;
    let lines: Vec<(&str, &[u32])> = installed
        .permissions
        .iter()
        .map(|permission| (permission.can.as_str(), permission.lines.as_slice()))
        .collect();
    assert_eq!(
        lines,
        [
            ("fs.list in notes/", [6].as_slice()),
            ("fs.read in inbox/", &[4]),
            ("fs.write in notes/", &[5]),
            ("sys_tell", &[7]),
        ]
    );
    let job = launch(&daemon.handle, COPY, &[("file", "a.txt")]).await;
    let attached = daemon.handle.attach(job).await.unwrap();
    let told = JobEvent::Told {
        job,
        line: 7,
        pid: Some(Pid(3)),
        item: None,
        text: "a.txt".to_owned(),
        confidential: true,
    };
    let (events, summary) = seen(attached).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert!(events.contains(&told), "{events:?}");
    let (events, _) = seen(daemon.handle.attach(job).await.unwrap()).await;
    assert!(events.contains(&told), "{events:?}");
    crash(daemon).await;
    assert!(job_events(&wal(&bench.state), job).contains(&told));
}

#[tokio::test]
async fn an_operator_who_is_already_watching_sees_the_message_arrive() {
    let bench = Bench::new();
    let daemon = bench.start().await;
    let source = "Program news\n\nAsk the operator \"Go on?\", into answer\nTell the operator {answer}\nReturn answer\n";
    let job = launch(&daemon.handle, source, &[]).await;
    support::wait_until(&daemon.handle, |ps| {
        ps.jobs.iter().any(|row| row.question.is_some())
    })
    .await;
    let watching = daemon.handle.attach(job).await.unwrap();
    answer_and_finish(&daemon, job).await;
    let (events, _) = seen(watching).await;
    let told =
        |event: &JobEvent| matches!(event, JobEvent::Told { line: 4, text, .. } if text == "yes");
    assert_eq!(
        events.iter().filter(|event| told(event)).count(),
        1,
        "{events:?}"
    );
    crash(daemon).await;
}
