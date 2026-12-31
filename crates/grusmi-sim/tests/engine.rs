use grusmi_abi::{Input, TraceEvent};
use grusmi_sched::default_registry;
use grusmi_sim::{LogLine, Workload, from_jsonl, replay, run, to_jsonl};

const SMALL: &str = include_str!("../../../workloads/small.toml");

fn simulate(source: &str) -> Vec<LogLine> {
    let workload = Workload::parse(source).unwrap();
    run(&workload, source, &default_registry()).unwrap()
}

fn count(log: &[LogLine], predicate: impl Fn(&TraceEvent) -> bool) -> usize {
    log.iter()
        .filter(|line| matches!(line, LogLine::Trace { event, .. } if predicate(event)))
        .count()
}

#[test]
fn every_job_of_a_small_workload_finishes() {
    let log = simulate(SMALL);
    let queued = count(&log, |event| matches!(event, TraceEvent::JobQueued { .. }));
    let finished = count(&log, |event| {
        matches!(event, TraceEvent::JobFinished { .. })
    });
    assert_eq!(queued, 20);
    assert_eq!(finished, 20);
    assert!(matches!(
        log.first(),
        Some(LogLine::Header {
            version: 1,
            seed: 1,
            ..
        })
    ));
}

#[test]
fn the_same_seed_produces_the_same_log_byte_for_byte() {
    assert_eq!(to_jsonl(&simulate(SMALL)), to_jsonl(&simulate(SMALL)));
    let other = SMALL.replace("seed = 1", "seed = 2");
    assert_ne!(to_jsonl(&simulate(SMALL)), to_jsonl(&simulate(&other)));
}

#[test]
fn logs_round_trip_and_replay_exactly() {
    let log = simulate(SMALL);
    let parsed = from_jsonl(&to_jsonl(&log)).unwrap();
    assert_eq!(parsed, log);
    let inputs = log
        .iter()
        .filter(|line| matches!(line, LogLine::Input { .. }))
        .count();
    assert_eq!(replay(&parsed, &default_registry()), Ok(inputs));
}

#[test]
fn tampered_logs_fail_to_replay() {
    let mut log = simulate(SMALL);
    let position = log
        .iter()
        .position(|line| {
            matches!(
                line,
                LogLine::Trace {
                    event: TraceEvent::JobQueued { .. },
                    ..
                }
            )
        })
        .unwrap();
    log.remove(position);
    let error = replay(&log, &default_registry()).unwrap_err();
    assert!(error.contains("replay diverged"), "{error}");
}

#[test]
fn corrupted_logs_report_the_line_number() {
    let text = to_jsonl(&simulate(SMALL));
    let mut lines: Vec<&str> = text.lines().collect();
    lines[3] = "{ not json";
    let error = from_jsonl(&lines.join("\n")).unwrap_err();
    assert!(error.starts_with("line 4:"), "{error}");
}

#[test]
fn a_full_outage_delays_the_run_without_stalling_it() {
    let source = SMALL
        .replace(
            "cache = { kind = \"none\" }",
            "cache = { kind = \"none\" }\noutages = [{ start = \"0ms\", end = \"20m\" }]",
        )
        .replace(
            "cache = { kind = \"explicit\", ttl = \"5m\" }",
            "cache = { kind = \"explicit\", ttl = \"5m\" }\noutages = [{ start = \"0ms\", end = \"20m\" }]",
        );
    let log = simulate(&source);
    assert_eq!(
        count(&log, |event| matches!(
            event,
            TraceEvent::JobFinished { .. }
        )),
        20
    );
    assert!(log.iter().any(|line| matches!(
        line,
        LogLine::Input {
            input: Input::CoreStatus { online: false, .. },
            ..
        }
    )));
}

#[test]
fn example_logs_replay_after_a_json_round_trip() {
    const EXAMPLE: &str = include_str!("../../../workloads/example.toml");
    let log = simulate(EXAMPLE);
    let parsed = from_jsonl(&to_jsonl(&log)).unwrap();
    let inputs = log
        .iter()
        .filter(|line| matches!(line, LogLine::Input { .. }))
        .count();
    assert_eq!(replay(&parsed, &default_registry()), Ok(inputs));
}

#[test]
fn replay_with_accepts_a_prebuilt_kernel_and_rejects_daemon_logs_elsewhere() {
    let log = simulate(SMALL);
    let inputs = log
        .iter()
        .filter(|line| matches!(line, LogLine::Input { .. }))
        .count();
    let kernel =
        grusmi_sim::build_kernel(&Workload::parse(SMALL).unwrap(), &default_registry()).unwrap();
    assert_eq!(grusmi_sim::replay_with(&log, kernel), Ok(inputs));
    let mut daemon_log = log.clone();
    if let Some(LogLine::Header { kind, .. }) = daemon_log.first_mut() {
        *kind = grusmi_abi::LogKind::Daemon;
    }
    let error = replay(&daemon_log, &default_registry()).unwrap_err();
    assert!(error.contains("not a simulation log"), "{error}");
}

fn inputs(log: &[LogLine]) -> usize {
    log.iter()
        .filter(|line| matches!(line, LogLine::Input { .. }))
        .count()
}

#[test]
fn simulated_logs_record_model_calls_by_digest() {
    let log = simulate(SMALL);
    assert!(
        log.iter()
            .any(|line| matches!(line, LogLine::Invoked { .. }))
    );
    assert!(!log.iter().any(|line| matches!(
        line,
        LogLine::Output {
            output: grusmi_abi::Output::InvokeCpu { .. },
            ..
        }
    )));
}

#[test]
fn a_changed_request_digest_diverges() {
    let mut log = simulate(SMALL);
    let invoked = log
        .iter_mut()
        .find_map(|line| match line {
            LogLine::Invoked { digest, .. } => Some(digest),
            _ => None,
        })
        .unwrap();
    *invoked ^= 1;
    let error = replay(&log, &default_registry()).unwrap_err();
    assert!(error.contains("replay diverged"), "{error}");
}

#[test]
fn logs_with_full_model_calls_still_replay() {
    let log = simulate(SMALL);
    let mut kernel =
        grusmi_sim::build_kernel(&Workload::parse(SMALL).unwrap(), &default_registry()).unwrap();
    let mut old = vec![log[0].clone()];
    for line in &log {
        let LogLine::Input { ts, input } = line else {
            continue;
        };
        old.push(line.clone());
        let step = kernel.handle(*ts, input.clone());
        old.extend(
            step.trace
                .into_iter()
                .map(|event| LogLine::Trace { ts: *ts, event }),
        );
        old.extend(
            step.outputs
                .into_iter()
                .map(|output| LogLine::Output { ts: *ts, output }),
        );
    }
    assert!(old.iter().any(|line| matches!(
        line,
        LogLine::Output {
            output: grusmi_abi::Output::InvokeCpu { .. },
            ..
        }
    )));
    assert_eq!(replay(&old, &default_registry()), Ok(inputs(&log)));
}

struct Panicking;

impl grusmi_core::Admission for Panicking {
    fn admit(&mut self, _view: &grusmi_core::AdmissionView) -> Vec<grusmi_abi::JobId> {
        panic!("broken admission policy")
    }
}

#[test]
fn a_kernel_that_panics_fails_the_replay_instead_of_the_caller() {
    let log = simulate(SMALL);
    let mut registry = default_registry();
    registry.register_admission("fifo", |_| Ok(Box::new(Panicking)));
    let error = replay(&log, &registry).unwrap_err();
    assert!(error.contains("the kernel panicked"), "{error}");
}
