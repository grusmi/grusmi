use std::fs;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;
use std::thread;

use grusmi_abi::{LogKind, LogLine, NodeManifest};
use grusmi_core::Kernel;
use grusmi_devices::HttpDriver;
use grusmi_runtime::{External, HTTP_DRIVER, WalConfig, build_devices};
use grusmi_sched::default_registry;
use grusmi_sim::{
    Summary, Workload, from_jsonl, replay, replay_with, run, summarize, summarize_with, to_jsonl,
};

pub fn parse_seeds(text: &str) -> Result<Vec<u64>, String> {
    let (lo, hi) = text.split_once("..").unwrap_or((text, text));
    let lo: u64 = lo
        .trim()
        .parse()
        .map_err(|_| format!("invalid seed range `{text}`"))?;
    let hi: u64 = hi
        .trim()
        .parse()
        .map_err(|_| format!("invalid seed range `{text}`"))?;
    if lo > hi {
        return Err(format!("seed range `{text}` is empty"));
    }
    Ok((lo..=hi).collect())
}

fn run_one(workload: &Workload, source: &str, seed: u64, out: &Path) -> Result<Summary, String> {
    let mut workload = workload.clone();
    workload.seed = seed;
    let log = run(&workload, source, &default_registry())
        .map_err(|error| format!("seed {seed}: {error}"))?;
    fs::write(out.join(format!("seed-{seed}.jsonl")), to_jsonl(&log))
        .map_err(|error| error.to_string())?;
    Ok(summarize(&log))
}

pub fn run_seeds(source: &str, seeds: &[u64], out: &Path) -> Result<Vec<Summary>, String> {
    let workload = Workload::parse(source)?;
    fs::create_dir_all(out).map_err(|error| error.to_string())?;
    let workers = thread::available_parallelism().map_or(1, NonZeroUsize::get);
    let chunk = seeds.len().div_ceil(workers).max(1);
    let results: Vec<Result<Vec<Summary>, String>> = thread::scope(|scope| {
        let handles: Vec<_> = seeds
            .chunks(chunk)
            .map(|batch| {
                let workload = &workload;
                scope.spawn(move || {
                    batch
                        .iter()
                        .map(|seed| run_one(workload, source, *seed, out))
                        .collect::<Result<Vec<_>, String>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err("a worker thread panicked".to_owned()))
            })
            .collect()
    });
    let mut summaries: Vec<Summary> = results
        .into_iter()
        .collect::<Result<Vec<_>, String>>()?
        .concat();
    summaries.sort_by_key(|summary| summary.seed);
    let mut csv = format!("{}\n", Summary::CSV_HEADER);
    for summary in &summaries {
        csv.push_str(&summary.csv_row());
        csv.push('\n');
    }
    fs::write(out.join("summary.csv"), csv).map_err(|error| error.to_string())?;
    Ok(summaries)
}

fn described(nodes: &[NodeManifest]) -> External {
    let mut external = External::default();
    for node in nodes.iter().filter(|node| node.driver == HTTP_DRIVER) {
        let http = HttpDriver::without_network();
        external.devices.insert(node.name.clone(), Arc::new(http));
    }
    external
}

fn recorded(log: &[LogLine]) -> Option<Result<(Kernel, u64), String>> {
    let Some(LogLine::Header { kind, workload, .. }) = log.first() else {
        return None;
    };
    let registry = default_registry();
    match kind {
        LogKind::Workload => None,
        LogKind::Daemon => Some(WalConfig::from_toml(workload).and_then(|config| {
            let devices = build_devices(&config.nodes, &described(&config.nodes))?;
            let kernel = config.build_kernel_with_devices(&registry, &devices)?;
            Ok((kernel, config.concurrency()))
        })),
    }
}

pub fn replay_log(log: &[LogLine]) -> Result<usize, String> {
    match recorded(log) {
        Some(setup) => replay_with(log, setup?.0),
        None => replay(log, &default_registry()),
    }
}

pub fn summarize_log(log: &[LogLine]) -> Result<Summary, String> {
    match recorded(log) {
        Some(setup) => Ok(summarize_with(log, setup?.1)),
        None => Ok(summarize(log)),
    }
}

fn read_log(path: &Path) -> Result<Vec<LogLine>, String> {
    let text = fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    from_jsonl(&text)
}

pub fn replay_file(path: &Path) -> Result<usize, String> {
    replay_log(&read_log(path)?)
}

pub fn metrics_file(path: &Path) -> Result<String, String> {
    let summary = summarize_log(&read_log(path)?)?;
    Ok(format!("{}\n{}", Summary::CSV_HEADER, summary.csv_row()))
}
