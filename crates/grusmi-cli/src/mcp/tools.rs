use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use grusmi_abi::control::{
    Call, Installed, JobEvent, JobSummary, Launched, PlacedEvent, ProgramRow, ProgramState,
    PsResult,
};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::registry::RequestKind;
use grusmi_abi::{JobId, LineTable, LogLine};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::time::{Instant, timeout_at};

use super::Allowed;
use crate::brief::LANGUAGE;
use crate::client::{Attached, Client};
use crate::context::{Environment, discover, reach};
use crate::error::{ErrorCode, Failure};
use crate::inbox::{Answer, call_for, command_for, told, waiting, what};
use crate::job::code_of;
use crate::program::{both_views, checked_view};
use crate::story::{blocked_steps, story, story_lines};
use crate::{decode, request};

const DEFAULT_WAIT: u64 = 45;
const LONGEST_WAIT: u64 = 600;
const MOST_LINES: usize = 400;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Effect {
    Reads,
    Adds,
    Destroys,
}

fn tool(name: &str, title: &str, effect: Effect, description: &str, inputs: Value) -> Value {
    let required: Vec<&String> = inputs
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, input)| input.get("default").is_none())
        .map(|(name, _)| name)
        .collect();
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": inputs,
            "required": required,
            "additionalProperties": false,
        },
        "annotations": {
            "readOnlyHint": effect == Effect::Reads,
            "destructiveHint": effect == Effect::Destroys,
            "openWorldHint": false,
        },
    })
}

fn wait_input() -> Value {
    json!({
        "type": "integer", "minimum": 0, "maximum": LONGEST_WAIT, "default": DEFAULT_WAIT,
        "description": "Seconds to wait for the result before answering that it still runs",
    })
}

fn text_input(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn job_input() -> Value {
    json!({ "type": "integer", "minimum": 1, "description": "Job number" })
}

fn optional(mut input: Value) -> Value {
    input["type"] = json!([input["type"], "null"]);
    input["default"] = Value::Null;
    input
}

pub(super) fn tool_list(allowed: &BTreeSet<Allowed>) -> Vec<Value> {
    let source = || {
        json!({
            "source": text_input("Whole text of the program, not a path"),
            "parts": {
                "type": ["object", "null"],
                "default": null,
                "additionalProperties": { "type": "string" },
                "description": "Text of each part the program uses, by its name: classify for `using ./classify`, and ana/polite-reply for `using ana/polite-reply`",
            },
        })
    };
    let mut tools = vec![
        tool(
            "list_programs",
            "List programs",
            Effect::Reads,
            "List the installed programs with their goal, the inputs they need, what they may do and whether they are approved.",
            json!({}),
        ),
        tool(
            "show_program",
            "Show a program",
            Effect::Reads,
            "Show one program in full: its permissions with their lines, what data leaves and to where, and any version waiting for approval.",
            json!({ "name": text_input("Program name") }),
        ),
        tool(
            "run_program",
            "Run a program",
            Effect::Destroys,
            "Run an installed and approved program and wait for its result. If it takes longer it answers with the job number: use job_result with it, do not run it again.",
            json!({
                "name": text_input("Program name"),
                "inputs": {
                    "type": "object", "default": {},
                    "description": "Value of each input of the program, by name",
                },
                "request_id": optional(text_input(
                    "Your own id for this run: repeating it gives the same job instead of a new one",
                )),
                "wait_seconds": wait_input(),
            }),
        ),
        tool(
            "job_result",
            "Get the result of a job",
            Effect::Reads,
            "Wait for a job and give its result, what was blocked, why it failed, or what it is waiting for. Cancelling this call does not stop the job.",
            json!({ "job": job_input(), "wait_seconds": wait_input() }),
        ),
        tool(
            "job_trace",
            "Tell what a job did",
            Effect::Reads,
            "Tell what a job did, line by line, with each action of its agents: done, refused by its driver or blocked. Use it when a job fails.",
            json!({ "job": job_input() }),
        ),
        tool(
            "list_jobs",
            "List jobs",
            Effect::Reads,
            "List the recent jobs with their state, their age and what they wait for.",
            json!({}),
        ),
        tool(
            "stop_job",
            "Stop a job",
            Effect::Destroys,
            "Stop a running job at once. What it already did is not undone.",
            json!({ "job": job_input() }),
        ),
        tool(
            "list_waiting",
            "List what waits for a person",
            Effect::Reads,
            "List the questions, actions and installs that wait for a person, with the command that answers each one.",
            json!({}),
        ),
        tool(
            "language_guide",
            "Read the language guide",
            Effect::Reads,
            "Read how to write a program: its lines, types, permissions, agents and loops. Read it before writing or changing one.",
            json!({}),
        ),
        tool(
            "check_program",
            "Check a program",
            Effect::Reads,
            "Compile a program and show what it would be allowed to do, what data leaves, which steps use a model and which of them name a place without visiting it. It installs nothing.",
            source(),
        ),
        tool(
            "install_program",
            "Install a program",
            Effect::Adds,
            "Install a program or a new version of one. It cannot run until its digest is approved; the answer has the command for the person who approves it.",
            source(),
        ),
    ];
    if !allowed.is_empty() {
        tools.push(tool(
            "answer_waiting",
            "Answer what waits",
            Effect::Destroys,
            &format!(
                "Answer one entry of list_waiting in the name of the person, who allowed this server to {}. Read the whole entry first: a program is approved only with the digest you reviewed.",
                granted(allowed)
            ),
            json!({
                "id": text_input("Entry to answer, as list_waiting gives it"),
                "text": optional(text_input("Reply to a question")),
                "public": {
                    "type": "boolean", "default": false,
                    "description": "The reply is not confidential, so the program may send it out",
                },
                "approve": optional(json!({
                    "type": "boolean",
                    "description": "Approve or deny an action or a program",
                })),
                "digest": optional(text_input("Digest of the program you approve")),
            }),
        ));
    }
    tools
}

fn granted(allowed: &BTreeSet<Allowed>) -> String {
    let names: Vec<&str> = allowed
        .iter()
        .map(|allowed| match allowed {
            Allowed::ApprovePrograms => "approve programs",
            Allowed::ApproveActions => "approve actions",
            Allowed::AnswerQuestions => "answer questions",
        })
        .collect();
    names.join(", ")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Nothing {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    source: String,
    #[serde(default)]
    parts: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OfJob {
    job: JobId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Waited {
    job: JobId,
    #[serde(default = "default_wait")]
    wait_seconds: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Run {
    name: String,
    #[serde(default)]
    inputs: BTreeMap<String, Value>,
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default = "default_wait")]
    wait_seconds: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answered {
    id: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    public: bool,
    #[serde(default)]
    approve: Option<bool>,
    #[serde(default)]
    digest: Option<String>,
}

fn default_wait() -> u64 {
    DEFAULT_WAIT
}

fn read<T: DeserializeOwned>(arguments: Value) -> Result<T, Failure> {
    serde_json::from_value(arguments)
        .map_err(|error| Failure::usage(format!("wrong arguments: {error}")))
}

fn as_input(value: Value) -> String {
    match value {
        Value::String(text) => text,
        Value::Bool(true) => "yes".to_owned(),
        Value::Bool(false) => "no".to_owned(),
        other => other.to_string(),
    }
}

fn summary_of(row: &ProgramRow) -> Value {
    json!({
        "name": row.name,
        "state": row.state,
        "goal": row.goal,
        "inputs": row.inputs,
        "can": row.can,
        "problem": row.problem,
    })
}

fn shown_to_a_person(id: &str) -> String {
    format!("grusmi inbox answer {id}")
}

fn done_by_a_person(item: &InboxItem) -> String {
    match item {
        InboxItem::Session { .. } => command_for(item),
        item => shown_to_a_person(item.id()),
    }
}

fn entry(item: &InboxItem) -> Value {
    json!({
        "id": item.id(),
        "what": what(item),
        "entry": told(item),
        "answer_with": done_by_a_person(item),
    })
}

fn is_of_job(item: &InboxItem, wanted: JobId) -> bool {
    match item {
        InboxItem::Question { job, .. } | InboxItem::Approval { job, .. } => *job == wanted,
        InboxItem::Install { .. } | InboxItem::Session { .. } => false,
    }
}

fn finished(summary: &JobSummary, trace: &[LogLine]) -> Value {
    let table = LineTable::of_job(trace, summary.job);
    let text = summary.output.as_deref();
    let typed = summary.value.as_ref();
    let typed = typed.filter(|value| value.as_str().is_none_or(|value| Some(value) != text));
    json!({
        "job": summary.job,
        "state": summary.status,
        "output": summary.output,
        "value": typed,
        "failure": summary.failure,
        "code": code_of(summary),
        "denied": summary.denied,
        "blocked": blocked_steps(&story(trace, summary.job), &table),
        "dir": summary.dir,
    })
}

fn permission_for(item: &InboxItem) -> Option<Allowed> {
    match item {
        InboxItem::Question { .. } => Some(Allowed::AnswerQuestions),
        InboxItem::Approval { .. } => Some(Allowed::ApproveActions),
        InboxItem::Install {
            request: RequestKind::Program,
            ..
        } => Some(Allowed::ApprovePrograms),
        InboxItem::Install { .. } | InboxItem::Session { .. } => None,
    }
}

fn answer_to(item: &InboxItem, given: Answered) -> Result<Answer, Failure> {
    match (item, given) {
        (InboxItem::Session { .. }, _) => {
            Err(Failure::usage("only a person signs in, in a terminal"))
        }
        (
            InboxItem::Question { .. },
            Answered {
                text: Some(text),
                public,
                approve: None,
                digest: None,
                ..
            },
        ) => Ok(Answer::Text { text, public }),
        (InboxItem::Question { .. }, _) => {
            Err(Failure::usage("a question is answered with text alone"))
        }
        (
            _,
            Answered {
                text: None,
                approve: Some(false),
                ..
            },
        ) => Ok(Answer::Deny),
        (
            InboxItem::Approval { .. },
            Answered {
                text: None,
                approve: Some(true),
                digest: None,
                ..
            },
        ) => Ok(Answer::Approve(None)),
        (InboxItem::Approval { .. }, _) => {
            Err(Failure::usage("an action is answered with approve alone"))
        }
        (
            InboxItem::Install { .. },
            Answered {
                text: None,
                approve: Some(true),
                digest: Some(digest),
                ..
            },
        ) => Ok(Answer::Approve(Some(digest))),
        (InboxItem::Install { .. }, _) => Err(Failure::usage(
            "a program is approved with approve and the digest you reviewed",
        )),
    }
}

pub(super) struct Tools {
    environment: Environment,
    allowed: BTreeSet<Allowed>,
}

impl Tools {
    pub(super) fn new(environment: Environment, allowed: BTreeSet<Allowed>) -> Tools {
        Tools {
            environment,
            allowed,
        }
    }

    pub(super) async fn call(&self, name: &str, arguments: Value) -> Result<String, Failure> {
        let value = match name {
            "language_guide" => {
                read::<Nothing>(arguments)?;
                return Ok(LANGUAGE.to_owned());
            }
            "job_trace" => return self.trace(read::<OfJob>(arguments)?.job).await,
            "list_programs" => {
                read::<Nothing>(arguments)?;
                let rows = self.programs().await?;
                json!({ "programs": rows.iter().map(summary_of).collect::<Vec<_>>() })
            }
            "show_program" => self.show(&read::<Named>(arguments)?.name).await?,
            "run_program" => self.run(read(arguments)?).await?,
            "job_result" => {
                let Waited { job, wait_seconds } = read(arguments)?;
                self.settle(job, wait_seconds).await?
            }
            "list_jobs" => {
                read::<Nothing>(arguments)?;
                let found: PsResult = decode(self.ask(Call::Ps).await?)?;
                json!({ "jobs": found.jobs })
            }
            "stop_job" => {
                let job = read::<OfJob>(arguments)?.job;
                self.ask(Call::Kill { job }).await?;
                json!({ "stopped": job })
            }
            "list_waiting" => {
                read::<Nothing>(arguments)?;
                let items = waiting(&mut self.client().await?).await?;
                json!({ "waiting": items.iter().map(entry).collect::<Vec<_>>() })
            }
            "check_program" => {
                let Source { source, parts } = read(arguments)?;
                let parts = parts.unwrap_or_default();
                let call = Call::ProgramCheck { source, parts };
                let checked = decode(self.ask(call).await?)?;
                checked_view(&checked)
            }
            "install_program" => self.install(read(arguments)?).await?,
            "answer_waiting" => self.answer(read(arguments)?).await?,
            _ => return Err(Failure::usage(format!("unknown tool: {name}"))),
        };
        Ok(value.to_string())
    }

    async fn client(&self) -> Result<Client, Failure> {
        let socket = discover(None, &self.environment, reach)?;
        Ok(Client::connect(&socket).await?)
    }

    async fn ask(&self, call: Call) -> Result<Value, Failure> {
        request(&mut self.client().await?, call).await
    }

    async fn programs(&self) -> Result<Vec<ProgramRow>, Failure> {
        decode(self.ask(Call::Programs).await?)
    }

    async fn show(&self, name: &str) -> Result<Value, Failure> {
        let rows = self.programs().await?;
        let find = |pending: bool| {
            rows.iter()
                .find(|row| row.name == name && (row.state == ProgramState::Pending) == pending)
        };
        match (find(false), find(true)) {
            (None, None) => Err(Failure::new(
                ErrorCode::NotFound,
                format!("program `{name}` is not installed"),
            )),
            (program, pending) => Ok(both_views(program, pending)),
        }
    }

    async fn run(&self, run: Run) -> Result<Value, Failure> {
        let inputs = run.inputs.into_iter();
        let call = Call::RunProgram {
            name: run.name,
            digest: None,
            arguments: inputs
                .map(|(name, value)| (name, as_input(value)))
                .collect(),
            confidential: Vec::new(),
            request_id: run.request_id,
        };
        let launched: Launched = decode(self.ask(call).await?)?;
        self.settle(launched.job, run.wait_seconds).await
    }

    async fn settle(&self, job: JobId, seconds: u64) -> Result<Value, Failure> {
        let deadline = Instant::now() + Duration::from_secs(seconds.min(LONGEST_WAIT));
        let mut client = self.client().await?;
        let id = client.start_attach(job).await?;
        let mut asked = self.asked_by(job).await?;
        while asked.is_empty() {
            match timeout_at(deadline, client.next_attached(id)).await {
                Ok(next) => match next? {
                    Attached::Done(value) => {
                        let trace: Vec<LogLine> = decode(self.ask(Call::Trace { job }).await?)?;
                        return Ok(finished(&decode(value)?, &trace));
                    }
                    Attached::Event(PlacedEvent {
                        event: JobEvent::Question { .. } | JobEvent::Approval { .. },
                        ..
                    }) => {
                        asked = self.asked_by(job).await?;
                    }
                    Attached::Event(_) => {}
                },
                Err(_) => {
                    asked = self.asked_by(job).await?;
                    break;
                }
            }
        }
        let state = if asked.is_empty() {
            "running"
        } else {
            "waiting for a person"
        };
        Ok(json!({ "job": job, "state": state, "waiting": asked }))
    }

    async fn asked_by(&self, job: JobId) -> Result<Vec<Value>, Failure> {
        let items = waiting(&mut self.client().await?).await?;
        let of_job = items.iter().filter(|item| is_of_job(item, job));
        Ok(of_job.map(entry).collect())
    }

    async fn trace(&self, job: JobId) -> Result<String, Failure> {
        let lines: Vec<LogLine> = decode(self.ask(Call::Trace { job }).await?)?;
        let told = story_lines(&story(&lines, job), &LineTable::of_job(&lines, job));
        let left = told.len().saturating_sub(MOST_LINES);
        if left == 0 {
            return Ok(told.join("\n"));
        }
        let last = told[left..].join("\n");
        Ok(format!(
            "({left} earlier lines left out; all of them: grusmi job trace {})\n{last}",
            job.0
        ))
    }

    async fn install(&self, given: Source) -> Result<Value, Failure> {
        let call = Call::ProgramInstall {
            source: given.source,
            parts: given.parts.unwrap_or_default(),
            approve: None,
        };
        let installed: Installed = decode(self.ask(call).await?)?;
        let mut view = checked_view(&installed);
        view["dry_run"] = json!(false);
        if let (ProgramState::Pending, Some(id)) = (installed.state, &installed.request) {
            view["id"] = json!(id);
            view["answer_with"] = json!(shown_to_a_person(id));
        }
        Ok(view)
    }

    async fn answer(&self, given: Answered) -> Result<Value, Failure> {
        let mut client = self.client().await?;
        let items = waiting(&mut client).await?;
        let item = items
            .iter()
            .find(|item| item.id() == given.id)
            .ok_or_else(|| {
                Failure::new(
                    ErrorCode::NotFound,
                    format!("`{}` does not wait for an answer", given.id),
                )
            })?;
        if !permission_for(item).is_some_and(|needed| self.allowed.contains(&needed)) {
            return Err(Failure::new(
                ErrorCode::PendingApproval,
                format!("`{}` has to be answered by a person", given.id),
            )
            .with_hint(format!("they can answer with: {}", done_by_a_person(item))));
        }
        let answer = answer_to(item, given)?;
        request(&mut client, call_for(item, &answer)).await?;
        Ok(json!({ "answered": item.id() }))
    }
}
