use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use grusmi_abi::control::{Call, PsResult, SOCKET_PATH_LIMIT, STATE_LOCK};
use grusmi_abi::registry::RegistryView;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::process::{
    Flock, FlockType, Pid, PidfdFlags, Signal, fcntl_getlk, pidfd_open, pidfd_send_signal,
};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use crate::cli::DaemonCommand;
use crate::client::{Client, dial, unreachable};
use crate::context::{Context, Environment, reach};
use crate::error::{ErrorCode, Failure};
use crate::inbox::waiting;
use crate::live::printable;
use crate::locations::{DAEMON, Locations, Mode};
use crate::output::{print_text, print_value};
use crate::share::{self, ShareRequest};
use crate::system::{self, SystemRequest, shell_word};
use crate::{decode, request};

const START_LIMIT: Duration = Duration::from_secs(30);
const FOREIGN_LIMIT: Duration = Duration::from_secs(2);
const STOP_LIMIT: Duration = Duration::from_secs(10);
const PAUSE: Duration = Duration::from_millis(50);
const LOG_WINDOW: u64 = 1 << 20;
const FAILURE_LINES: usize = 10;
const START_SERVICE: &str = "sudo systemctl start grusmid";
const STOP_SERVICE: &str = "sudo systemctl stop grusmid";
const READ_JOURNAL: &str = "journalctl -u grusmid";
const DEFAULT_URL: &str = "http://localhost:11434/v1";
const DEFAULT_MODEL: &str = "qwen3:4b-instruct";

pub fn default_config(files_dir: &Path) -> String {
    let root = toml::Value::String(files_dir.to_string_lossy().into_owned());
    format!(
        "[[nodes]]
name = \"ollama-small\"
driver = \"openai\"
class = \"core\"
max_confidentiality = \"confidential\"

[nodes.settings]
base_url = \"{DEFAULT_URL}\"
model = \"{DEFAULT_MODEL}\"

[nodes.core]

[[nodes]]
name = \"files\"
driver = \"files\"
class = \"device\"
max_confidentiality = \"confidential\"

[nodes.settings]
root = {root}
"
    )
}

pub(crate) fn failed(action: &str, path: &Path, error: &std::io::Error) -> Failure {
    Failure::daemon(format!("cannot {action} `{}`: {error}", path.display()))
}

fn private_dir(path: &Path) -> Result<bool, Failure> {
    if path.is_dir() {
        return Ok(false);
    }
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|error| failed("create", path, &error))?;
    Ok(true)
}

struct Created {
    path: PathBuf,
    what: String,
}

fn write_once(path: &Path, text: &str) -> std::io::Result<bool> {
    static DRAFTS: AtomicU64 = AtomicU64::new(0);
    let draft = path.with_extension(format!(
        "{}-{}.draft",
        std::process::id(),
        DRAFTS.fetch_add(1, Ordering::Relaxed)
    ));
    let linked = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&draft)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .and_then(|()| fs::hard_link(&draft, path));
    let _ = fs::remove_file(&draft);
    match linked {
        Err(error) if error.kind() == ErrorKind::AlreadyExists && path.exists() => Ok(false),
        linked => linked.map(|()| true),
    }
}

fn create_config(locations: &Locations) -> Result<Vec<Created>, Failure> {
    let config = &locations.config;
    if config.exists() {
        return Ok(Vec::new());
    }
    if let Some(parent) = config.parent() {
        private_dir(parent)?;
    }
    let files = private_dir(&locations.files_dir)?.then(|| Created {
        path: locations.files_dir.clone(),
        what: "the folder programs can read and write".to_owned(),
    });
    let written = write_once(config, &default_config(&locations.files_dir))
        .map_err(|error| failed("write", config, &error))?;
    let config = written.then(|| Created {
        path: config.clone(),
        what: format!("a model node on Ollama ({DEFAULT_MODEL} at {DEFAULT_URL}) and a file node"),
    });
    Ok(config.into_iter().chain(files).collect())
}

pub(crate) fn over_the_limit(path: &Path) -> Option<usize> {
    let length = path.as_os_str().as_bytes().len();
    (length > SOCKET_PATH_LIMIT).then_some(length)
}

fn check_sockets(locations: &Locations) -> Result<(), Failure> {
    for path in [&locations.socket, &locations.api_socket] {
        if let Some(length) = over_the_limit(path) {
            return Err(Failure::usage(format!(
                "the socket path `{}` has {length} bytes and Unix allows {SOCKET_PATH_LIMIT}",
                path.display()
            ))
            .with_hint("set XDG_RUNTIME_DIR to a shorter folder, such as /run/user/<uid>"));
        }
    }
    Ok(())
}

fn holder(state_dir: &Path) -> Option<Pid> {
    let lock = File::open(state_dir.join(STATE_LOCK)).ok()?;
    fcntl_getlk(&lock, &Flock::from(FlockType::WriteLock))
        .ok()??
        .pid
}

fn started_here(pid: Pid, locations: &Locations) -> bool {
    let Ok(command) = fs::read(format!("/proc/{}/cmdline", pid.as_raw_pid())) else {
        return false;
    };
    let words: Vec<&[u8]> = command.split(|byte| *byte == 0).collect();
    let program = words.first().copied().unwrap_or_default();
    let given = |flag: &str, path: &Path| {
        words
            .windows(2)
            .any(|pair| pair == [flag.as_bytes(), path.as_os_str().as_bytes()])
    };
    Path::new(OsStr::from_bytes(program)).file_name() == Some(OsStr::new(DAEMON))
        && given("--state-dir", &locations.state_dir)
        && given("--socket", &locations.socket)
        && given("--pid-file", &locations.pid_file)
}

async fn listening_pid(socket: &Path) -> Result<Option<i32>, Failure> {
    match dial(socket).await {
        Ok(stream) => Ok(stream
            .peer_cred()
            .ok()
            .map(|peer| peer.pid().unwrap_or_default())),
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            Err(unreachable(socket, &error).into())
        }
        Err(_) => Ok(None),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Running {
    Ours(Pid),
    Foreign(i32),
    Elsewhere(Pid),
    No,
}

async fn running(locations: &Locations) -> Result<Running, Failure> {
    let holder = holder(&locations.state_dir);
    if let Some(pid) = holder.filter(|pid| started_here(*pid, locations)) {
        return Ok(Running::Ours(pid));
    }
    Ok(match (listening_pid(&locations.socket).await?, holder) {
        (Some(pid), _) => Running::Foreign(pid),
        (None, Some(pid)) => Running::Elsewhere(pid),
        (None, None) => Running::No,
    })
}

async fn asked(socket: &Path) -> Result<(), Failure> {
    let mut client = Client::connect(socket).await?;
    request(&mut client, Call::Ps).await.map(drop)
}

async fn answers(socket: &Path) -> bool {
    asked(socket).await.is_ok()
}

pub(crate) fn log_tail(log: &Path, from: u64, count: usize) -> std::io::Result<Vec<String>> {
    let mut file = File::open(log)?;
    let length = file.metadata()?.len();
    let start = from.max(length.saturating_sub(LOG_WINDOW)).min(length);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    Ok(lines[lines.len().saturating_sub(count)..]
        .iter()
        .map(|line| printable(line))
        .collect())
}

fn launch(program: &Path, locations: &Locations) -> Result<Child, Failure> {
    let log = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(&locations.log)
        .map_err(|error| failed("open", &locations.log, &error))?;
    let errors = log
        .try_clone()
        .map_err(|error| failed("open", &locations.log, &error))?;
    Command::new(program)
        .arg("--new-session")
        .arg("--config")
        .arg(&locations.config)
        .arg("--state-dir")
        .arg(&locations.state_dir)
        .arg("--socket")
        .arg(&locations.socket)
        .arg("--api-socket")
        .arg(&locations.api_socket)
        .arg("--pid-file")
        .arg(&locations.pid_file)
        .current_dir(&locations.state_dir)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(errors)
        .spawn()
        .map_err(|error| failed("run", program, &error))
}

struct Launched {
    child: Child,
    log_start: u64,
}

impl Launched {
    fn new(program: Option<&Path>, locations: &Locations) -> Result<Launched, Failure> {
        let program = program.ok_or_else(no_program)?;
        let log_start = fs::metadata(&locations.log).map_or(0, |metadata| metadata.len());
        let child = launch(program, locations)?;
        Ok(Launched { child, log_start })
    }

    fn failure(&self, status: ExitStatus, locations: &Locations) -> Failure {
        let lines = log_tail(&locations.log, self.log_start, FAILURE_LINES).unwrap_or_default();
        Failure::daemon(format!(
            "grusmid did not start ({status}):\n{}",
            lines.join("\n")
        ))
        .with_hint("check the configuration with: grusmi doctor")
    }
}

pub(crate) fn no_program() -> Failure {
    Failure::usage("grusmid is not next to grusmi nor in PATH")
        .with_hint("install it with: cargo install --path crates/grusmid")
}

fn elsewhere(pid: Pid, locations: &Locations) -> Failure {
    Failure::daemon(format!(
        "grusmid (pid {}) already uses `{}` and does not listen on `{}`",
        pid.as_raw_pid(),
        locations.state_dir.display(),
        locations.socket.display()
    ))
    .with_hint("stop that one first, or reach it with --socket and the socket it listens on")
}

fn still_starting(pid: i32) -> Failure {
    Failure::daemon(format!(
        "grusmid (pid {pid}) is still starting after {} s",
        START_LIMIT.as_secs()
    ))
    .with_hint("follow it with: grusmi daemon logs")
}

async fn converge(program: Option<&Path>, locations: &Locations) -> Result<(i32, bool), Failure> {
    let begun = Instant::now();
    let mut launched: Option<Launched> = None;
    loop {
        let ended = launched
            .as_mut()
            .and_then(|launched| launched.child.try_wait().ok().flatten());
        let waited = begun.elapsed();
        match running(locations).await? {
            Running::Ours(pid) if answers(&locations.socket).await => {
                let pid = pid.as_raw_pid();
                let own = launched.is_some_and(|launched| launched.child.id() == pid as u32);
                return Ok((pid, own));
            }
            Running::Ours(pid) if waited > START_LIMIT => {
                return Err(still_starting(pid.as_raw_pid()));
            }
            Running::Foreign(pid) => return Ok((pid, false)),
            Running::Elsewhere(pid) if waited > FOREIGN_LIMIT => {
                return Err(elsewhere(pid, locations));
            }
            Running::Ours(_) | Running::Elsewhere(_) => {}
            Running::No => match (&launched, ended) {
                (Some(launched), Some(status)) => return Err(launched.failure(status, locations)),
                (Some(launched), None) if waited > START_LIMIT => {
                    return Err(still_starting(launched.child.id() as i32));
                }
                (Some(_), None) => {}
                (None, _) => launched = Some(Launched::new(program, locations)?),
            },
        }
        sleep(PAUSE).await;
    }
}

async fn start(
    program: Option<&Path>,
    json: bool,
    locations: &Locations,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let mut created = Vec::new();
    if running(locations).await? == Running::No {
        check_sockets(locations)?;
        program.ok_or_else(no_program)?;
        created = create_config(locations)?;
        private_dir(&locations.state_dir)?;
        if !json {
            for entry in &created {
                let line = format!("created {}: {}", entry.path.display(), entry.what);
                print_text(out, &line)?;
            }
        }
    }
    let (pid, started) = converge(program, locations).await?;
    if json {
        let created: Vec<&PathBuf> = created.iter().map(|entry| &entry.path).collect();
        print_value(
            out,
            json!({
                "pid": pid,
                "started": started,
                "created": created,
                "config": locations.config,
                "socket": locations.socket,
                "log": locations.log,
            }),
        )?;
        return Ok(0);
    }
    let word = if started {
        "running"
    } else {
        "already running"
    };
    print_text(
        out,
        &format!(
            "grusmid is {word} (pid {pid})\n  socket  {}\n  log     {}\nnext: grusmi doctor",
            locations.socket.display(),
            locations.log.display()
        ),
    )?;
    Ok(0)
}

pub(crate) fn not_running() -> Failure {
    Failure::new(ErrorCode::NoDaemon, "grusmid is not running")
        .with_hint("start it with: grusmi daemon start")
}

fn has_ended(process: &OwnedFd) -> bool {
    let mut ready = [PollFd::new(process, PollFlags::IN)];
    let now = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    poll(&mut ready, Some(&now)).is_ok_and(|ended| ended > 0)
}

async fn stop(json: bool, locations: &Locations, out: &mut impl Write) -> Result<u8, Failure> {
    let target = match running(locations).await? {
        Running::Ours(pid) => pid,
        Running::Foreign(pid) => {
            return Err(Failure::daemon(format!(
                "grusmid (pid {pid}) was not started by grusmi daemon start"
            ))
            .with_hint("stop it where it was started: systemctl --user, a terminal or a script"));
        }
        Running::Elsewhere(_) | Running::No => return Err(not_running()),
    };
    let pid = target.as_raw_pid();
    let refused = |error: Errno| match error {
        Errno::SRCH => not_running(),
        error => Failure::daemon(format!("cannot stop grusmid (pid {pid}): {error}")),
    };
    let process = pidfd_open(target, PidfdFlags::empty()).map_err(refused)?;
    if holder(&locations.state_dir) != Some(target) || !started_here(target, locations) {
        return Err(not_running());
    }
    pidfd_send_signal(&process, Signal::TERM).map_err(refused)?;
    let deadline = Instant::now() + STOP_LIMIT;
    while !has_ended(&process) {
        if Instant::now() > deadline {
            return Err(Failure::daemon(format!(
                "grusmid (pid {pid}) is still stopping after {} s",
                STOP_LIMIT.as_secs()
            ))
            .with_hint("follow it with: grusmi daemon logs"));
        }
        sleep(PAUSE).await;
    }
    if json {
        print_value(out, json!({ "stopped": pid }))?;
    } else {
        print_text(out, &format!("grusmid stopped (pid {pid})"))?;
    }
    Ok(0)
}

fn is_finished(state: &str) -> bool {
    matches!(state, "done" | "failed" | "killed" | "lost")
}

fn node_rows(ps: &PsResult, view: &RegistryView) -> Vec<Value> {
    view.nodes
        .iter()
        .map(|entry| {
            let name = &entry.manifest.name;
            let online = ps
                .cores
                .iter()
                .find(|core| core.id.0 == *name)
                .map(|core| core.online);
            json!({
                "name": name,
                "state": entry.state,
                "online": online,
                "degraded": entry.degraded,
            })
        })
        .collect()
}

fn node_line(row: &Value) -> String {
    let name = row["name"].as_str().unwrap_or_default();
    let state = row["state"].as_str().unwrap_or_default();
    match (row["degraded"].as_str(), row["online"].as_bool()) {
        (Some(reason), _) => format!("{name} degraded: {reason}"),
        (None, Some(true)) => format!("{name} {state}, online"),
        (None, Some(false)) => format!("{name} {state}, offline"),
        (None, None) => format!("{name} {state}"),
    }
}

async fn status(json: bool, locations: &Locations, out: &mut impl Write) -> Result<u8, Failure> {
    let Some(pid) = listening_pid(&locations.socket).await? else {
        return Err(match locations.mode {
            Mode::User => not_running(),
            Mode::System => not_running().with_hint(format!("start it with: {START_SERVICE}")),
        });
    };
    let log = match locations.mode {
        Mode::User => locations.log.display().to_string(),
        Mode::System => READ_JOURNAL.to_owned(),
    };
    let mut client = Client::connect(&locations.socket).await?;
    let ps: PsResult = decode(request(&mut client, Call::Ps).await?)?;
    let view: RegistryView = decode(request(&mut client, Call::Registry).await?)?;
    let waiting = waiting(&mut client).await?.len();
    let finished = ps.jobs.iter().filter(|job| is_finished(&job.state)).count();
    let alive = ps.jobs.len() - finished;
    let nodes = node_rows(&ps, &view);
    if json {
        print_value(
            out,
            json!({
                "pid": pid,
                "socket": locations.socket,
                "config": locations.config,
                "state_dir": locations.state_dir,
                "log": log,
                "mode": locations.mode,
                "jobs": { "running": alive, "finished": finished },
                "waiting": waiting,
                "nodes": nodes,
                "taint": ps.taint,
            }),
        )?;
        return Ok(0);
    }
    let mut lines = vec![
        format!("grusmid is running (pid {pid})"),
        format!("  socket  {}", locations.socket.display()),
        format!("  config  {}", locations.config.display()),
        format!("  state   {}", locations.state_dir.display()),
        format!("  log     {log}"),
        format!("  jobs    {alive} running, {finished} finished"),
        format!("  inbox   {waiting} waiting"),
    ];
    lines.extend(
        nodes
            .iter()
            .map(|row| format!("  node    {}", printable(&node_line(row)))),
    );
    if !ps.taint.is_empty() {
        lines.push(format!("  taint   {}", ps.taint.join(", ")));
    }
    if waiting > 0 {
        lines.push("next: grusmi inbox".to_owned());
    }
    print_text(out, &lines.join("\n"))?;
    Ok(0)
}

fn logs(
    json: bool,
    locations: &Locations,
    count: usize,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let lines = log_tail(&locations.log, 0, count).map_err(|error| {
        Failure::new(
            ErrorCode::NotFound,
            format!("cannot read `{}`: {error}", locations.log.display()),
        )
        .with_hint("only a daemon started with grusmi daemon start writes that file")
    })?;
    if json {
        print_value(out, json!({ "path": locations.log, "lines": lines }))?;
    } else {
        for line in &lines {
            print_text(out, line)?;
        }
    }
    Ok(0)
}

fn managed_by_systemd(action: &str, command: &str) -> Failure {
    Failure::usage(format!(
        "grusmid is a system service here, so grusmi does not {action} it"
    ))
    .with_hint(format!("run: {command}"))
}

fn system_is_found(environment: &Environment) -> bool {
    let system = environment.system_socket.as_deref();
    environment.socket.is_none() && system.is_some_and(|system| reach(system).is_found())
}

fn service_is_installed(environment: &Environment) -> bool {
    let unit = environment.system_unit.as_deref();
    system_is_found(environment) || environment.socket.is_none() && unit.is_some_and(Path::exists)
}

fn hidden_system(system: &Path, locations: &Locations) -> Failure {
    Failure::new(
        ErrorCode::SocketDenied,
        format!(
            "the system daemon at {} does not accept you, and one of your own would hide it",
            system.display()
        ),
    )
    .with_hint(format!(
        "if you were just added as an operator, log in again; to run your own anyway: grusmi --socket {} daemon start",
        shell_word(&locations.socket)
    ))
}

async fn accepting_system(
    environment: &Environment,
    locations: &Locations,
) -> Result<Option<PathBuf>, Failure> {
    let Some(system) = environment
        .system_socket
        .as_ref()
        .filter(|_| environment.socket.is_none())
    else {
        return Ok(None);
    };
    if running(locations).await? != Running::No {
        return Ok(None);
    }
    match asked(system).await {
        Ok(()) => Ok(Some(system.clone())),
        Err(failure) if failure.code == ErrorCode::SocketDenied => {
            Err(hidden_system(system, locations))
        }
        Err(_) => Ok(None),
    }
}

fn leave_to_system(
    json: bool,
    system: &Path,
    locations: &Locations,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    if json {
        print_value(
            out,
            json!({ "started": false, "mode": Mode::System, "socket": system }),
        )?;
        return Ok(0);
    }
    let own = shell_word(&locations.socket);
    print_text(
        out,
        &format!(
            "the system daemon at {} already accepts you, so none was started\nto run your own too: grusmi --socket {own} daemon start",
            system.display()
        ),
    )?;
    Ok(0)
}

pub(crate) async fn run(
    command: DaemonCommand,
    context: Context<'_>,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let json = context.json;
    let program = context.environment.daemon.as_deref();
    let locations = || Locations::resolve(&context.environment, &context.socket);
    match command {
        DaemonCommand::Start => {
            let locations = locations()?;
            if locations.mode == Mode::System {
                return Err(managed_by_systemd("start", START_SERVICE));
            }
            if let Some(system) = accepting_system(&context.environment, &locations).await? {
                return leave_to_system(json, &system, &locations, out);
            }
            start(program, json, &locations, out).await
        }
        DaemonCommand::Stop => {
            let locations = locations()?;
            if locations.mode == Mode::System {
                return Err(managed_by_systemd("stop", STOP_SERVICE));
            }
            match stop(json, &locations, out).await {
                Err(failure)
                    if failure.code == ErrorCode::NoDaemon
                        && system_is_found(&context.environment) =>
                {
                    Err(managed_by_systemd("stop", STOP_SERVICE))
                }
                stopped => stopped,
            }
        }
        DaemonCommand::Status => status(json, &locations()?, out).await,
        DaemonCommand::Logs { lines } => {
            let locations = locations()?;
            let is_foreign = locations.mode == Mode::System
                || system_is_found(&context.environment)
                    && running(&locations).await? == Running::No;
            if is_foreign {
                return Err(managed_by_systemd("keep the log of", READ_JOURNAL));
            }
            logs(json, &locations, lines, out)
        }
        DaemonCommand::Share {
            folder,
            name,
            out: target,
            read_only,
        } => {
            let locations = locations()?;
            let has_own = locations.mode == Mode::User && running(&locations).await? != Running::No;
            if has_own && !service_is_installed(&context.environment) {
                return Err(Failure::usage(
                    "there is nothing to share: this daemon already runs as you",
                )
                .with_hint("add the folder as a file node with: grusmi node add <file>"));
            }
            let system = context.environment.system_socket.as_deref();
            let request = ShareRequest {
                folder,
                node: name,
                out: target,
                read_only,
                socket: system.filter(|_| has_own).map(Path::to_path_buf),
            };
            share::run(request, &context.environment, json, out)
        }
        DaemonCommand::SystemFiles {
            out: folder,
            operators,
            credentials,
        } => {
            let request = SystemRequest {
                folder,
                operators,
                credentials,
            };
            system::run(request, program, json, out)
        }
    }
}
