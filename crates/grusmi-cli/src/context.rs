use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant};

use grusmi_abi::control::{Paths, SYSTEM_SOCKET};
use rustix::io::Errno;
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType, connect, socket_with};

use crate::cli::{Command, DaemonCommand};
use crate::error::{ErrorCode, Failure};
use crate::fitting::ScreenLine;
use crate::locations::find_daemon;
use crate::output::written;
use crate::prompt::Answers;
use crate::screen::Size;

const SYSTEM_UNIT: &str = "/etc/systemd/system/grusmid.service";
const DOWNLOAD_PATIENCE: Duration = Duration::from_secs(30);
const QUEUE_PATIENCE: Duration = Duration::from_secs(1);
const QUEUE_PAUSE: Duration = Duration::from_millis(20);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Downloads {
    pub certificates: Option<PathBuf>,
    pub addresses: BTreeMap<String, SocketAddr>,
    pub patience: Duration,
}

impl Default for Downloads {
    fn default() -> Downloads {
        Downloads {
            certificates: None,
            addresses: BTreeMap::new(),
            patience: DOWNLOAD_PATIENCE,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Environment {
    pub socket: Option<PathBuf>,
    pub runtime_dir: Option<PathBuf>,
    pub data_home: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub config_home: Option<PathBuf>,
    pub daemon: Option<PathBuf>,
    pub system_socket: Option<PathBuf>,
    pub system_unit: Option<PathBuf>,
    pub folder: Option<PathBuf>,
    pub downloads: Downloads,
}

fn variable(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

impl Environment {
    pub fn from_env() -> Environment {
        Environment {
            socket: variable("GRUSMI_SOCKET"),
            runtime_dir: variable("XDG_RUNTIME_DIR"),
            data_home: variable("XDG_DATA_HOME"),
            home: variable("HOME"),
            config_home: variable("XDG_CONFIG_HOME"),
            daemon: find_daemon(
                std::env::current_exe().ok().as_deref(),
                std::env::var_os("PATH").as_deref(),
            ),
            system_socket: Some(PathBuf::from(SYSTEM_SOCKET)),
            system_unit: Some(PathBuf::from(SYSTEM_UNIT)),
            folder: None,
            downloads: Downloads::default(),
        }
    }

    pub(crate) fn candidates(&self) -> Vec<PathBuf> {
        let user = Paths::resolve(
            self.data_home.as_deref(),
            self.runtime_dir.as_deref(),
            self.home.as_deref(),
        )
        .ok()
        .map(|paths| paths.socket);
        user.into_iter().chain(self.system_socket.clone()).collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    Answers,
    Denied,
    Silent,
    Missing,
}

impl Reach {
    pub(crate) fn is_found(self) -> bool {
        matches!(self, Reach::Answers | Reach::Denied)
    }
}

fn knock(socket: &Path) -> Result<(), Errno> {
    let address = SocketAddrUnix::new(socket)?;
    let started = Instant::now();
    loop {
        let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
        let client = socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None)?;
        match connect(&client, &address) {
            Err(Errno::AGAIN) if started.elapsed() < QUEUE_PATIENCE => sleep(QUEUE_PAUSE),
            connected => return connected,
        }
    }
}

pub fn reach(socket: &Path) -> Reach {
    match knock(socket) {
        Ok(()) => Reach::Answers,
        Err(Errno::ACCESS | Errno::PERM) => Reach::Denied,
        Err(Errno::NOENT | Errno::NOTDIR) => Reach::Missing,
        Err(_) => Reach::Silent,
    }
}

pub fn discover(
    flag: Option<PathBuf>,
    environment: &Environment,
    reachable: impl Fn(&Path) -> Reach,
) -> Result<PathBuf, Failure> {
    if let Some(socket) = flag.or_else(|| environment.socket.clone()) {
        return Ok(socket);
    }
    let candidates = environment.candidates();
    if let Some(found) = candidates.iter().find(|path| reachable(path).is_found()) {
        return Ok(found.clone());
    }
    let tried: Vec<String> = candidates
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    Err(Failure::new(
        ErrorCode::NoDaemon,
        format!("no grusmid socket found (tried {})", tried.join(", ")),
    )
    .with_hint("start it with: grusmi daemon start; or pass --socket or set GRUSMI_SOCKET"))
}

pub fn socket_for(
    command: &Command,
    flag: Option<PathBuf>,
    environment: &Environment,
    reachable: impl Fn(&Path) -> Reach,
) -> Result<PathBuf, Failure> {
    let offline = matches!(
        command,
        Command::AgentBrief
            | Command::Mcp { .. }
            | Command::Pack { .. }
            | Command::Test { .. }
            | Command::Daemon {
                command: DaemonCommand::SystemFiles { .. }
            }
    );
    if offline {
        return Ok(PathBuf::new());
    }
    let own = matches!(
        command,
        Command::Daemon {
            command: DaemonCommand::Start | DaemonCommand::Stop | DaemonCommand::Logs { .. }
        }
    );
    let named = flag.is_some() || environment.socket.is_some();
    if named || !own {
        let found = discover(flag, environment, reachable);
        if found.is_ok()
            || !matches!(
                command,
                Command::Daemon { .. } | Command::Doctor | Command::Add { .. }
            )
        {
            return found;
        }
    }
    Paths::resolve(
        environment.data_home.as_deref(),
        environment.runtime_dir.as_deref(),
        environment.home.as_deref(),
    )
    .map(|paths| paths.socket)
    .map_err(Failure::usage)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Display {
    pub terminal: bool,
    pub stdout: bool,
    pub stderr: bool,
    pub color: bool,
    pub size: Size,
}

impl Display {
    pub fn new(
        terminals: [bool; 2],
        json: bool,
        term: Option<&str>,
        no_color: Option<&str>,
        size: Size,
    ) -> Display {
        let drawable = !json && term != Some("dumb");
        let [stdout, stderr] = terminals.map(|terminal| terminal && drawable);
        Display {
            terminal: terminals[0],
            stdout,
            stderr,
            color: (stdout || stderr) && no_color.is_none_or(str::is_empty),
            size,
        }
    }
}

fn says_yes(answer: &str) -> bool {
    matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}

pub struct Context<'a> {
    pub environment: Environment,
    pub socket: PathBuf,
    pub json: bool,
    pub terminal: bool,
    pub display: Display,
    pub input: &'a mut (dyn BufRead + Send),
    pub answers: Option<&'a mut dyn Answers>,
}

impl Context<'_> {
    pub(crate) fn width(&self) -> Option<usize> {
        (self.terminal || self.display.terminal).then_some(self.display.size.width)
    }

    pub(crate) fn asks(&mut self, question: &str, out: &mut impl Write) -> Result<bool, Failure> {
        self.reads(&format!("{question} [y/N] "), out)
            .map(|answer| says_yes(&answer))
    }

    pub(crate) fn reads(
        &mut self,
        question: &str,
        out: &mut impl Write,
    ) -> Result<String, Failure> {
        let question = ScreenLine::own(question);
        let question = question.fitted(self.width()).join("\n");
        written(write!(out, "{question}").and_then(|()| out.flush()))?;
        let mut answer = String::new();
        self.input
            .read_line(&mut answer)
            .map_err(|error| Failure::daemon(format!("cannot read the answer: {error}")))?;
        Ok(answer.trim().to_owned())
    }

    pub fn interactive(&self) -> bool {
        self.terminal && !self.json
    }
}
