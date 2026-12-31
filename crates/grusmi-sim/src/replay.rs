use std::panic::{self, AssertUnwindSafe};

use grusmi_abi::{LogKind, LogLine};
use grusmi_core::{Kernel, Registry};

use crate::workload::{Workload, build_kernel};

pub fn replay(log: &[LogLine], registry: &Registry) -> Result<usize, String> {
    let Some(LogLine::Header {
        kind,
        seed,
        workload: source,
        ..
    }) = log.first()
    else {
        return Err("line 1: the log does not start with a header".to_owned());
    };
    if *kind != LogKind::Workload {
        return Err(
            "line 1: not a simulation log; replay it with the runtime configuration".to_owned(),
        );
    }
    let mut workload = Workload::parse(source)?;
    workload.seed = *seed;
    replay_with(log, build_kernel(&workload, registry)?)
}

pub fn replay_with(log: &[LogLine], kernel: Kernel) -> Result<usize, String> {
    restore(log, kernel).map(|(_, inputs)| inputs)
}

pub fn restore(log: &[LogLine], kernel: Kernel) -> Result<(Kernel, usize), String> {
    let (kernel, inputs, missing) = walk(log, kernel)?;
    if !missing.is_empty() {
        let last = log
            .iter()
            .rposition(|line| matches!(line, LogLine::Input { .. }))
            .unwrap_or(0);
        return Err(format!("line {}: replay diverged", last + 1));
    }
    Ok((kernel, inputs))
}

pub fn complete(log: &[LogLine], kernel: Kernel) -> Result<(Kernel, Vec<LogLine>), String> {
    walk(log, kernel).map(|(kernel, _, missing)| (kernel, missing))
}

fn walk(log: &[LogLine], mut kernel: Kernel) -> Result<(Kernel, usize, Vec<LogLine>), String> {
    if !matches!(log.first(), Some(LogLine::Header { .. })) {
        return Err("line 1: the log does not start with a header".to_owned());
    }
    let mut index = 1;
    let mut inputs = 0;
    let mut missing = Vec::new();
    while index < log.len() {
        let LogLine::Input { ts, input } = &log[index] else {
            return Err(format!("line {}: expected an input", index + 1));
        };
        let step = panic::catch_unwind(AssertUnwindSafe(|| kernel.handle(*ts, input.clone())))
            .map_err(|_| format!("line {}: the kernel panicked", index + 1))?;
        kernel
            .check_invariants()
            .map_err(|error| format!("line {}: invariant violated: {error}", index + 1))?;
        let produced: Vec<LogLine> = step
            .trace
            .into_iter()
            .map(|event| LogLine::Trace { ts: *ts, event })
            .chain(
                step.outputs
                    .into_iter()
                    .map(|output| LogLine::recorded(*ts, output)),
            )
            .collect();
        let next = log[index + 1..]
            .iter()
            .position(|line| matches!(line, LogLine::Input { .. }))
            .map_or(log.len(), |offset| index + 1 + offset);
        let recorded: Vec<LogLine> = log[index + 1..next]
            .iter()
            .map(LogLine::normalized)
            .collect();
        let last = next == log.len();
        let matches = if last {
            produced.starts_with(&recorded)
        } else {
            produced == recorded
        };
        if !matches {
            return Err(format!("line {}: replay diverged", index + 1));
        }
        if last {
            missing = produced[recorded.len()..].to_vec();
        }
        inputs += 1;
        index = next;
    }
    Ok((kernel, inputs, missing))
}
