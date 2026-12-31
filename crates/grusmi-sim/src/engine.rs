use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::{
    Confidentiality, CoreId, Dur, ExternalEvent, Input, JobId, JobSpec, Output, Pid, TimerId,
    TraceEvent, Ts,
};
use grusmi_core::{Kernel, Registry};
use grusmi_hal::{FakeCpu, Rng};

use crate::generate::{CORE, GeneratedJob, OPERATOR, TOOL, job_specs};
use crate::workload::{Workload, build_kernel};
use grusmi_abi::{LOG_VERSION, LogKind, LogLine};

fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

struct Engine<'w> {
    workload: &'w Workload,
    kernel: Kernel,
    cores: BTreeMap<CoreId, FakeCpu>,
    queue: BTreeMap<(Ts, u64), Input>,
    seq: u64,
    cancelled: BTreeSet<TimerId>,
    process_jobs: BTreeMap<Pid, JobId>,
    operator_asks: BTreeMap<JobId, u64>,
    log: Vec<LogLine>,
}

pub fn run(workload: &Workload, source: &str, registry: &Registry) -> Result<Vec<LogLine>, String> {
    execute(workload, source, registry, job_specs(workload))
}

pub fn run_jobs(
    workload: &Workload,
    source: &str,
    registry: &Registry,
    jobs: Vec<JobSpec>,
) -> Result<Vec<LogLine>, String> {
    let generated = jobs
        .into_iter()
        .enumerate()
        .map(|(index, job_spec)| GeneratedJob {
            at: Ts(0),
            job: JobId(index as u64),
            job_spec,
        })
        .collect();
    execute(workload, source, registry, generated)
}

fn execute(
    workload: &Workload,
    source: &str,
    registry: &Registry,
    jobs: Vec<GeneratedJob>,
) -> Result<Vec<LogLine>, String> {
    let mut engine = Engine::new(workload, source, registry, jobs)?;
    engine.run()?;
    Ok(engine.log)
}

impl<'w> Engine<'w> {
    fn new(
        workload: &'w Workload,
        source: &str,
        registry: &Registry,
        jobs: Vec<GeneratedJob>,
    ) -> Result<Engine<'w>, String> {
        let kernel = build_kernel(workload, registry)?;
        let cores = workload
            .cores
            .iter()
            .enumerate()
            .map(|(index, core)| {
                let seed = Rng::derive(workload.seed, &[CORE, index as u64]).next_u64();
                (
                    core.id.clone(),
                    FakeCpu::new(core.spec(), core.profile(), seed),
                )
            })
            .collect();
        let header = LogLine::Header {
            version: LOG_VERSION,
            run: String::new(),
            kind: LogKind::Workload,
            seed: workload.seed,
            workload: source.to_owned(),
        };
        let mut engine = Engine {
            workload,
            kernel,
            cores,
            queue: BTreeMap::new(),
            seq: 0,
            cancelled: BTreeSet::new(),
            process_jobs: BTreeMap::new(),
            operator_asks: BTreeMap::new(),
            log: vec![header],
        };
        for job_spec in jobs {
            engine.push(
                job_spec.at,
                Input::JobSubmitted {
                    job: job_spec.job,
                    job_spec: Box::new(job_spec.job_spec),
                },
            );
        }
        for core in &workload.cores {
            for outage in &core.outages {
                engine.push(
                    Ts(outage.start.0),
                    Input::CoreStatus {
                        core: core.id.clone(),
                        online: false,
                    },
                );
                engine.push(
                    Ts(outage.end.0),
                    Input::CoreStatus {
                        core: core.id.clone(),
                        online: true,
                    },
                );
            }
        }
        Ok(engine)
    }

    fn push(&mut self, at: Ts, input: Input) {
        self.queue.insert((at, self.seq), input);
        self.seq += 1;
    }

    fn run(&mut self) -> Result<(), String> {
        let end = Ts(self.workload.duration.0);
        while let Some(((ts, _), input)) = self.queue.pop_first() {
            if ts > end {
                return Ok(());
            }
            if let Input::TimerFired { timer } = &input
                && self.cancelled.remove(timer)
            {
                continue;
            }
            self.log.push(LogLine::Input {
                ts,
                input: input.clone(),
            });
            let step = self.kernel.handle(ts, input);
            self.kernel
                .check_invariants()
                .map_err(|error| format!("invariant violated at {} ms: {error}", ts.0))?;
            for event in step.trace {
                if let TraceEvent::Admitted { job, pid } = &event {
                    self.process_jobs.insert(*pid, *job);
                }
                self.log.push(LogLine::Trace { ts, event });
            }
            for output in step.outputs {
                self.log.push(LogLine::recorded(ts, output.clone()));
                self.execute(ts, output);
            }
        }
        let live = self.kernel.live_processes();
        if live > 0 {
            return Err(format!("simulation stalled with {live} live processes"));
        }
        Ok(())
    }

    fn job_of(&self, pid: Pid) -> u64 {
        self.process_jobs.get(&pid).map_or(u64::MAX, |job| job.0)
    }

    fn execute(&mut self, ts: Ts, output: Output) {
        match output {
            Output::InvokeCpu {
                pid,
                turn,
                core,
                request,
            } => {
                let Some(cpu) = self.cores.get(&core) else {
                    return;
                };
                let (result, latency) = cpu.respond(ts, &request);
                let input = match result {
                    Ok(response) => Input::TurnCompleted {
                        pid,
                        turn,
                        resolved: Default::default(),
                        unresolved: Default::default(),
                        response,
                    },
                    Err(error) => Input::TurnFailed { pid, turn, error },
                };
                self.push(ts.plus(latency), input);
            }
            Output::ResolveAction { pid, call_id, .. } => self.push(
                ts,
                Input::ActionResolved {
                    pid,
                    call_id,
                    resolved: None,
                    unresolved: None,
                },
            ),
            Output::RunTool {
                pid, call_id, tool, ..
            } => {
                let mut rng = Rng::derive(
                    self.workload.seed,
                    &[TOOL, self.job_of(pid), fnv1a(&call_id)],
                );
                let (duration, tokens) =
                    self.workload
                        .tools
                        .get(&tool)
                        .map_or((Dur::ZERO, 1), |config| {
                            (
                                config.duration.sample(&mut rng),
                                config.result_tokens.sample(&mut rng),
                            )
                        });
                let length = usize::try_from(tokens.saturating_mul(4)).unwrap_or(usize::MAX);
                self.push(
                    ts.plus(duration),
                    Input::ToolCompleted {
                        pid,
                        call_id,
                        output: "x".repeat(length),
                        failed: false,
                    },
                );
            }
            Output::AskOperator { pid, .. } => {
                let job = self.job_of(pid);
                let asked = self.operator_asks.entry(JobId(job)).or_insert(0);
                let index = *asked;
                *asked += 1;
                let mut rng = Rng::derive(self.workload.seed, &[OPERATOR, job, index]);
                let delay = self.workload.operator.reply_delay.sample(&mut rng);
                let event = ExternalEvent::OperatorReply {
                    text: "approved".to_owned(),
                    confidentiality: Confidentiality::Public,
                };
                self.push(ts.plus(delay), Input::External { pid, event });
            }
            Output::WriteNote {
                pid, call_id, note, ..
            } => self.push(ts, Input::NoteWritten { pid, call_id, note }),
            Output::SetTimer { timer, at } => self.push(at, Input::TimerFired { timer }),
            Output::CancelTimer { timer } => {
                self.cancelled.insert(timer);
            }
            Output::AskApproval { pid, call_id, .. } => {
                self.push(
                    ts,
                    Input::Approval {
                        pid,
                        call_id,
                        allow: true,
                    },
                );
            }
        }
    }
}
