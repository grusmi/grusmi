use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::convert::identity;
use std::sync::LazyLock;

use grusmi_abi::control::JobStatus;
use grusmi_abi::{
    Block, CLI_USER, Confidentiality, CoreProperties, CpuResponse, Executable, ExternalEvent,
    Finish, Input, Isolation, JobId, JobSpec, NodeManifest, Output, Pid, SYS_EXIT, Schema,
    ToolCall, TraceEvent, TurnId, Usage, device::DriverClass, normalize_path, operation_label,
};
use grusmi_core::Kernel;
use grusmi_devices::Answer;
use grusmi_hal::DeviceCall;
use grusmi_runtime::{
    DAEMON_MULTIPROGRAMMING, DaemonFile, External, OPENAI_DRIVER, WalConfig, resolved_action,
    resolved_paths,
};
use grusmi_sched::default_registry;
use serde_json::{Value, json};
use tokio::runtime::{Builder, Runtime};

use crate::agenda::Agenda;
use crate::casefile::{Case, NodeSection, OperatorReply, Turn};
use crate::devices::Bench;
use crate::script::Script;
use crate::steps::{StepRef, steps};

const JOB: JobId = JobId(0);
const CORE: &str = "case";
const MAX_EVENTS: usize = 1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepBlock {
    pub line: u32,
    pub place: Option<String>,
    pub block: Block,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    pub status: Option<JobStatus>,
    pub value: Option<Value>,
    pub failure: Option<String>,
    pub calls: Vec<String>,
    pub told: Vec<String>,
    pub blocks: Vec<StepBlock>,
    pub ran: Vec<u32>,
    pub files: BTreeMap<(String, String), String>,
    pub script_errors: Vec<String>,
}

static TIMERS: LazyLock<Runtime> = LazyLock::new(|| {
    Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime with only timers can be built")
});

fn waited<F: Future>(work: F) -> F::Output {
    let _timers = TIMERS.enter();
    pollster::block_on(work)
}

pub fn run_case(
    executable: &Executable,
    nodes: &BTreeMap<String, NodeSection>,
    case: &Case,
) -> Outcome {
    prepare(executable, nodes, case).map_or_else(
        |problem| Outcome {
            script_errors: vec![problem],
            ..Outcome::default()
        },
        |(bench, mut run)| {
            let stopped = run.drive(&bench).err();
            run.outcome(&bench, case, stopped)
        },
    )
}

fn prepare(
    executable: &Executable,
    nodes: &BTreeMap<String, NodeSection>,
    case: &Case,
) -> Result<(Bench, Run), String> {
    let bench = Bench::new(executable, nodes, case)?;
    let mut file = DaemonFile::parse("")?;
    file.nodes.push(core_node());
    let kernel = WalConfig::with_devices(&file, 0, &bench.table, &External::default())?
        .build_kernel_with_devices(&default_registry(), &bench.table)?;
    let arguments = executable
        .read_arguments(&case.inputs)?
        .into_iter()
        .map(|(name, value)| (name, Schema::render(&value)))
        .collect();
    let job_spec = JobSpec {
        arguments,
        confidential: case.confidential.clone(),
        policy: Some(file.user_policy(CLI_USER)?),
        ..JobSpec::new(executable.clone())
    };
    let steps = steps(executable);
    let run = Run {
        kernel,
        script: Script::new(&steps, &case.replies)?,
        steps,
        operator: case.operator.iter().cloned().collect(),
        inputs: VecDeque::from([Input::JobSubmitted {
            job: JOB,
            job_spec: Box::new(job_spec),
        }]),
        turns: BTreeMap::new(),
        agenda: Agenda::default(),
        lines: BTreeMap::new(),
        rejections: BTreeMap::new(),
        calls: Vec::new(),
        told: Vec::new(),
        ran: Vec::new(),
        next_call: 0,
    };
    Ok((bench, run))
}

fn core_node() -> NodeManifest {
    NodeManifest {
        name: CORE.to_owned(),
        driver: OPENAI_DRIVER.to_owned(),
        class: DriverClass::Core,
        max_confidentiality: Confidentiality::Confidential,
        settings: BTreeMap::new(),
        secrets: Vec::new(),
        network: Vec::new(),
        paths: Vec::new(),
        commit: Vec::new(),
        isolation: Isolation::Full,
        core: Some(CoreProperties {
            concurrency: DAEMON_MULTIPROGRAMMING as u32,
            images: true,
            ..CoreProperties::default()
        }),
        server_box: None,
        session: None,
        signed_in: None,
        ops: Vec::new(),
    }
}

struct Run {
    kernel: Kernel,
    script: Script,
    steps: Vec<StepRef>,
    operator: VecDeque<OperatorReply>,
    inputs: VecDeque<Input>,
    turns: BTreeMap<Pid, TurnId>,
    agenda: Agenda,
    lines: BTreeMap<Pid, u32>,
    rejections: BTreeMap<Pid, String>,
    calls: Vec<String>,
    told: Vec<String>,
    ran: Vec<u32>,
    next_call: u64,
}

impl Run {
    fn drive(&mut self, bench: &Bench) -> Result<(), String> {
        for _ in 0..MAX_EVENTS {
            let Some(input) = self.next_input(bench)? else {
                return Err(format!("the program stopped; {}", self.unfinished()));
            };
            let step = self.kernel.handle(self.agenda.tick(), input);
            self.kernel
                .check_invariants()
                .map_err(|problem| format!("the kernel broke an invariant: {problem}"))?;
            for event in step.trace {
                self.observe(event);
            }
            for output in step.outputs {
                self.perform(bench, output)?;
            }
            if self.kernel.job_end(JOB).is_some() {
                return Ok(());
            }
        }
        Err(format!(
            "the case was stopped after {MAX_EVENTS} events; {}",
            self.unfinished()
        ))
    }

    fn next_input(&mut self, bench: &Bench) -> Result<Option<Input>, String> {
        if let Some(timer) = self.agenda.due() {
            return Ok(Some(Input::TimerFired { timer }));
        }
        if let Some(input) = self.inputs.pop_front() {
            return Ok(Some(input));
        }
        if let Some((pid, turn)) = self.turns.pop_first() {
            let response = self.answer(pid)?;
            let clearance = self.kernel.clearance(pid);
            let (resolved, unresolved) = waited(resolved_paths(
                bench.table.of_job(JOB),
                &clearance,
                &response,
            ));
            return Ok(Some(Input::TurnCompleted {
                pid,
                turn,
                response,
                resolved,
                unresolved,
            }));
        }
        Ok(self
            .agenda
            .skip_to_next()
            .map(|timer| Input::TimerFired { timer }))
    }

    fn observe(&mut self, event: TraceEvent) {
        match event {
            TraceEvent::InstructionStarted { line, pid, .. } => {
                self.lines.insert(pid, line);
                self.ran.push(line);
            }
            TraceEvent::Cloned { parent, child, .. } => {
                if let Some(line) = self.lines.get(&parent).copied() {
                    self.lines.insert(child, line);
                }
            }
            TraceEvent::OperatorTold { text, .. } => self.told.push(text),
            TraceEvent::ResultRejected { pid, problem, .. } => {
                self.rejections.insert(pid, problem);
            }
            _ => {}
        }
    }

    fn perform(&mut self, bench: &Bench, output: Output) -> Result<(), String> {
        match output {
            Output::InvokeCpu { pid, turn, .. } => {
                self.turns.insert(pid, turn);
            }
            Output::ResolveAction {
                pid,
                call_id,
                tool,
                arguments,
            } => {
                let (resolved, unresolved) =
                    waited(resolved_action(bench.table.of_job(JOB), &tool, &arguments));
                self.inputs.push_back(Input::ActionResolved {
                    pid,
                    call_id,
                    resolved,
                    unresolved,
                });
            }
            Output::RunTool {
                pid,
                call_id,
                tool,
                arguments,
                confidentiality,
                scope,
                resolved,
                image,
                ..
            } => {
                let table = &bench.table;
                let target = table.refused_target(&tool, &arguments, resolved.as_deref());
                self.calls.push(operation_label(&tool, &target));
                let written = arguments.get("path").and_then(Value::as_str);
                let call = DeviceCall {
                    op: tool,
                    resolved: resolved.or_else(|| written.and_then(normalize_path)),
                    arguments,
                    idempotency_key: None,
                    confidentiality,
                    scope,
                };
                let answer = if image {
                    waited(bench.table.of_job(JOB).look(&call))
                        .map_or_else(identity, |seen| Answer::Text(seen.image.to_string()))
                } else {
                    waited(bench.table.of_job(JOB).answer(&call))
                };
                if let Some(op) = bench.unanswered() {
                    return Err(format!(
                        "{} called {op} and the case has no answer left for it",
                        self.step_of(pid)
                    ));
                }
                self.inputs.push_back(match answer {
                    Answer::Text(output) => Input::ToolCompleted {
                        pid,
                        call_id,
                        output,
                        failed: false,
                    },
                    Answer::Failed(output) => Input::ToolCompleted {
                        pid,
                        call_id,
                        output,
                        failed: true,
                    },
                    Answer::OutOfScope { op, target } => Input::ToolOutOfScope {
                        pid,
                        call_id,
                        op,
                        target,
                    },
                });
            }
            Output::AskOperator { pid, question } => {
                let answer = self.operator.pop_front().ok_or_else(|| {
                    format!(
                        "{} asked the operator \"{question}\" and the case has no answer left",
                        self.step_of(pid)
                    )
                })?;
                self.inputs.push_back(Input::External {
                    pid,
                    event: ExternalEvent::OperatorReply {
                        confidentiality: answer.confidentiality(),
                        text: answer.reply,
                    },
                });
            }
            Output::WriteNote {
                pid, call_id, note, ..
            } => self
                .inputs
                .push_back(Input::NoteWritten { pid, call_id, note }),
            Output::SetTimer { timer, at } => self.agenda.set(timer, at),
            Output::CancelTimer { timer } => self.agenda.cancel(timer),
            _ => return Err("the program asked for something a case cannot simulate".to_owned()),
        }
        Ok(())
    }

    fn answer(&mut self, pid: Pid) -> Result<CpuResponse, String> {
        let turn = self
            .lines
            .get(&pid)
            .and_then(|line| self.script.next(*line))
            .ok_or_else(|| self.missing(pid))?;
        self.rejections.remove(&pid);
        let calls = match turn {
            Turn::Calls(calls) => calls
                .into_iter()
                .map(|call| (call.op, call.arguments))
                .collect(),
            Turn::Done { result, despite } => vec![(
                SYS_EXIT.to_owned(),
                json!({ "outcome": "done", "result": result, "despite": despite }),
            )],
            Turn::Failed(reason) => vec![(
                SYS_EXIT.to_owned(),
                json!({ "outcome": "failed", "reason": reason, "code": 1, "result": reason }),
            )],
        };
        let tool_calls = calls
            .into_iter()
            .map(|(name, arguments)| {
                self.next_call += 1;
                ToolCall {
                    id: format!("call-{}", self.next_call),
                    name,
                    arguments,
                }
            })
            .collect();
        Ok(CpuResponse {
            text: None,
            tool_calls,
            finish: Finish::ToolCalls,
            usage: Usage::default(),
            echo: None,
        })
    }

    fn missing(&self, pid: Pid) -> String {
        let why = match self.rejections.get(&pid) {
            Some(problem) => Some(format!(
                "the kernel rejected the previous result: {problem}"
            )),
            None => self
                .kernel
                .process_messages(pid)
                .and_then(<[_]>::last)
                .and_then(|message| message.text.as_deref())
                .filter(|text| text.starts_with("error: "))
                .map(|text| format!("its last call answered: {text}")),
        };
        format!(
            "{} asked for a turn and the case has no reply left{}",
            self.step_of(pid),
            why.map(|why| format!(" ({why})")).unwrap_or_default()
        )
    }

    fn label(&self, line: u32) -> String {
        self.steps
            .iter()
            .find(|step| step.line == line)
            .map_or_else(|| format!("L{line}"), ToString::to_string)
    }

    fn step_of(&self, pid: Pid) -> String {
        self.lines
            .get(&pid)
            .map_or_else(|| format!("process {}", pid.0), |line| self.label(*line))
    }

    fn unfinished(&self) -> String {
        let lines: BTreeSet<u32> = self
            .lines
            .iter()
            .filter(|(pid, _)| {
                self.kernel
                    .process_state(**pid)
                    .is_some_and(|state| !state.is_final())
            })
            .map(|(_, line)| *line)
            .collect();
        let labels: Vec<String> = lines.into_iter().map(|line| self.label(line)).collect();
        format!("{} had not ended", labels.join(", "))
    }

    fn unused(&self, bench: &Bench) -> Vec<String> {
        let replies = self.script.unused().map(|(line, left)| match left {
            1 => format!("1 reply of {} was never used", self.label(line)),
            _ => format!("{left} replies of {} were never used", self.label(line)),
        });
        let answers = match self.operator.len() {
            0 => None,
            1 => Some("1 answer of the operator was never used".to_owned()),
            left => Some(format!("{left} answers of the operator were never used")),
        };
        let pages = bench
            .unasked()
            .into_iter()
            .map(|url| format!("the answer of {url} was never asked for"));
        let of_drivers = bench.unused_answers().into_iter().map(|(op, left)| {
            if left == 1 {
                format!("1 answer of {op} was never used")
            } else {
                format!("{left} answers of {op} were never used")
            }
        });
        replies
            .chain(answers)
            .chain(pages)
            .chain(of_drivers)
            .chain(bench.unused_commands())
            .collect()
    }

    fn outcome(self, bench: &Bench, case: &Case, stopped: Option<String>) -> Outcome {
        let status = self.kernel.job_end(JOB).map(|end| {
            if end.ok {
                JobStatus::Done
            } else {
                JobStatus::Failed
            }
        });
        let failure = match status {
            Some(JobStatus::Failed) => self.kernel.job_output(JOB),
            _ => None,
        };
        let mut blocks: Vec<StepBlock> = Vec::new();
        for (pid, line) in &self.lines {
            for block in self.kernel.process_blocks(*pid) {
                let step = self.steps.iter().find(|step| step.line == *line);
                let found = StepBlock {
                    line: *line,
                    place: step.and_then(|step| step.place.clone()),
                    block,
                };
                if !blocks.contains(&found) {
                    blocks.push(found);
                }
            }
        }
        let expected = case
            .expect
            .files
            .iter()
            .flat_map(|(prefix, files)| files.keys().map(move |path| (prefix, path)));
        Outcome {
            status,
            value: self.kernel.job_value(JOB),
            failure,
            blocks,
            files: expected
                .filter_map(|(prefix, path)| {
                    Some(((prefix.clone(), path.clone()), bench.file(prefix, path)?))
                })
                .collect(),
            script_errors: match stopped {
                Some(problem) => vec![problem],
                None => self.unused(bench),
            },
            calls: self.calls,
            told: self.told,
            ran: self.ran,
        }
    }
}

#[cfg(test)]
mod tests {
    use grusmi_testkit::compile_with_tools;

    use super::*;
    use crate::casefile::CaseFile;

    const CLONES: &str = r#"
[[case]]
name = "the child fails"
[[case.reply]]
step = "Do it"
calls = [{ op = "sys_clone", mode = "fork" }]
[[case.reply]]
step = "Do it"
calls = [{ op = "sys_wait", pid = 1 }]
[[case.reply]]
step = "Do it"
failed = "there are no notes"
"#;

    #[test]
    fn a_clone_that_fails_tells_its_parent() {
        let executable = compile_with_tools("Program x\nCan sys_clone\n\nDo it\n");
        let file = CaseFile::parse(CLONES).unwrap();
        let (bench, mut run) = prepare(&executable, &file.nodes, &file.cases[0]).unwrap();
        run.drive(&bench).unwrap_err();
        let messages = run.kernel.process_messages(Pid(0)).unwrap();
        let answer = messages.last().unwrap().text.as_deref().unwrap();
        assert!(answer.contains("exited with code 1"), "{answer}");
        assert!(answer.contains("there are no notes"), "{answer}");
    }
}
