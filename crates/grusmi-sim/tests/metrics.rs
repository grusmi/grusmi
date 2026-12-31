use grusmi_abi::{CoreId, JobId, Pid, ProcessState, RunPhase, TraceEvent, Ts, TurnId, Usage};
use grusmi_sim::{LogKind, LogLine, Summary, summarize};

fn trace(ms: u64, event: TraceEvent) -> LogLine {
    LogLine::Trace { ts: Ts(ms), event }
}

fn header() -> LogLine {
    LogLine::Header {
        version: 1,
        run: String::new(),
        kind: LogKind::Workload,
        seed: 9,
        workload: "not a workload".to_owned(),
    }
}

#[test]
fn summarizes_a_single_job() {
    let pid = Pid(0);
    let running = ProcessState::Running(RunPhase::Calling {
        core: CoreId::new("c1"),
    });
    let log = vec![
        header(),
        trace(0, TraceEvent::JobQueued { job: JobId(0) }),
        trace(0, TraceEvent::Admitted { job: JobId(0), pid }),
        trace(
            0,
            TraceEvent::StateChanged {
                pid,
                from: ProcessState::New,
                to: ProcessState::Ready,
            },
        ),
        trace(
            0,
            TraceEvent::StateChanged {
                pid,
                from: ProcessState::Ready,
                to: running.clone(),
            },
        ),
        trace(
            0,
            TraceEvent::TurnStarted {
                pid,
                turn: TurnId(0),
                core: CoreId::new("c1"),
            },
        ),
        trace(
            2_000,
            TraceEvent::TurnEnded {
                pid,
                turn: TurnId(0),
                core: CoreId::new("c1"),
                usage: Some(Usage {
                    input: 1_000,
                    output: 100,
                    cached_input: Some(400),
                    cache_written: None,
                }),
                cost: 0.5,
            },
        ),
        trace(
            2_000,
            TraceEvent::StateChanged {
                pid,
                from: running,
                to: ProcessState::Done,
            },
        ),
        trace(
            2_000,
            TraceEvent::JobFinished {
                job: JobId(0),
                pid,
                ok: true,
            },
        ),
    ];
    let summary = summarize(&log);
    assert_eq!(summary.seed, 9);
    assert_eq!(
        (summary.jobs_arrived, summary.jobs_done, summary.jobs_failed),
        (1, 1, 0)
    );
    assert!((summary.throughput_per_hour - 1_800.0).abs() < 1e-9);
    assert!((summary.latency_p50_s - 2.0).abs() < 1e-9);
    assert!((summary.admission_wait_p50_s).abs() < 1e-9);
    assert!((summary.mean_multiprogramming - 1.0).abs() < 1e-9);
    assert_eq!(
        (
            summary.input_tokens,
            summary.output_tokens,
            summary.cached_tokens
        ),
        (1_000, 100, 400)
    );
    assert!((summary.cost_usd - 0.5).abs() < 1e-9);
    assert!((summary.jain_fairness - 1.0).abs() < 1e-9);
    assert!((summary.core_occupancy).abs() < 1e-9);
}

#[test]
fn an_empty_run_has_zeros_and_no_nan() {
    let summary = summarize(&[header()]);
    assert_eq!(summary.jobs_arrived, 0);
    assert!((summary.throughput_per_hour).abs() < 1e-9);
    assert!((summary.jain_fairness - 1.0).abs() < 1e-9);
    let row = summary.csv_row();
    assert!(!row.contains("NaN") && !row.contains("inf"), "{row}");
}

#[test]
fn csv_rows_match_the_header() {
    let columns = Summary::CSV_HEADER.split(',').count();
    assert_eq!(summarize(&[header()]).csv_row().split(',').count(), columns);
}

#[test]
fn swap_in_tokens_count_the_first_turn_after_resuming() {
    let pid = Pid(0);
    let usage = |input, cached| {
        Some(Usage {
            input,
            output: 10,
            cached_input: Some(cached),
            cache_written: None,
        })
    };
    let log = vec![
        header(),
        trace(
            0,
            TraceEvent::TurnStarted {
                pid,
                turn: TurnId(0),
                core: CoreId::new("c1"),
            },
        ),
        trace(
            10,
            TraceEvent::TurnEnded {
                pid,
                turn: TurnId(0),
                core: CoreId::new("c1"),
                usage: usage(500, 0),
                cost: 0.0,
            },
        ),
        trace(20, TraceEvent::SwappedOut { pid }),
        trace(30, TraceEvent::SwappedIn { pid }),
        trace(
            40,
            TraceEvent::TurnStarted {
                pid,
                turn: TurnId(1),
                core: CoreId::new("c1"),
            },
        ),
        trace(
            50,
            TraceEvent::TurnEnded {
                pid,
                turn: TurnId(1),
                core: CoreId::new("c1"),
                usage: usage(800, 300),
                cost: 0.0,
            },
        ),
        trace(
            60,
            TraceEvent::TurnStarted {
                pid,
                turn: TurnId(2),
                core: CoreId::new("c1"),
            },
        ),
        trace(
            70,
            TraceEvent::TurnEnded {
                pid,
                turn: TurnId(2),
                core: CoreId::new("c1"),
                usage: usage(900, 800),
                cost: 0.0,
            },
        ),
    ];
    let summary = summarize(&log);
    assert_eq!(summary.swap_outs, 1);
    assert_eq!(summary.swapin_tokens, 500);
}

#[test]
fn jobs_still_live_at_the_cutoff_are_reported() {
    let log = vec![
        header(),
        trace(0, TraceEvent::JobQueued { job: JobId(0) }),
        trace(5, TraceEvent::JobQueued { job: JobId(1) }),
        trace(
            9,
            TraceEvent::JobFinished {
                job: JobId(0),
                pid: Pid(0),
                ok: true,
            },
        ),
    ];
    let summary = summarize(&log);
    assert_eq!(summary.jobs_unfinished, 1);
    assert!(
        Summary::CSV_HEADER.starts_with("seed,jobs_arrived,jobs_done,jobs_failed,jobs_unfinished,")
    );
    assert!(
        summary.csv_row().starts_with("9,2,1,0,1,"),
        "{}",
        summary.csv_row()
    );
}

#[test]
fn explicit_concurrency_drives_core_occupancy() {
    let pid = Pid(0);
    let log = vec![
        header(),
        trace(
            0,
            TraceEvent::TurnStarted {
                pid,
                turn: TurnId(0),
                core: CoreId::new("c1"),
            },
        ),
        trace(
            1_000,
            TraceEvent::TurnEnded {
                pid,
                turn: TurnId(0),
                core: CoreId::new("c1"),
                usage: None,
                cost: 0.0,
            },
        ),
        trace(
            2_000,
            TraceEvent::JobFinished {
                job: JobId(0),
                pid,
                ok: true,
            },
        ),
    ];
    assert!((grusmi_sim::summarize_with(&log, 1).core_occupancy - 0.5).abs() < 1e-9);
    assert!((grusmi_sim::summarize_with(&log, 2).core_occupancy - 0.25).abs() < 1e-9);
    assert!(summarize(&log).core_occupancy.abs() < 1e-9);
}
