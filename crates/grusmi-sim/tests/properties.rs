use std::collections::BTreeSet;

use grusmi_abi::{Input, TraceEvent};
use grusmi_sched::default_registry;
use grusmi_sim::{LogLine, Workload, from_jsonl, replay, run, to_jsonl};
use proptest::prelude::*;

fn workload_toml(
    multiprogramming: usize,
    counts_blocked: bool,
    cores: usize,
    concurrency: u32,
    swap_minutes: Option<u64>,
    seed: u64,
    failure_rate: f64,
) -> String {
    let swapper = swap_minutes.map_or_else(
        || "{ kind = \"never\" }".to_owned(),
        |minutes| format!("{{ kind = \"threshold\", after = \"{minutes}m\" }}"),
    );
    let core_tables: String = (0..cores)
        .map(|index| {
            format!(
                "[[cores]]\nid = \"core-{index}\"\nspeed_tps = {}\nconcurrency = {concurrency}\ncost = {{ input = {index}.0, output = 2.0, cached_input = 0.1 }}\ncache = {{ kind = \"explicit\", ttl = \"5m\" }}\nfailure_rate = {failure_rate}\n\n",
                30 + 20 * index
            )
        })
        .collect();
    format!(
        r#"seed = {seed}
duration = "96h"

[arrivals]
process = "poisson"
rate_per_hour = 30
max_jobs = 12

[[job_mix]]
weight = 1.0
behavior = "mixed"

[behaviors.mixed]
instructions = [
  {{ tool = "fs.read", out = "50..150", repeat = "1..3", parallel = 2 }},
  {{ tool = "tests.run", out = "20..60", repeat = "0..2" }},
  {{ ask_human = 0.5, out = "10..30" }},
  {{ exit = true, out = "20..80" }},
]

[tools."fs.read"]
duration = {{ dist = "uniform", min = "100ms", max = "3s" }}
result_tokens = "50..300"

[tools."tests.run"]
duration = {{ dist = "lognormal", median = "3m", p90 = "15m" }}
result_tokens = "50..300"

[operator]
reply_delay = {{ dist = "lognormal", median = "10m", p90 = "60m" }}

[kernel]
multiprogramming = {multiprogramming}
counts_blocked = {counts_blocked}
quantum_turns = 2
budget = {{ soft_tokens = 400000, hard_tokens = 500000 }}
swapper = {swapper}

{core_tables}"#
    )
}

fn simulate(source: &str) -> Result<Vec<LogLine>, String> {
    let workload = Workload::parse(source)?;
    run(&workload, source, &default_registry())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn the_kernel_keeps_its_invariants(
        multiprogramming in 1_usize..5,
        counts_blocked in any::<bool>(),
        cores in 1_usize..3,
        concurrency in 1_u32..4,
        swap_minutes in proptest::option::of(1_u64..30),
        seed in 0_u64..1_000_000,
        failures in 0_u32..3,
    ) {
        let source = workload_toml(
            multiprogramming, counts_blocked, cores, concurrency, swap_minutes, seed, f64::from(failures) * 0.05,
        );
        let log = simulate(&source);
        prop_assert!(log.is_ok(), "{:?}", log.as_ref().err());
        let log = log.unwrap();

        let queued = log.iter().filter(|line| matches!(line, LogLine::Trace { event: TraceEvent::JobQueued { .. }, .. })).count();
        let finished = log.iter().filter(|line| matches!(line, LogLine::Trace { event: TraceEvent::JobFinished { .. }, .. })).count();
        prop_assert_eq!(queued, finished);

        let reported: u64 = log.iter().filter_map(|line| match line {
            LogLine::Input { input: Input::TurnCompleted { response, .. }, .. } => Some(response.usage.total()),
            _ => None,
        }).sum();
        let accounted: u64 = log.iter().filter_map(|line| match line {
            LogLine::Trace { event: TraceEvent::TurnEnded { usage: Some(usage), .. }, .. } => Some(usage.total()),
            _ => None,
        }).sum();
        prop_assert_eq!(reported, accounted);

        let mut finished_processes = BTreeSet::new();
        for line in &log {
            if let LogLine::Trace { event, .. } = line {
                match event {
                    TraceEvent::StateChanged { pid, .. } => prop_assert!(!finished_processes.contains(pid)),
                    TraceEvent::JobFinished { pid, .. } => { finished_processes.insert(*pid); }
                    _ => {}
                }
            }
        }

        prop_assert_eq!(to_jsonl(&log), to_jsonl(&simulate(&source).unwrap()));

        let inputs = log.iter().filter(|line| matches!(line, LogLine::Input { .. })).count();
        let parsed = from_jsonl(&to_jsonl(&log)).unwrap();
        prop_assert_eq!(replay(&parsed, &default_registry()), Ok(inputs));
    }
}
