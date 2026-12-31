use grusmi_abi::exe::Capability;
use grusmi_abi::{Executable, JobId, JobSpec, SYS_REQUEST_HUMAN, Ts};
use grusmi_hal::{Instr, Rng, encode_behavior};

use crate::workload::{Behavior, Workload};

const TICKET: &str = "Program ticket\n\n\nResolve the ticket, into result\nReturn result\n";

pub(crate) const ARRIVALS: u64 = 1;
pub(crate) const MIX: u64 = 2;
pub(crate) const BEHAVIOR: u64 = 3;
pub(crate) const TOOL: u64 = 4;
pub(crate) const OPERATOR: u64 = 5;
pub(crate) const CORE: u64 = 6;

#[derive(Clone, Debug, PartialEq)]
pub struct GeneratedJob {
    pub at: Ts,
    pub job: JobId,
    pub job_spec: JobSpec,
}

pub(crate) fn program(behavior: &Behavior) -> Result<Executable, String> {
    let mut can: Vec<&str> = Vec::new();
    for instruction in &behavior.instructions {
        let used = instruction
            .tool
            .as_deref()
            .or(instruction.ask_human.map(|_| SYS_REQUEST_HUMAN));
        can.extend(used.filter(|name| !can.contains(name)));
    }
    let can = can
        .into_iter()
        .map(str::parse)
        .collect::<Result<Vec<Capability>, String>>()?;
    grusmi_lang::compile(TICKET, &grusmi_lang::Phrases::builtin())
        .map(|program| program.with_tools(can))
        .map_err(|error| error.to_string())
}

pub fn compile(behavior: &Behavior, rng: &mut Rng) -> Vec<Instr> {
    let mut instrs = Vec::new();
    for instruction in &behavior.instructions {
        let repeats = instruction.repeat.map_or(1, |repeat| repeat.sample(rng));
        for _ in 0..repeats {
            let out = instruction.out.sample(rng);
            if let Some(tool) = &instruction.tool {
                instrs.push(Instr::Tool {
                    name: tool.clone(),
                    count: instruction.parallel.unwrap_or(1),
                    out,
                });
            } else if let Some(probability) = instruction.ask_human {
                if rng.chance(probability) {
                    instrs.push(Instr::AskHuman { out });
                }
            } else if instruction.exit.unwrap_or(false) {
                instrs.push(Instr::Exit {
                    out,
                    implicit: instruction.implicit,
                });
            }
        }
    }
    instrs
}

pub fn job_specs(workload: &Workload) -> Vec<GeneratedJob> {
    let mut arrivals = Rng::derive(workload.seed, &[ARRIVALS]);
    let rate_per_ms = workload.arrivals.rate_per_hour / 3_600_000.0;
    let total_weight: f64 = workload.job_mix.iter().map(|mix| mix.weight).sum();
    let mut clock = 0.0_f64;
    let mut generated = Vec::new();
    loop {
        clock += arrivals.exponential(rate_per_ms);
        let at = Ts(clock.round() as u64);
        if at.0 >= workload.duration.0 {
            break;
        }
        let index = generated.len() as u64;
        if workload.arrivals.max_jobs.is_some_and(|max| index >= max) {
            break;
        }
        let mut pick = Rng::derive(workload.seed, &[MIX, index]).unit() * total_weight;
        let mix = workload
            .job_mix
            .iter()
            .find(|mix| {
                pick -= mix.weight;
                pick < 0.0
            })
            .or_else(|| workload.job_mix.last())
            .expect("validated workloads have a job mix");
        let behavior = &workload.behaviors[&mix.behavior];
        let instrs = compile(
            behavior,
            &mut Rng::derive(workload.seed, &[BEHAVIOR, index]),
        );
        generated.push(GeneratedJob {
            at,
            job: JobId(index),
            job_spec: JobSpec {
                system_prompt: format!("You are a simulated agent.\n{}", encode_behavior(&instrs)),
                requires: mix.requires.clone(),
                ..JobSpec::new(program(behavior).expect("validated behaviors compile"))
            },
        });
    }
    generated
}
