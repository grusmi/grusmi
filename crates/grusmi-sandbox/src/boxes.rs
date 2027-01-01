use std::env;
use std::fmt;
use std::io;
use std::num::NonZeroU64;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use tokio::io::AsyncWriteExt;
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::oneshot;
use tokio::time;

use crate::cleaning::{Cleaner, Held, Live};
use crate::output::{Interrupted, Keep, Kept};

const PIDS: u32 = 128;
const CPUS: u32 = 1;
const TEMPORARY_KIB_PER_MEMORY_MIB: u64 = 512;
const OWNER_OF_WHAT_IS_MOUNTED: &str = "--user=0:0";
const TIME_WITHOUT_DAEMON: u64 = 10;
pub(crate) const CODES_OF_PODMAN: RangeInclusive<i32> = 125..=127;
const NO_SUCH_PROGRAM: i32 = 127;
const HARMLESS: &str = "true";
const TRIAL_MEMORY_MB: NonZeroU64 = NonZeroU64::new(64).unwrap();
const TRIAL_OUTPUT: usize = 4 * 1024;
const NEEDED_BY_PODMAN: [&str; 6] = [
    "DBUS_SESSION_BUS_ADDRESS",
    "HOME",
    "PATH",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Discarded,
    Kept,
    ReadOnly,
    Shared,
    SharedToRead,
}

impl Access {
    fn options(self) -> &'static str {
        match self {
            Access::Discarded => "O",
            Access::Kept => "Z",
            Access::ReadOnly => "ro,Z",
            Access::Shared => "z",
            Access::SharedToRead => "ro,z",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub source: PathBuf,
    pub target: String,
    pub access: Access,
    pub layer: Option<Layer>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layer {
    pub changes: PathBuf,
    pub scratch: PathBuf,
}

impl Layer {
    fn options(&self) -> Result<String, BoxError> {
        let [changes, scratch] = [&self.changes, &self.scratch].map(|path| {
            readable(path)
                .filter(|path| !path.contains([',', '\\']))
                .ok_or_else(|| {
                    BoxError(format!(
                        "`{}` cannot hold what a box changes: its path must be whole, in UTF-8 and without `:`, `,` or `\\`",
                        path.display()
                    ))
                })
        });
        Ok(format!(",upperdir={},workdir={}", changes?, scratch?))
    }
}

fn readable(path: &Path) -> Option<&str> {
    path.to_str()
        .filter(|path| path.starts_with('/') && !path.contains(':'))
}

impl Mount {
    fn argument(&self) -> Result<String, BoxError> {
        let source = readable(&self.source)
            .filter(|_| !self.target.contains(':'))
            .ok_or_else(|| {
                BoxError(format!(
                    "`{}` cannot be mounted: its path must be whole, in UTF-8 and without `:`",
                    self.source.display()
                ))
            })?;
        let options = self.access.options();
        let layer = self.layer.as_ref().map(Layer::options).transpose()?;
        let layer = layer.unwrap_or_default();
        Ok(format!(
            "--volume={source}:{}:{options}{layer}",
            self.target
        ))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxSpec {
    pub image: String,
    pub command: Vec<String>,
    pub memory_mb: NonZeroU64,
    pub time: Duration,
    pub stdout: Keep,
    pub stderr: Keep,
    pub mounts: Vec<Mount>,
    pub workdir: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Exited(i32),
    TimedOut,
    TooMuchOutput,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxOutcome {
    pub ending: Ending,
    pub stdout: Kept,
    pub stderr: Kept,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxError(pub String);

impl fmt::Display for BoxError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for BoxError {}

struct NotStarted {
    code: Option<i32>,
    error: BoxError,
}

impl From<BoxError> for NotStarted {
    fn from(error: BoxError) -> NotStarted {
        NotStarted { code: None, error }
    }
}

pub fn fingerprint(path: &Path) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:012x}", hash & 0xffff_ffff_ffff)
}

pub(crate) fn client(program: &str) -> Command {
    let mut command = Command::new(program);
    let needed = NEEDED_BY_PODMAN
        .into_iter()
        .filter_map(|name| Some((name, env::var_os(name)?)));
    command.env_clear().envs(needed).process_group(0);
    command
}

pub(crate) fn state_of(name: &str) -> [&str; 4] {
    ["container", "inspect", "--format={{.State.Status}}", name]
}

pub(crate) fn has_started(state: &Output) -> bool {
    let status = said(&state.stdout);
    state.status.success() && !["configured", "created", "initialized"].contains(&status.as_str())
}

fn spawn_error(program: &str, error: &io::Error) -> BoxError {
    if error.kind() == io::ErrorKind::NotFound {
        return BoxError(format!("`{program}` not found"));
    }
    BoxError(format!("cannot run `{program}`: {error}"))
}

pub(crate) fn said(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr).trim().to_owned()
}

fn longest(spec: &BoxSpec) -> Duration {
    let seconds = spec.time.as_secs().saturating_add(TIME_WITHOUT_DAEMON);
    Duration::from_secs(seconds)
}

async fn feed(mut stdin: ChildStdin, input: &[u8]) -> Result<(), Interrupted> {
    match stdin.write_all(input).await {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Err(Interrupted::Broken(error)),
        _ => Ok(()),
    }
}

pub(crate) struct Running {
    pub(crate) name: String,
    client: Option<Child>,
    live: Option<Live>,
}

impl Running {
    pub(crate) async fn wait(&mut self) -> io::Result<ExitStatus> {
        match &mut self.client {
            Some(client) => client.wait().await,
            None => Err(io::ErrorKind::NotFound.into()),
        }
    }

    pub(crate) async fn remove(mut self) {
        let (told, removed) = oneshot::channel();
        self.end(Some(told));
        let _ = removed.await;
    }

    fn end(&mut self, told: Option<oneshot::Sender<()>>) {
        if let Some((live, client)) = self.live.take().zip(self.client.take()) {
            live.end(client, self.name.clone(), told);
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.end(None);
    }
}

pub struct Boxes {
    program: String,
    kernel: String,
    session: u128,
    next: AtomicU64,
    cleaner: Cleaner,
}

impl Boxes {
    pub fn new(program: &str, kernel: &str) -> Boxes {
        Boxes {
            program: program.to_owned(),
            kernel: kernel.to_owned(),
            session: UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos(),
            next: AtomicU64::new(0),
            cleaner: Cleaner::new(program),
        }
    }

    pub async fn run(&self, spec: &BoxSpec, input: &[u8]) -> Result<BoxOutcome, BoxError> {
        self.run_holding(spec, input, Box::new(())).await
    }

    pub async fn run_holding(
        &self,
        spec: &BoxSpec,
        input: &[u8],
        held: Held,
    ) -> Result<BoxOutcome, BoxError> {
        let ended = self.attempt(spec, input, held).await;
        ended.map_err(|not_started| not_started.error)
    }

    pub async fn try_out(&self, image: &str, time: Duration) -> Result<(), BoxError> {
        let spec = BoxSpec {
            image: image.to_owned(),
            command: vec![HARMLESS.to_owned()],
            memory_mb: TRIAL_MEMORY_MB,
            time,
            stdout: Keep::Whole(TRIAL_OUTPUT),
            stderr: Keep::Last(TRIAL_OUTPUT),
            mounts: Vec::new(),
            workdir: None,
        };
        match self.attempt(&spec, b"", Box::new(())).await {
            Ok(outcome) => match outcome.ending {
                Ending::Exited(_) => Ok(()),
                Ending::TimedOut => Err(BoxError(format!(
                    "a box that should end at once did not end in {} s",
                    time.as_secs()
                ))),
                Ending::TooMuchOutput => Err(BoxError(
                    "a box that should say nothing wrote too much".to_owned(),
                )),
            },
            Err(not_started) if not_started.code == Some(NO_SUCH_PROGRAM) => Ok(()),
            Err(not_started) => Err(not_started.error),
        }
    }

    async fn attempt(
        &self,
        spec: &BoxSpec,
        input: &[u8],
        held: Held,
    ) -> Result<BoxOutcome, NotStarted> {
        if spec.command.is_empty() {
            return Err(BoxError("the command is empty".to_owned()).into());
        }
        let (mut running, stdin, stdout, stderr) = self.start(spec, held)?;
        let mut outcome = BoxOutcome {
            ending: Ending::TimedOut,
            stdout: Kept::default(),
            stderr: Kept::default(),
        };
        let work = async {
            tokio::try_join!(
                feed(stdin, input),
                outcome.stdout.fill(stdout, spec.stdout),
                outcome.stderr.fill(stderr, spec.stderr),
            )?;
            running.wait().await.map_err(Interrupted::Broken)
        };
        let ending = match time::timeout(spec.time, work).await {
            Err(_) => Ok(Ending::TimedOut),
            Ok(Err(Interrupted::TooMuchOutput)) => Ok(Ending::TooMuchOutput),
            Ok(Err(Interrupted::Broken(error))) => {
                Err(BoxError(format!("lost `{}`: {error}", self.program)).into())
            }
            Ok(Ok(status)) => match status.code() {
                None => Err(BoxError(format!("`{}` was killed", self.program)).into()),
                Some(code)
                    if CODES_OF_PODMAN.contains(&code) && !self.started(&running.name).await =>
                {
                    Err(NotStarted {
                        code: Some(code),
                        error: BoxError(format!(
                            "the box did not start: {}",
                            said(&outcome.stderr.bytes)
                        )),
                    })
                }
                Some(code) => Ok(Ending::Exited(code)),
            },
        };
        running.remove().await;
        ending.map(|ending| BoxOutcome { ending, ..outcome })
    }

    pub async fn settled(&self, limit: Duration) -> bool {
        time::timeout(limit, self.cleaner.idle()).await.is_ok()
    }

    pub async fn has_image(&self, image: &str) -> Result<bool, BoxError> {
        let output = self.ask(&["image", "exists", image]).await?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(BoxError(format!(
                "podman image exists failed: {}",
                said(&output.stderr)
            ))),
        }
    }

    pub async fn remove_leftovers(&self) -> Result<(), BoxError> {
        let filter = format!("--filter=label=grusmi.kernel={}", self.kernel);
        let output = self.ask(&["rm", "--force", "--time=0", &filter]).await?;
        if output.status.success() {
            return Ok(());
        }
        Err(BoxError(format!(
            "podman rm failed: {}",
            said(&output.stderr)
        )))
    }

    pub(crate) fn start(
        &self,
        spec: &BoxSpec,
        held: Held,
    ) -> Result<(Running, ChildStdin, ChildStdout, ChildStderr), BoxError> {
        let name = format!(
            "grusmi-{}-{:x}-{}",
            self.kernel,
            self.session,
            self.next.fetch_add(1, Ordering::Relaxed)
        );
        let mut client = client(&self.program)
            .args(self.arguments(&name, spec)?)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| spawn_error(&self.program, &error))?;
        let pipes = (
            client.stdin.take(),
            client.stdout.take(),
            client.stderr.take(),
        );
        let running = Running {
            name,
            client: Some(client),
            live: Some(self.cleaner.watch(longest(spec), held)),
        };
        let (Some(stdin), Some(stdout), Some(stderr)) = pipes else {
            return Err(BoxError(format!("lost the pipes of `{}`", self.program)));
        };
        Ok((running, stdin, stdout, stderr))
    }

    fn arguments(&self, name: &str, spec: &BoxSpec) -> Result<Vec<String>, BoxError> {
        let memory = spec.memory_mb.get();
        let temporary = memory.saturating_mul(TEMPORARY_KIB_PER_MEMORY_MIB);
        let seconds = longest(spec).as_secs();
        let mut arguments = vec![
            "run".to_owned(),
            "--interactive".to_owned(),
            format!("--name={name}"),
            format!("--label=grusmi.kernel={}", self.kernel),
            "--pull=never".to_owned(),
            "--network=none".to_owned(),
            "--no-hosts".to_owned(),
            "--cap-drop=all".to_owned(),
            "--security-opt=no-new-privileges".to_owned(),
            "--read-only".to_owned(),
            "--read-only-tmpfs=false".to_owned(),
            format!("--tmpfs=/tmp:rw,mode=1777,size={temporary}k"),
            "--image-volume=ignore".to_owned(),
            format!("--memory={memory}m"),
            format!("--memory-swap={memory}m"),
            format!("--pids-limit={PIDS}"),
            format!("--cpus={CPUS}"),
            format!("--timeout={seconds}"),
            "--env-host=false".to_owned(),
            "--http-proxy=false".to_owned(),
            "--sdnotify=ignore".to_owned(),
            "--log-driver=none".to_owned(),
            "--detach-keys=".to_owned(),
            "--entrypoint=".to_owned(),
        ];
        if !spec.mounts.is_empty() {
            arguments.push(OWNER_OF_WHAT_IS_MOUNTED.to_owned());
        }
        for mount in &spec.mounts {
            arguments.push(mount.argument()?);
        }
        if let Some(workdir) = &spec.workdir {
            arguments.push(format!("--workdir={workdir}"));
        }
        arguments.extend(["--".to_owned(), spec.image.clone()]);
        arguments.extend(spec.command.iter().cloned());
        Ok(arguments)
    }

    async fn started(&self, name: &str) -> bool {
        is_started(&self.program, name).await
    }

    async fn ask(&self, arguments: &[&str]) -> Result<Output, BoxError> {
        ask(&self.program, arguments).await
    }

    pub(crate) fn program(&self) -> &str {
        &self.program
    }
}

pub(crate) async fn is_started(program: &str, name: &str) -> bool {
    let output = ask(program, &state_of(name)).await;
    output.is_ok_and(|output| has_started(&output))
}

async fn ask(program: &str, arguments: &[&str]) -> Result<Output, BoxError> {
    client(program)
        .args(arguments)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| spawn_error(program, &error))
}
