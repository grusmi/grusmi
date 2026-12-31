use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::{JobId, Pid, ProcessState, TraceEvent, Ts, TurnId};

use crate::workload::Workload;
use grusmi_abi::LogLine;

#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    pub seed: u64,
    pub jobs_arrived: u64,
    pub jobs_done: u64,
    pub jobs_failed: u64,
    pub jobs_unfinished: u64,
    pub throughput_per_hour: f64,
    pub latency_p50_s: f64,
    pub latency_p90_s: f64,
    pub latency_p99_s: f64,
    pub admission_wait_p50_s: f64,
    pub mean_multiprogramming: f64,
    pub core_occupancy: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub cost_usd: f64,
    pub swapin_tokens: u64,
    pub swap_outs: u64,
    pub jain_fairness: f64,
    pub retries: u64,
    pub budget_warnings: u64,
}

impl Summary {
    pub const CSV_HEADER: &str = "seed,jobs_arrived,jobs_done,jobs_failed,jobs_unfinished,throughput_per_hour,latency_p50_s,latency_p90_s,latency_p99_s,admission_wait_p50_s,mean_multiprogramming,core_occupancy,input_tokens,output_tokens,cached_tokens,cost_usd,swapin_tokens,swap_outs,jain_fairness,retries,budget_warnings";

    pub fn csv_row(&self) -> String {
        format!(
            "{},{},{},{},{},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{},{},{},{:.3},{},{},{:.3},{},{}",
            self.seed,
            self.jobs_arrived,
            self.jobs_done,
            self.jobs_failed,
            self.jobs_unfinished,
            self.throughput_per_hour,
            self.latency_p50_s,
            self.latency_p90_s,
            self.latency_p99_s,
            self.admission_wait_p50_s,
            self.mean_multiprogramming,
            self.core_occupancy,
            self.input_tokens,
            self.output_tokens,
            self.cached_tokens,
            self.cost_usd,
            self.swapin_tokens,
            self.swap_outs,
            self.jain_fairness,
            self.retries,
            self.budget_warnings,
        )
    }
}

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((fraction * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
    sorted[rank - 1]
}

fn is_active(state: &ProcessState) -> bool {
    matches!(state, ProcessState::Ready | ProcessState::Running(_))
}

fn jain(values: &[f64]) -> f64 {
    let sum: f64 = values.iter().sum();
    let squares: f64 = values.iter().map(|value| value * value).sum();
    if values.is_empty() || squares == 0.0 {
        return 1.0;
    }
    sum * sum / (values.len() as f64 * squares)
}

pub fn summarize(log: &[LogLine]) -> Summary {
    let concurrency = match log.first() {
        Some(LogLine::Header { workload, .. }) => Workload::parse(workload).map_or(0, |parsed| {
            parsed
                .cores
                .iter()
                .map(|core| u64::from(core.concurrency))
                .sum()
        }),
        _ => 0,
    };
    summarize_with(log, concurrency)
}

pub fn summarize_with(log: &[LogLine], concurrency: u64) -> Summary {
    let seed = match log.first() {
        Some(LogLine::Header { seed, .. }) => *seed,
        _ => 0,
    };
    let end = log.iter().filter_map(LogLine::ts).max().unwrap_or(Ts::ZERO);
    let mut queued: BTreeMap<JobId, Ts> = BTreeMap::new();
    let mut waits = Vec::new();
    let mut latencies = Vec::new();
    let mut admitted_at: BTreeMap<Pid, Ts> = BTreeMap::new();
    let mut process_output: BTreeMap<Pid, u64> = BTreeMap::new();
    let mut rates = Vec::new();
    let mut turn_start: BTreeMap<TurnId, Ts> = BTreeMap::new();
    let mut swapped_in: BTreeSet<Pid> = BTreeSet::new();
    let mut summary = Summary {
        seed,
        jobs_arrived: 0,
        jobs_done: 0,
        jobs_failed: 0,
        jobs_unfinished: 0,
        throughput_per_hour: 0.0,
        latency_p50_s: 0.0,
        latency_p90_s: 0.0,
        latency_p99_s: 0.0,
        admission_wait_p50_s: 0.0,
        mean_multiprogramming: 0.0,
        core_occupancy: 0.0,
        input_tokens: 0,
        output_tokens: 0,
        cached_tokens: 0,
        cost_usd: 0.0,
        swapin_tokens: 0,
        swap_outs: 0,
        jain_fairness: 1.0,
        retries: 0,
        budget_warnings: 0,
    };
    let mut busy_ms = 0_u64;
    let mut active = 0_i64;
    let mut last_change = Ts::ZERO;
    let mut area = 0.0_f64;
    for line in log {
        let LogLine::Trace { ts, event } = line else {
            continue;
        };
        match event {
            TraceEvent::JobQueued { job } => {
                summary.jobs_arrived += 1;
                queued.insert(*job, *ts);
            }
            TraceEvent::Admitted { job, pid } => {
                admitted_at.insert(*pid, *ts);
                if let Some(arrived) = queued.get(job) {
                    waits.push(ts.since(*arrived).as_secs_f64());
                }
            }
            TraceEvent::StateChanged { from, to, .. } => {
                let delta = i64::from(is_active(to)) - i64::from(is_active(from));
                if delta != 0 {
                    area += active as f64 * ts.since(last_change).0 as f64;
                    last_change = *ts;
                    active += delta;
                }
            }
            TraceEvent::TurnStarted { turn, .. } => {
                turn_start.insert(*turn, *ts);
            }
            TraceEvent::TurnEnded {
                pid,
                turn,
                usage,
                cost,
                ..
            } => {
                if let Some(start) = turn_start.remove(turn) {
                    busy_ms += ts.since(start).0;
                }
                if let Some(usage) = usage {
                    summary.input_tokens += usage.input;
                    summary.output_tokens += usage.output;
                    summary.cached_tokens += usage.cached();
                    *process_output.entry(*pid).or_default() += usage.output;
                    if swapped_in.remove(pid) {
                        summary.swapin_tokens += usage.uncached_input();
                    }
                }
                summary.cost_usd += cost;
            }
            TraceEvent::SwappedOut { .. } => summary.swap_outs += 1,
            TraceEvent::SwappedIn { pid } => {
                swapped_in.insert(*pid);
            }
            TraceEvent::JobFinished { job, pid, ok } => {
                if *ok {
                    summary.jobs_done += 1;
                    if let Some(arrived) = queued.get(job) {
                        latencies.push(ts.since(*arrived).as_secs_f64());
                    }
                    if let Some(start) = admitted_at.get(pid) {
                        let seconds = ts.since(*start).as_secs_f64().max(0.001);
                        rates.push(process_output.get(pid).copied().unwrap_or(0) as f64 / seconds);
                    }
                } else {
                    summary.jobs_failed += 1;
                }
            }
            TraceEvent::Retried { .. } => summary.retries += 1,
            TraceEvent::BudgetWarned { .. } => summary.budget_warnings += 1,
            _ => {}
        }
    }
    area += active as f64 * end.since(last_change).0 as f64;
    latencies.sort_by(f64::total_cmp);
    waits.sort_by(f64::total_cmp);
    if end.0 > 0 {
        summary.throughput_per_hour = summary.jobs_done as f64 / (end.0 as f64 / 3_600_000.0);
        summary.mean_multiprogramming = area / end.0 as f64;
        if concurrency > 0 {
            summary.core_occupancy = busy_ms as f64 / (end.0 as f64 * concurrency as f64);
        }
    }
    summary.latency_p50_s = percentile(&latencies, 0.5);
    summary.latency_p90_s = percentile(&latencies, 0.9);
    summary.latency_p99_s = percentile(&latencies, 0.99);
    summary.admission_wait_p50_s = percentile(&waits, 0.5);
    summary.jain_fairness = jain(&rates);
    summary.jobs_unfinished = summary
        .jobs_arrived
        .saturating_sub(summary.jobs_done + summary.jobs_failed);
    summary
}
