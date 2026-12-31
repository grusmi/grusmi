use grusmi_abi::{
    CpuResponse, Finish, Input, JobId, JobSpec, LOG_VERSION, LogKind, LogLine, Pid, Ts, TurnId,
    Usage,
};
use grusmi_bench::{replay_log, summarize_log};
use grusmi_runtime::{DaemonFile, External, WalConfig};
use grusmi_sched::default_registry;

fn arrived(job: u64) -> Input {
    Input::JobSubmitted {
        job: JobId(job),
        job_spec: Box::new(JobSpec {
            system_prompt: "agent".to_owned(),
            ..JobSpec::new(
                grusmi_lang::compile(
                    "Program job\n\nDo it, into result\nReturn result\n",
                    &grusmi_lang::Phrases::builtin(),
                )
                .unwrap(),
            )
        }),
    }
}

const LOCAL_CORE: &str = r#"
[[nodes]]
name = "ollama-small"
driver = "openai"
class = "core"
max_confidentiality = "confidential"

[nodes.settings]
base_url = "http://localhost:11434/v1"
model = "qwen3:4b-instruct"

[nodes.core]
"#;

fn done(pid: u64, turn: u64) -> Input {
    Input::TurnCompleted {
        pid: Pid(pid),
        turn: TurnId(turn),
        resolved: Default::default(),
        unresolved: Default::default(),
        response: CpuResponse {
            text: Some(r#"{"outcome":"done","result":"done"}"#.to_owned()),
            tool_calls: Vec::new(),
            finish: Finish::Stop,
            usage: Usage {
                input: 40,
                output: 4,
                cached_input: None,
                cache_written: None,
            },
            echo: None,
        },
    }
}

fn daemon_log() -> Vec<LogLine> {
    let file = DaemonFile::parse(LOCAL_CORE).unwrap();
    let config = WalConfig::new(&file, 1_000, &External::default()).unwrap();
    let mut kernel = config.build_kernel(&default_registry()).unwrap();
    let mut log = vec![LogLine::Header {
        version: LOG_VERSION,
        run: String::new(),
        kind: LogKind::Daemon,
        seed: 0,
        workload: config.to_toml().unwrap(),
    }];
    let inputs = [
        (Ts(0), arrived(0)),
        (Ts(10), arrived(1)),
        (Ts(500), done(0, 0)),
        (Ts(900), done(1, 1)),
    ];
    for (ts, input) in inputs {
        log.push(LogLine::Input {
            ts,
            input: input.clone(),
        });
        let step = kernel.handle(ts, input);
        log.extend(
            step.trace
                .into_iter()
                .map(|event| LogLine::Trace { ts, event }),
        );
        log.extend(
            step.outputs
                .into_iter()
                .map(|output| LogLine::Output { ts, output }),
        );
    }
    log
}

#[test]
fn daemon_logs_replay_with_their_recorded_configuration() {
    assert_eq!(replay_log(&daemon_log()), Ok(4));
}

#[test]
fn daemon_logs_summarize_with_their_core_concurrency() {
    let summary = summarize_log(&daemon_log()).unwrap();
    assert_eq!(summary.jobs_done, 2);
    assert!(
        (summary.core_occupancy - 1.0).abs() < 1e-9,
        "{}",
        summary.core_occupancy
    );
}

#[test]
fn daemon_logs_with_a_broken_configuration_are_rejected() {
    let mut log = daemon_log();
    if let Some(LogLine::Header { workload, .. }) = log.first_mut() {
        *workload = workload.replace("multiprogramming = 2", "multiprogramming = 0");
    }
    assert!(replay_log(&log).unwrap_err().contains("multiprogramming"));
}
