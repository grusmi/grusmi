#![allow(dead_code)]

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdout, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use grusmi_abi::{
    DRIVER_MEMORY, Isolation, LAUNCH_PROTOCOL, LaunchFailure, LaunchReply, LaunchSpec,
};
use grusmi_launcher::exchange::{self, Control};
use grusmi_launcher::inside::{self, Inside, Question};
use grusmi_testkit::processes::Reaped;
use grusmi_testkit::{Target, static_binary};
use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

pub const PATIENCE: Duration = Duration::from_secs(20);

pub fn launcher() -> PathBuf {
    static_binary("grusmi-launcher", Target::Bin("grusmi-launcher"))
}

pub fn digest(path: &Path) -> String {
    Sha256::digest(fs::read(path).unwrap())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn spec(binary: &Path) -> LaunchSpec {
    LaunchSpec {
        protocol: LAUNCH_PROTOCOL,
        name: inside::NAME.to_owned(),
        sha256: digest(binary),
        parent: std::process::id(),
        paths: Vec::new(),
        isolation: Isolation::Full,
        only: None,
        memory_bytes: DRIVER_MEMORY,
    }
}

pub struct Started {
    pub child: Reaped,
    pub control: Control,
    empty: TempDir,
}

pub fn start() -> Started {
    start_from(Command::new(launcher()))
}

fn start_from(mut command: Command) -> Started {
    let (ours, theirs) = socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .unwrap();
    let empty = TempDir::new().unwrap();
    let child = command
        .stdin(Stdio::from(theirs))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .current_dir(empty.path())
        .spawn()
        .unwrap();
    Started {
        child: Reaped(child),
        control: Control::from(ours),
        empty,
    }
}

pub struct Running {
    pub child: Reaped,
    pub channel: UnixStream,
    pub egress: Option<UnixStream>,
    pub log: ChildStderr,
    pub reply: LaunchReply,
    empty: TempDir,
}

pub fn launch(spec: &LaunchSpec, binary: &Path) -> Running {
    launch_with(spec, binary, false, || ())
}

pub fn launch_with(
    spec: &LaunchSpec,
    binary: &Path,
    egress: bool,
    after_sending: impl FnOnce(),
) -> Running {
    deliver(start(), spec, binary, egress, after_sending)
}

pub fn launch_under(wrapper: &[&str], spec: &LaunchSpec, binary: &Path, egress: bool) -> Running {
    let mut command = Command::new(wrapper[0]);
    command.args(&wrapper[1..]).arg(launcher());
    deliver(start_from(command), spec, binary, egress, || ())
}

fn deliver(
    started: Started,
    spec: &LaunchSpec,
    binary: &Path,
    egress: bool,
    after_sending: impl FnOnce(),
) -> Running {
    let Started {
        mut child,
        control,
        empty,
    } = started;
    let file = File::open(binary).unwrap();
    let (channel, driver_channel) = UnixStream::pair().unwrap();
    channel.set_read_timeout(Some(PATIENCE)).unwrap();
    let (egress, driver_egress) = if egress {
        let (ours, theirs) = UnixStream::pair().unwrap();
        (Some(ours), Some(theirs))
    } else {
        (None, None)
    };
    let mut descriptors: Vec<BorrowedFd<'_>> = vec![file.as_fd(), driver_channel.as_fd()];
    descriptors.extend(driver_egress.as_ref().map(AsFd::as_fd));
    exchange::send(control.as_fd(), spec, &descriptors).unwrap();
    after_sending();
    let reply = settled(&control);
    let log = child.stderr.take().unwrap();
    Running {
        child,
        channel,
        egress,
        log,
        reply,
        empty,
    }
}

pub fn settled(control: &Control) -> LaunchReply {
    let first = control.reply().unwrap().expect("the launcher answers");
    match control.reply().unwrap() {
        None => first,
        Some(second) => second,
    }
}

impl Running {
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn failure(&mut self) -> LaunchFailure {
        let LaunchReply::Failed(failure) = self.reply.clone() else {
            panic!("the launch did not fail: {:?}", self.reply);
        };
        let mut rest = Vec::new();
        self.channel.read_to_end(&mut rest).unwrap();
        assert!(rest.is_empty(), "the driver spoke: {rest:?}");
        let status = self.child.wait().unwrap();
        assert!(!status.success());
        assert!(!Path::new(&format!("/proc/{}", self.pid())).exists());
        failure
    }

    pub fn ask(&mut self, question: &Question) -> Inside {
        if let LaunchReply::Failed(failure) = &self.reply {
            panic!("the launch failed: {failure}");
        }
        let mut line = serde_json::to_string(question).unwrap();
        line.push('\n');
        let sent = self.channel.write_all(line.as_bytes());
        let mut answer = String::new();
        let _ = BufReader::new(&self.channel).read_line(&mut answer);
        serde_json::from_str(&answer).unwrap_or_else(|error| {
            let _ = self.child.kill();
            let status = self.child.wait();
            let mut log = String::new();
            let _ = self.log.read_to_string(&mut log);
            panic!("{error}: sent {sent:?}, answer {answer:?}, {status:?}, log {log:?}")
        })
    }
}

pub fn eventually(what: &str, limit: Duration, mut check: impl FnMut() -> bool) {
    let start = Instant::now();
    while !check() {
        assert!(
            start.elapsed() < limit,
            "{what} did not happen in {limit:?}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

pub fn duplicate(fd: impl AsFd) -> OwnedFd {
    fd.as_fd().try_clone_to_owned().unwrap()
}

pub fn denying<T: Send>(syscalls: &[(i64, u32)], run: impl FnOnce() -> T + Send) -> T {
    launcher();
    grusmi_testkit::denying(syscalls, run)
}

pub struct Fenced {
    child: Child,
    output: BufReader<ChildStdout>,
    _empty: TempDir,
}

impl Drop for Fenced {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn fenced(spec: &LaunchSpec) -> Fenced {
    let empty = TempDir::new().unwrap();
    let mut child = Command::new(static_binary("grusmi-launcher", Target::Example("fenced")))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .current_dir(empty.path())
        .spawn()
        .unwrap();
    writeln!(
        child.stdin.as_mut().unwrap(),
        "{}",
        serde_json::to_string(spec).unwrap()
    )
    .unwrap();
    Fenced {
        output: BufReader::new(child.stdout.take().unwrap()),
        child,
        _empty: empty,
    }
}

impl Fenced {
    pub fn ended(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().unwrap()
    }

    pub fn ask(&mut self, question: &Question) -> Inside {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{}", serde_json::to_string(question).unwrap()).unwrap();
        let mut answer = String::new();
        self.output.read_line(&mut answer).unwrap();
        serde_json::from_str(&answer).unwrap_or_else(|error| panic!("{error}: {answer:?}"))
    }
}
