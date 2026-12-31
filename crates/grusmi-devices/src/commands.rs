use std::collections::BTreeMap;
use std::future;
use std::num::NonZeroUsize;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use grusmi_abi::JobId;
use grusmi_abi::command::{
    Command, CommandOn, CommandResult, FREE_TEXT, RUN_NODE, command_of, command_op,
};
use grusmi_abi::device::{DriverClass, Manifest};
use grusmi_abi::exe::Scope;
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError};
use grusmi_sandbox::{BoxError, BoxOutcome, BoxSpec, Boxes, Ending, Held, Keep, Kept, Mount};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::time::timeout;

use crate::files::blocking;
use crate::gauge::Gauge;
use crate::job_copies::{Copies, JobCopies};
use crate::table::{SCOPE_FLAG, SOURCE_LIMIT, whole_text};
use crate::workplace::WORK;

pub const RUN_DRIVER: &str = RUN_NODE;

const ERRORS_KEPT: usize = 8 * 1024;
const CHECK_KEPT: usize = 64 * 1024;
const LONGEST_FREE_TEXT: usize = 100 * 1024;
const CODE_OF_A_SIGNAL: i32 = 128;
const KILL: i32 = 9;
const LAST_SIGNAL: i32 = 64;
const CUT: &str = "[cut: only the last 64 KiB are here]\n";

pub trait Runner: Send + Sync {
    fn place(&self) -> BoxFuture<'_, Result<Held, BoxError>> {
        Box::pin(async { Ok(Box::new(()) as Held) })
    }

    fn run<'a>(
        &'a self,
        spec: &'a BoxSpec,
        input: &'a [u8],
        held: Held,
    ) -> BoxFuture<'a, Result<BoxOutcome, BoxError>>;

    fn has_image<'a>(&'a self, image: &'a str) -> BoxFuture<'a, Result<bool, BoxError>>;
}

pub struct NoBoxes;

fn no_boxes<T: Send + 'static>() -> BoxFuture<'static, Result<T, BoxError>> {
    Box::pin(async { Err(BoxError("this kernel has no boxes".to_owned())) })
}

impl Runner for NoBoxes {
    fn place(&self) -> BoxFuture<'_, Result<Held, BoxError>> {
        no_boxes()
    }

    fn run<'a>(
        &'a self,
        _: &'a BoxSpec,
        _: &'a [u8],
        _: Held,
    ) -> BoxFuture<'a, Result<BoxOutcome, BoxError>> {
        no_boxes()
    }

    fn has_image<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<bool, BoxError>> {
        no_boxes()
    }
}

pub struct BoxRoom {
    boxes: Boxes,
    places: Arc<Semaphore>,
    closed: OnceLock<String>,
}

impl BoxRoom {
    pub fn new(boxes: Boxes, at_once: NonZeroUsize) -> BoxRoom {
        BoxRoom {
            boxes,
            places: Arc::new(Semaphore::new(at_once.get().min(Semaphore::MAX_PERMITS))),
            closed: OnceLock::new(),
        }
    }

    pub fn boxes(&self) -> &Boxes {
        &self.boxes
    }

    pub fn close(&self, reason: &str) {
        let _ = self.closed.set(reason.to_owned());
    }

    pub fn closed(&self) -> Option<&str> {
        self.closed.get().map(String::as_str)
    }

    pub async fn try_out(
        &self,
        image: &str,
        wait: Duration,
        time: Duration,
    ) -> Option<Result<(), BoxError>> {
        let _place = timeout(wait, self.places.acquire()).await.ok()?;
        Some(self.boxes.try_out(image, time).await)
    }
}

impl Runner for BoxRoom {
    fn place(&self) -> BoxFuture<'_, Result<Held, BoxError>> {
        Box::pin(async {
            if let Some(reason) = self.closed() {
                return Err(BoxError(reason.to_owned()));
            }
            let place = Arc::clone(&self.places).acquire_owned().await;
            place
                .map(|place| Box::new(place) as Held)
                .map_err(|error| BoxError(error.to_string()))
        })
    }

    fn run<'a>(
        &'a self,
        spec: &'a BoxSpec,
        input: &'a [u8],
        held: Held,
    ) -> BoxFuture<'a, Result<BoxOutcome, BoxError>> {
        Box::pin(self.boxes.run_holding(spec, input, held))
    }

    fn has_image<'a>(&'a self, image: &'a str) -> BoxFuture<'a, Result<bool, BoxError>> {
        Box::pin(self.boxes.has_image(image))
    }
}

pub fn commands_manifest(commands: &BTreeMap<String, Command>) -> Manifest {
    let on_a_copy = commands.values().any(|command| !command.on.is_data());
    Manifest {
        driver: RUN_DRIVER.to_owned(),
        version: 1,
        class: DriverClass::Device,
        abi: vec![1],
        flags: on_a_copy
            .then(|| SCOPE_FLAG.to_owned())
            .into_iter()
            .collect(),
        ops: commands
            .iter()
            .map(|(name, command)| command_op(name, command))
            .collect(),
    }
}

fn box_spec(command: &Command) -> BoxSpec {
    let (stdout, stderr) = match command.result {
        CommandResult::Output => (Keep::Whole(SOURCE_LIMIT), Keep::Last(ERRORS_KEPT)),
        CommandResult::Check => (Keep::Last(CHECK_KEPT), Keep::Last(CHECK_KEPT)),
    };
    BoxSpec {
        image: command.image.clone(),
        command: command.run.clone(),
        memory_mb: command.memory_mb,
        time: Duration::from_secs(command.seconds.get()),
        stdout,
        stderr,
        mounts: Vec::new(),
        workdir: None,
    }
}

fn permanent(reason: String) -> DriverError {
    DriverError::Permanent { reason }
}

fn end_of(bytes: &[u8], limit: usize, was_cut: bool) -> String {
    let start = bytes.len().saturating_sub(limit);
    let end = &bytes[start..];
    let is_inside_a_char = |byte: &u8| (0x80..0xc0).contains(byte);
    let half_a_char = if was_cut || start > 0 {
        end.iter().take_while(|byte| is_inside_a_char(byte)).count()
    } else {
        0
    };
    String::from_utf8_lossy(&end[half_a_char..]).into_owned()
}

fn killed(code: i32, command: &Command) -> Option<String> {
    let signal = code.checked_sub(CODE_OF_A_SIGNAL)?;
    match signal {
        KILL => Some(format!(
            "[killed by signal {KILL}: a command that goes over its {} MiB ends like this]",
            command.memory_mb
        )),
        1..=LAST_SIGNAL => Some(format!("[killed by signal {signal}]")),
        _ => None,
    }
}

fn with_errors(problem: String, errors: &Kept) -> DriverError {
    let text = end_of(&errors.bytes, ERRORS_KEPT, errors.cut);
    let text = text.trim();
    let is_cut = errors.cut || errors.bytes.len() > ERRORS_KEPT;
    permanent(match (text, is_cut) {
        ("", _) => problem,
        (text, false) => format!("{problem}: {text}"),
        (text, true) => format!("{problem}, and this is the end of its errors: {text}"),
    })
}

fn said(outcome: &BoxOutcome) -> String {
    let mut bytes = outcome.stdout.bytes.clone();
    if !bytes.is_empty() && !bytes.ends_with(b"\n") && !outcome.stderr.bytes.is_empty() {
        bytes.push(b'\n');
    }
    bytes.extend_from_slice(&outcome.stderr.bytes);
    if outcome.stderr.cut {
        return format!("{CUT}{}", end_of(&outcome.stderr.bytes, CHECK_KEPT, true));
    }
    let end = end_of(&bytes, CHECK_KEPT, outcome.stdout.cut);
    if outcome.stdout.cut || bytes.len() > CHECK_KEPT {
        return format!("{CUT}{end}");
    }
    end
}

fn result_of(name: &str, command: &Command, outcome: BoxOutcome) -> Result<String, DriverError> {
    let code = match outcome.ending {
        Ending::Exited(code) => code,
        Ending::TimedOut => {
            let problem = format!("`{name}` did not end in {} s", command.seconds);
            return Err(with_errors(problem, &outcome.stderr));
        }
        Ending::TooMuchOutput => {
            return Err(permanent(format!("`{name}` wrote more than 1 MiB")));
        }
    };
    if command.result == CommandResult::Check {
        let mut output = said(&outcome);
        if let Some(killed) = killed(code, command) {
            if !output.is_empty() && !output.ends_with('\n') {
                output.push('\n');
            }
            output.push_str(&killed);
        }
        return Ok(json!({ "passed": code == 0, "output": output }).to_string());
    }
    if code != 0 {
        let killed = killed(code, command).map(|killed| format!(" {killed}"));
        let problem = format!(
            "`{name}` ended with code {code}{}",
            killed.unwrap_or_default()
        );
        return Err(with_errors(problem, &outcome.stderr));
    }
    whole_text(outcome.stdout.bytes)
        .map_err(|problem| permanent(format!("the output of `{name}` {problem}")))
}

fn data<'a>(name: &str, command: &Command, arguments: &'a Value) -> Result<&'a str, DriverError> {
    if !command.on.is_data() {
        return Ok("");
    }
    let Some(hole) = command.hole() else {
        let given = arguments.as_object().and_then(|given| given.keys().next());
        return match given {
            Some(given) => Err(permanent(format!(
                "`{name}` takes no data and was given `{given}`: install the program again"
            ))),
            None => Ok(""),
        };
    };
    arguments
        .get(hole)
        .and_then(Value::as_str)
        .ok_or_else(|| permanent(format!("`{name}` needs the text `{hole}`")))
}

fn free_text(name: &str, arguments: &Value) -> Result<Vec<String>, DriverError> {
    let text = arguments
        .get(FREE_TEXT)
        .and_then(Value::as_str)
        .ok_or_else(|| permanent(format!("`{name}` needs the text `{FREE_TEXT}`")))?;
    if text.len() > LONGEST_FREE_TEXT {
        return Err(permanent(format!(
            "`{name}` takes {LONGEST_FREE_TEXT} bytes at most: write a file in the copy and run it"
        )));
    }
    if text.contains('\0') {
        return Err(permanent(format!("`{name}` cannot run a null character")));
    }
    Ok(["sh", "-c", text].map(str::to_owned).to_vec())
}

async fn overflow(gauge: Option<Gauge>) -> String {
    match gauge {
        Some(gauge) => gauge.overflow().await,
        None => future::pending().await,
    }
}

struct Ready {
    mounts: Vec<Mount>,
    gauge: Option<Gauge>,
    held: Held,
}

fn copy_of(call: &DeviceCall) -> Option<&str> {
    match call.scope.as_slice() {
        [Scope::Path(place)] => place.strip_suffix('/'),
        _ => None,
    }
}

#[derive(Clone)]
pub struct CommandDriver {
    commands: Arc<BTreeMap<String, Command>>,
    runner: Arc<dyn Runner>,
    copies: Option<Arc<Copies>>,
    job: Option<JobId>,
}

impl CommandDriver {
    pub fn new(commands: BTreeMap<String, Command>, runner: Arc<dyn Runner>) -> CommandDriver {
        CommandDriver {
            commands: Arc::new(commands),
            runner,
            copies: None,
            job: None,
        }
    }

    pub fn with_copies(self, copies: Arc<Copies>) -> CommandDriver {
        CommandDriver {
            copies: Some(copies),
            ..self
        }
    }

    async fn workplace(
        &self,
        name: &str,
        command: &Command,
        call: &DeviceCall,
    ) -> Result<Ready, DriverError> {
        let copies = self.copies.clone().zip(self.job);
        let Some((copy, (copies, job))) = copy_of(call).zip(copies) else {
            return Err(permanent(format!("`{name}` needs a copy of a folder")));
        };
        let copies = JobCopies::new(copies, job);
        let copy = copy.to_owned();
        let turn = if command.free {
            copies.turn_to_change(&copy).await
        } else {
            copies.turn_to_use(&copy).await
        };
        let place = self.place(name, command).await?;
        let (free, protected) = (command.free, command.protected.clone());
        let ready = blocking(move || {
            let mut workplace = if free {
                copies.to_change(&copy)
            } else {
                copies.to_check(&copy, &protected)
            }?;
            Ok(Ready {
                mounts: std::mem::take(&mut workplace.mounts),
                gauge: workplace.gauge.take(),
                held: Box::new((workplace, turn, place)),
            })
        });
        ready
            .await
            .map_err(|problem| permanent(format!("`{name}` could not run: {problem}")))
    }

    async fn place(&self, name: &str, command: &Command) -> Result<Held, DriverError> {
        match self.runner.place().await {
            Ok(place) => Ok(place),
            Err(error) => Err(self.unavailable(name, command, error).await),
        }
    }

    async fn run(&self, call: &DeviceCall) -> Result<String, DriverError> {
        let known = command_of(&call.op).and_then(|name| self.commands.get_key_value(name));
        let Some((name, command)) = known else {
            return Err(DriverError::UnknownOperation {
                op: call.op.clone(),
            });
        };
        let input = data(name, command, &call.arguments)?;
        let mut spec = box_spec(command);
        if command.free {
            spec.command = free_text(name, &call.arguments)?;
        }
        let (gauge, held) = match command.on {
            CommandOn::Data => (None, self.place(name, command).await?),
            CommandOn::Copy => {
                let ready = self.workplace(name, command, call).await?;
                spec.mounts = ready.mounts;
                spec.workdir = Some(WORK.to_owned());
                (ready.gauge, ready.held)
            }
        };
        let running = self.runner.run(&spec, input.as_bytes(), held);
        let ended = tokio::select! {
            biased;
            ended = running => ended,
            problem = overflow(gauge) => {
                return Err(permanent(format!("`{name}` was stopped: {problem}")));
            }
        };
        match ended {
            Ok(outcome) => result_of(name, command, outcome),
            Err(error) => Err(self.unavailable(name, command, error).await),
        }
    }

    async fn unavailable(&self, name: &str, command: &Command, error: BoxError) -> DriverError {
        permanent(match self.runner.has_image(&command.image).await {
            Ok(false) => format!("`{name}` is not available: {}", missing_image(command)),
            _ => format!("`{name}` could not run: {error}"),
        })
    }
}

pub fn missing_image(command: &Command) -> String {
    format!("its image {} is not on this machine", command.short_image())
}

impl Driver for CommandDriver {
    fn describe(&self) -> Manifest {
        commands_manifest(&self.commands)
    }
}

impl DeviceDriver for CommandDriver {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(self.run(call))
    }

    fn for_job(&self, job: JobId) -> Option<Arc<dyn DeviceDriver>> {
        self.copies.as_ref()?;
        Some(Arc::new(CommandDriver {
            job: Some(job),
            ..self.clone()
        }))
    }
}
