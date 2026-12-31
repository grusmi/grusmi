use std::fs::{self, DirBuilder, File};
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream as Channel;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use grusmi_abi::{
    DRIVER_MEMORY, FenceKind, FileFence, HostReport, Isolation, LAUNCH_PROTOCOL, LaunchFailure,
    LaunchReply, LaunchSpec, Layer, ProbeResult,
};
use grusmi_launcher::exchange::{MESSAGE_LIMIT, parse_reply, send};
use grusmi_launcher::image::digest;
use grusmi_launcher::inside::{self, Attempt, Inside, Question, Sockets};
use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, ChildStderr, Command};
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::time::{Instant, timeout, timeout_at};

use crate::privacy::check_memory;

pub const LAUNCH_DEADLINE: Duration = Duration::from_secs(10);

const PROCESS_IS_EXITING: u32 = 0x4;
const HOST_FILE: &str = "/etc/passwd";
const PROGRAM: &str = "grusmi-launcher";

type Job = Box<dyn FnOnce() + Send>;

pub fn beside(executable: &Path) -> PathBuf {
    executable.with_file_name(PROGRAM)
}

pub struct LaunchRequest {
    pub name: String,
    pub binary: File,
    pub sha256: String,
    pub paths: Vec<PathBuf>,
    pub isolation: Isolation,
    pub egress: bool,
}

pub struct Launcher {
    program: PathBuf,
    empty: PathBuf,
    only: Option<FenceKind>,
    jobs: Result<mpsc::Sender<Job>, String>,
}

#[derive(Debug)]
pub struct DriverProcess {
    pub channel: UnixStream,
    pub egress: Option<UnixStream>,
    pub log: ChildStderr,
    pub fence: FileFence,
    pub memory: Result<(), String>,
    child: DriverChild,
    pid: u32,
}

#[derive(Debug)]
pub struct DriverChild(Child);

struct Prepared {
    command: Command,
    control: UnixStream,
    channel: UnixStream,
    egress: Option<UnixStream>,
}

fn protocol(reason: impl Into<String>) -> LaunchFailure {
    LaunchFailure {
        layer: Layer::Protocol,
        reason: reason.into(),
    }
}

fn asynchronous(socket: impl Into<OwnedFd>) -> io::Result<UnixStream> {
    let socket = Channel::from(socket.into());
    socket.set_nonblocking(true)?;
    UnixStream::from_std(socket)
}

fn describe(status: ExitStatus) -> String {
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("exited with code {code}"),
        (None, Some(signal)) => format!("killed by signal {signal}"),
        (None, None) => status.to_string(),
    }
}

async fn settle(control: &mut UnixStream) -> Result<FileFence, LaunchFailure> {
    let mut buffer = vec![0; MESSAGE_LIMIT];
    let mut ready = None;
    loop {
        let size = control
            .read(&mut buffer)
            .await
            .map_err(|error| protocol(format!("the launcher did not answer: {error}")))?;
        if size == 0 {
            return ready.ok_or_else(|| protocol("the launcher ended without an answer"));
        }
        match parse_reply(&buffer[..size])? {
            LaunchReply::Ready { fence } => ready = Some(fence),
            LaunchReply::Failed(failure) => return Err(failure),
        }
    }
}

fn is_exiting(pid: u32) -> bool {
    let flags = |stat: String| -> Option<u32> {
        let (_, fields) = stat.rsplit_once(')')?;
        fields.split_whitespace().nth(6)?.parse().ok()
    };
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(flags)
        .is_some_and(|flags| flags & PROCESS_IS_EXITING != 0)
}

async fn supervise(child: &mut Child) -> Result<(u32, ChildStderr), LaunchFailure> {
    let ended = |status: String| LaunchFailure {
        layer: Layer::Execution,
        reason: format!("the driver ended before it was supervised: {status}"),
    };
    let status = if child.id().is_some_and(is_exiting) {
        child.wait().await.map(Some)
    } else {
        child.try_wait()
    };
    match status {
        Ok(None) => child
            .id()
            .zip(child.stderr.take())
            .ok_or_else(|| protocol("the driver was already supervised")),
        Ok(Some(status)) => Err(ended(describe(status))),
        Err(error) => Err(ended(error.to_string())),
    }
}

async fn ask(channel: &mut UnixStream, question: &Question) -> io::Result<Inside> {
    let mut line = serde_json::to_vec(question)?;
    line.push(b'\n');
    channel.write_all(&line).await?;
    let mut answer = String::new();
    BufReader::new(channel).read_line(&mut answer).await?;
    Ok(serde_json::from_str(&answer)?)
}

fn judge(
    fence: FileFence,
    read: &[Attempt],
    sockets: &Sockets,
) -> Result<FileFence, LaunchFailure> {
    if read.is_empty() || read.iter().any(Result::is_ok) {
        return Err(LaunchFailure {
            layer: Layer::Filesystem,
            reason: "the fence was applied and the driver still reads files of the host".to_owned(),
        });
    }
    if [&sockets.inet, &sockets.inet6, &sockets.unix]
        .into_iter()
        .any(Result::is_ok)
    {
        return Err(LaunchFailure {
            layer: Layer::Syscalls,
            reason: "the filter was applied and the driver still creates sockets".to_owned(),
        });
    }
    Ok(fence)
}

impl Launcher {
    pub fn new(program: PathBuf, empty: PathBuf) -> Launcher {
        let (jobs, queue) = mpsc::channel::<Job>();
        let jobs = thread::Builder::new()
            .name(PROGRAM.to_owned())
            .spawn(move || queue.into_iter().for_each(|job| job()))
            .map(|_| jobs)
            .map_err(|error| error.to_string());
        Launcher {
            program,
            empty,
            only: None,
            jobs,
        }
    }

    pub fn with_only(self, kind: FenceKind) -> Launcher {
        Launcher {
            only: Some(kind),
            ..self
        }
    }

    pub async fn launch(&self, request: LaunchRequest) -> Result<DriverProcess, LaunchFailure> {
        self.launch_with(request, self.only).await
    }

    async fn launch_with(
        &self,
        request: LaunchRequest,
        only: Option<FenceKind>,
    ) -> Result<DriverProcess, LaunchFailure> {
        let Prepared {
            command,
            mut control,
            channel,
            egress,
        } = self
            .prepare(request, only)
            .map_err(|error| protocol(format!("cannot prepare the launch: {error}")))?;
        let deadline = Instant::now() + LAUNCH_DEADLINE;
        let late = || {
            protocol(format!(
                "the launcher did not answer in {} seconds",
                LAUNCH_DEADLINE.as_secs()
            ))
        };
        let mut child = timeout_at(deadline, self.spawn(command))
            .await
            .map_err(|_| late())??;
        let settling = async {
            let fence = settle(&mut control).await?;
            let (pid, log) = supervise(&mut child).await?;
            Ok((fence, pid, log))
        };
        let started = timeout_at(deadline, settling)
            .await
            .unwrap_or_else(|_| Err(late()));
        match started {
            Ok((fence, pid, log)) => Ok(DriverProcess {
                channel,
                egress,
                log,
                fence,
                memory: check_memory(pid),
                child: DriverChild(child),
                pid,
            }),
            Err(failure) => {
                let _ = child.kill().await;
                Err(failure)
            }
        }
    }

    pub async fn probe(&self) -> HostReport {
        let (landlock, mount_namespace) = tokio::join!(
            self.probe_one(FenceKind::Landlock),
            self.probe_one(FenceKind::MountNamespace)
        );
        HostReport {
            landlock,
            mount_namespace,
        }
    }

    async fn probe_one(&self, kind: FenceKind) -> ProbeResult {
        match self.look_from_inside(kind).await {
            Ok(fence) => ProbeResult::Works { fence },
            Err(failure) => ProbeResult::Fails(failure),
        }
    }

    async fn look_from_inside(&self, kind: FenceKind) -> Result<FileFence, LaunchFailure> {
        let unreadable = |error| self.cannot_start(error);
        let binary = File::open(&self.program).map_err(unreadable)?;
        let sha256 = digest(&fs::read(&self.program).map_err(unreadable)?);
        let request = LaunchRequest {
            name: inside::NAME.to_owned(),
            binary,
            sha256,
            paths: Vec::new(),
            isolation: Isolation::Full,
            egress: false,
        };
        let mut process = self.launch_with(request, Some(kind)).await?;
        let question = Question {
            read: vec![HOST_FILE.into(), self.program.clone()],
            ..Question::default()
        };
        let answer = timeout(LAUNCH_DEADLINE, ask(&mut process.channel, &question)).await;
        process.kill().await;
        let inside = answer
            .map_err(|_| protocol("the driver did not say what it sees"))?
            .map_err(|error| protocol(format!("the driver did not say what it sees: {error}")))?;
        judge(process.fence, &inside.read, &inside.sockets)
    }

    fn cannot_start(&self, error: io::Error) -> LaunchFailure {
        protocol(format!(
            "cannot start the launcher {}: {error}",
            self.program.display()
        ))
    }

    fn prepare(&self, request: LaunchRequest, only: Option<FenceKind>) -> io::Result<Prepared> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.empty)?;
        let (control, launcher_control) = socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )?;
        let (channel, driver_channel) = Channel::pair()?;
        let (egress, driver_egress) = request.egress.then(Channel::pair).transpose()?.unzip();
        let control = asynchronous(control)?;
        let spec = LaunchSpec {
            protocol: LAUNCH_PROTOCOL,
            name: request.name,
            sha256: request.sha256,
            parent: std::process::id(),
            paths: request.paths,
            isolation: request.isolation,
            only,
            memory_bytes: DRIVER_MEMORY,
        };
        let mut descriptors = vec![request.binary.as_fd(), driver_channel.as_fd()];
        descriptors.extend(driver_egress.as_ref().map(AsFd::as_fd));
        send(control.as_fd(), &spec, &descriptors)?;
        let mut command = Command::new(&self.program);
        command
            .env_clear()
            .current_dir(&self.empty)
            .stdin(Stdio::from(launcher_control))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        Ok(Prepared {
            command,
            control,
            channel: asynchronous(channel)?,
            egress: egress.map(asynchronous).transpose()?,
        })
    }

    async fn spawn(&self, mut command: Command) -> Result<Child, LaunchFailure> {
        let runtime = Handle::current();
        let (sender, spawned) = oneshot::channel();
        let job = move || {
            let _entered = runtime.enter();
            let _ = sender.send(command.spawn());
        };
        let stopped = || protocol("the thread that launches drivers is not running");
        let jobs = self.jobs.as_ref().map_err(|reason| {
            protocol(format!(
                "cannot start the thread that launches drivers: {reason}"
            ))
        })?;
        jobs.send(Box::new(job)).map_err(|_| stopped())?;
        spawned
            .await
            .map_err(|_| stopped())?
            .map_err(|error| self.cannot_start(error))
    }
}

impl DriverProcess {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub async fn wait(&mut self) -> String {
        self.child.wait().await
    }

    pub async fn kill(&mut self) {
        self.child.kill().await;
    }

    pub fn into_parts(self) -> (UnixStream, ChildStderr, DriverChild) {
        (self.channel, self.log, self.child)
    }
}

impl DriverChild {
    pub async fn wait(&mut self) -> String {
        match self.0.wait().await {
            Ok(status) => describe(status),
            Err(error) => format!("cannot be waited for: {error}"),
        }
    }

    pub async fn kill(&mut self) {
        let _ = self.0.kill().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_start_that_never_happens_fails_at_the_deadline() {
        let empty = std::env::temp_dir();
        let launcher = Launcher::new(PathBuf::from("/bin/true"), empty);
        let (release, held) = mpsc::channel::<()>();
        let block: Job = Box::new(move || {
            let _ = held.recv();
        });
        launcher.jobs.as_ref().unwrap().send(block).unwrap();
        let request = LaunchRequest {
            name: "held".to_owned(),
            binary: File::open("/dev/null").unwrap(),
            sha256: String::new(),
            paths: Vec::new(),
            isolation: Isolation::Full,
            egress: false,
        };
        let launched = timeout(LAUNCH_DEADLINE * 2, launcher.launch(request)).await;
        drop(release);
        let failure = launched.expect("the launch gives up").unwrap_err();
        assert_eq!(failure.layer, Layer::Protocol);
        assert!(failure.reason.contains("10 seconds"), "{failure}");
    }

    #[test]
    fn a_fence_that_does_not_restrict_is_a_failure() {
        const REFUSED: Result<(), i32> = Err(38);
        let fence = FileFence::MountNamespace;
        let table = [
            (vec![REFUSED, REFUSED], REFUSED, None),
            (vec![REFUSED, Ok(())], REFUSED, Some(Layer::Filesystem)),
            (vec![], REFUSED, Some(Layer::Filesystem)),
            (vec![REFUSED], Ok(()), Some(Layer::Syscalls)),
        ];
        for (read, socket, expected) in table {
            let sockets = Sockets {
                inet: REFUSED,
                inet6: socket,
                unix: REFUSED,
            };
            match (judge(fence, &read, &sockets), expected) {
                (Ok(judged), None) => assert_eq!(judged, fence),
                (Err(failure), Some(layer)) => assert_eq!(failure.layer, layer),
                (judged, expected) => panic!("{judged:?} and {expected:?}"),
            }
        }
    }
}
