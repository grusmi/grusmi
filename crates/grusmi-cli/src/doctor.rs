use std::fs;
use std::io::Write;
use std::net::{IpAddr, ToSocketAddrs};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use grusmi_abi::bridge::{Standing, Survey};
use grusmi_abi::command::RUN_NODE;
use grusmi_abi::control::{
    BoxTrial, Call, CommandReport, CommandsReport, ConfigReport, NodeReport, OperatorsReport,
    ProgramRow, ProgramState, PsResult, SHARE_COMMAND, SOCKET_PATH_LIMIT, SecretReport,
};
use grusmi_abi::network::{Host, NetworkRule, is_public, is_routable, network_rules};
use grusmi_abi::registry::{DriverState, NodeEntry, ProcessView, RegistryView, Status};
use grusmi_abi::schedule::ScheduleRow;
use grusmi_abi::session::{SessionRow, start_command};
use grusmi_abi::{
    Executable, FILES_DRIVER, HostReport, Isolation, LLM_DRIVERS, LaunchFailure, Layer,
    NodeManifest, ProbeResult, join_with, shared_folders,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use tokio::process::Command;
use tokio::task::spawn_blocking;
use tokio::time::timeout;

use crate::client::{Client, ClientError};
use crate::context::{Context, Environment, Reach, reach};
use crate::daemon::over_the_limit;
use crate::draft::missing_told;
use crate::error::{ErrorCode, Failure};
use crate::live::printable;
use crate::locations::{Locations, Mode, is_same_path};
use crate::output::{print_text, print_value};
use crate::program::current_uid;
use crate::schedule::{is_unreadable, local_time};
use crate::{decode, request};

const NO_CONFIG: &str = "/dev/null";
const ANSWER_LIMIT: Duration = Duration::from_secs(5);
const HOST_LIMIT: Duration = Duration::from_secs(25);
const NAMES_LIMIT: Duration = Duration::from_secs(5);
const LOW_DISK: u64 = 1_000_000_000;
const FULL_DISK: u64 = 100_000_000;
const BUILTIN_DRIVERS: [&str; 2] = [FILES_DRIVER, RUN_NODE];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    Ok,
    Warn,
    Fail,
}

impl Health {
    fn label(self) -> &'static str {
        match self {
            Health::Ok => "ok",
            Health::Warn => "warn",
            Health::Fail => "fail",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Check {
    pub name: String,
    pub status: Health,
    pub detail: String,
    pub fix: Option<String>,
}

fn ok(name: impl Into<String>, detail: impl Into<String>) -> Check {
    Check {
        name: name.into(),
        status: Health::Ok,
        detail: detail.into(),
        fix: None,
    }
}

fn bad(
    status: Health,
    name: impl Into<String>,
    detail: impl Into<String>,
    fix: impl Into<String>,
) -> Check {
    Check {
        name: name.into(),
        status,
        detail: detail.into(),
        fix: Some(fix.into()),
    }
}

pub fn configuration(path: &Path, exists: bool, report: &Result<ConfigReport, String>) -> Check {
    let shown = path.display();
    match report {
        Err(problem) => bad(
            Health::Fail,
            "configuration",
            problem.clone(),
            format!("correct {shown}"),
        ),
        Ok(_) if exists => ok("configuration", shown.to_string()),
        Ok(_) => bad(
            Health::Warn,
            "configuration",
            format!("there is no {shown}"),
            "grusmi daemon start creates a default one",
        ),
    }
}

pub fn sockets(paths: &[&Path]) -> Vec<Check> {
    paths
        .iter()
        .map(|path| match over_the_limit(path) {
            None => ok("socket", path.display().to_string()),
            Some(length) => bad(
                Health::Fail,
                "socket",
                format!(
                    "`{}` has {length} bytes and Unix allows {SOCKET_PATH_LIMIT}",
                    path.display()
                ),
                "set XDG_RUNTIME_DIR to a shorter folder",
            ),
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DaemonState {
    Running { taint: Vec<String> },
    Stopped,
    Denied,
    Silent,
}

pub fn daemon(state: &DaemonState, program: Option<&Path>) -> Check {
    let name = "daemon";
    match (state, program) {
        (DaemonState::Running { taint }, _) if taint.is_empty() => ok(name, "running"),
        (DaemonState::Running { taint }, _) => bad(
            Health::Warn,
            name,
            format!("running, tainted: {}", taint.join(", ")),
            "restart it without the setting that taints it",
        ),
        (DaemonState::Denied, _) => bad(
            Health::Fail,
            name,
            "the current user may not reach its socket",
            "ask whoever runs grusmid for access, or start your own with a different --socket",
        ),
        (DaemonState::Silent, _) => bad(
            Health::Fail,
            name,
            format!("it does not answer in {} s", ANSWER_LIMIT.as_secs()),
            "read grusmi daemon logs, then grusmi daemon stop and grusmi daemon start",
        ),
        (DaemonState::Stopped, Some(_)) => {
            bad(Health::Warn, name, "not running", "grusmi daemon start")
        }
        (DaemonState::Stopped, None) => bad(
            Health::Fail,
            name,
            "grusmid is not next to grusmi nor in PATH",
            "cargo install --path crates/grusmid",
        ),
    }
}

pub fn service(state: &DaemonState) -> Check {
    let fail = |detail: String, fix: &str| bad(Health::Fail, "daemon", detail, fix);
    match state {
        DaemonState::Running { .. } => daemon(state, None),
        DaemonState::Stopped => fail(
            "the system service is not running".to_owned(),
            "sudo systemctl start grusmid",
        ),
        DaemonState::Denied => fail(
            "the current user is not one of its operators".to_owned(),
            "ask an operator; if you were just added to their group, log in again",
        ),
        DaemonState::Silent => fail(
            format!("it does not answer in {} s", ANSWER_LIMIT.as_secs()),
            "read journalctl -u grusmid, then sudo systemctl restart grusmid",
        ),
    }
}

fn operator_names(operators: &OperatorsReport) -> String {
    let group = operators.group.iter().map(|name| format!("group {name}"));
    let uids = operators.uids.iter().map(|uid| format!("uid {uid}"));
    group.chain(uids).collect::<Vec<_>>().join(", ")
}

pub fn mode(
    mode: Mode,
    own: u32,
    daemon: Option<u32>,
    operators: Option<&OperatorsReport>,
) -> Check {
    let name = "mode";
    if let (Some(uid), Some(operators)) = (daemon, operators) {
        let operators = operator_names(operators);
        return ok(
            name,
            format!("the daemon runs as uid {uid}; operators: {operators}"),
        );
    }
    if mode == Mode::System {
        return ok(name, "the daemon runs as its own user");
    }
    let (who, whose) = match daemon {
        Some(uid) if uid != own => (format!("uid {uid}"), "of that user"),
        _ => (format!("you (uid {own})"), "of yours"),
    };
    Check {
        fix: Some(
            "to separate them, run grusmi daemon system-files --out <dir>, and start agents with another uid"
                .to_owned(),
        ),
        ..ok(
            name,
            format!(
                "this daemon runs as {who}: any process {whose}, an agent included, can approve and control it"
            ),
        )
    }
}

pub fn other_daemon(used: &Path, other: &Path) -> Check {
    bad(
        Health::Warn,
        "other daemon",
        format!(
            "this command uses {}, and another daemon answers at {}",
            used.display(),
            other.display()
        ),
        "choose one with GRUSMI_SOCKET=<path> or --socket <path>",
    )
}

pub fn secrets(secrets: &[SecretReport], config: &Path) -> Vec<Check> {
    secrets
        .iter()
        .map(|secret| {
            let name = format!("secret {}", secret.name);
            if secret.available {
                return ok(name, "available in this shell");
            }
            bad(
                Health::Warn,
                name,
                "not available in this shell",
                format!(
                    "provide what [secrets.{}] names in {}, then restart the daemon",
                    secret.name,
                    config.display()
                ),
            )
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeState {
    pub name: String,
    pub state: Status,
    pub degraded: Option<String>,
    pub online: Option<bool>,
    pub process: Option<ProcessView>,
    pub is_fenced: bool,
    pub rules: Vec<NetworkRule>,
}

impl NodeState {
    pub fn of(entry: NodeEntry, online: Option<bool>, revoked: &[String]) -> NodeState {
        let used = in_use(&entry, revoked);
        NodeState {
            is_fenced: used.is_some_and(|node| is_fenced(&node.driver, node.isolation)),
            rules: used
                .and_then(|node| network_rules(node).ok())
                .map(|network| network.rules)
                .unwrap_or_default(),
            online,
            name: entry.manifest.name,
            state: entry.state,
            degraded: entry.degraded,
            process: entry.process,
        }
    }
}

fn in_use<'a>(entry: &'a NodeEntry, revoked: &[String]) -> Option<&'a NodeManifest> {
    let is_approved = entry
        .approved_digest
        .as_ref()
        .is_some_and(|digest| !revoked.contains(digest));
    if is_approved {
        Some(entry.approved.as_ref().unwrap_or(&entry.manifest))
    } else {
        entry.process.as_ref().map(|_| &entry.manifest)
    }
}

fn is_fenced(driver: &str, isolation: Isolation) -> bool {
    !BUILTIN_DRIVERS.contains(&driver) && isolation.is_full()
}

fn command_in(reason: &str) -> Option<String> {
    let (_, command) = reason
        .split_once(": grusmi ")
        .or_else(|| reason.rsplit_once(" with grusmi "))?;
    Some(format!("grusmi {command}"))
}

fn degraded_check(name: String, reason: &str, node: &str) -> Check {
    let fix = if reason.ends_with(SHARE_COMMAND) {
        format!("{SHARE_COMMAND} <folder> --name {node} --out <dir>")
    } else if let Some(command) = command_in(reason) {
        command
    } else if reason.starts_with("add network") {
        "write that line in the file of the node, then grusmi node add <file>".to_owned()
    } else {
        "correct the cause and restart the daemon".to_owned()
    };
    bad(Health::Fail, name, format!("degraded: {reason}"), fix)
}

fn no_model() -> Check {
    bad(
        Health::Warn,
        "nodes",
        "no model node is in use, so no program can run",
        "add one with grusmi node add <file>, or in the configuration",
    )
}

fn node_check(node: &NodeState) -> Check {
    let name = format!("node {}", node.name);
    if let Some(reason) = &node.degraded {
        return degraded_check(name, reason, &node.name);
    }
    let process = node.process.as_ref();
    let state = process.map(|process| process.state);
    let reason = process.and_then(|process| process.reason.as_deref());
    let reason = reason.unwrap_or("no reason");
    if state == Some(DriverState::Degraded) {
        return degraded_check(name, reason, &node.name);
    }
    match (node.state, node.online) {
        (Status::Approved, _) if state == Some(DriverState::Waiting) => bad(
            Health::Warn,
            name,
            format!("its driver starts again on the next use: {reason}"),
            "if it repeats, read the log of the daemon",
        ),
        (Status::Approved, _) if state == Some(DriverState::Idle) => {
            ok(name, "approved, starts on first use")
        }
        (Status::Approved, Some(false)) => bad(
            Health::Warn,
            name,
            "its model server does not answer",
            format!(
                "start the server; its address is in grusmi node show {}",
                node.name
            ),
        ),
        (Status::Approved, Some(true)) => ok(name, "approved, online"),
        (Status::Approved, None) => ok(name, "approved"),
        (Status::Pending, _) => bad(
            Health::Warn,
            name,
            "waiting for approval",
            "answer it in grusmi inbox",
        ),
        (state, _) => bad(
            Health::Warn,
            name,
            state.label(),
            format!(
                "add it again, or drop it with grusmi node remove {}",
                node.name
            ),
        ),
    }
}

pub fn nodes(nodes: &[NodeState]) -> Vec<Check> {
    let mut checks: Vec<Check> = nodes.iter().map(node_check).collect();
    if nodes
        .iter()
        .all(|node| node.online.is_none() && node.degraded.is_none())
    {
        checks.push(no_model());
    }
    checks
}

pub fn detour(node: &NodeState, resolve: &dyn Fn(&str) -> Vec<IpAddr>) -> Option<Check> {
    let private_address = |rule: &NetworkRule| {
        let Host::Name(name) = &rule.host else {
            return None;
        };
        if rule.private || rule.host.is_localhost() {
            return None;
        }
        let addresses = resolve(name);
        if addresses.iter().copied().any(is_public) {
            return None;
        }
        addresses.into_iter().find(|address| is_routable(*address))
    };
    let found: Vec<Option<IpAddr>> = node.rules.iter().map(private_address).collect();
    let (rule, address) = node
        .rules
        .iter()
        .zip(&found)
        .find_map(|(rule, address)| Some((rule, (*address)?)))?;
    let entries: Vec<String> = node
        .rules
        .iter()
        .zip(&found)
        .map(|(rule, address)| {
            NetworkRule {
                private: rule.private || address.is_some(),
                ..rule.clone()
            }
            .to_string()
        })
        .collect();
    Some(bad(
        Health::Warn,
        format!("node {}", node.name),
        format!(
            "{} resolves here to {address}, a private address that the node does not allow",
            rule.host
        ),
        format!(
            "if it is the right one, set network = {entries:?} in the node; if not, check the DNS of this machine"
        ),
    ))
}

fn addresses_of(name: &str) -> Vec<IpAddr> {
    (name, 0)
        .to_socket_addrs()
        .map(|found| found.map(|address| address.ip()).collect())
        .unwrap_or_default()
}

async fn detours(nodes: &[NodeState]) -> Vec<Check> {
    let nodes = nodes.to_vec();
    let looking = spawn_blocking(move || {
        nodes
            .iter()
            .filter_map(|node| detour(node, &addresses_of))
            .collect()
    });
    match timeout(NAMES_LIMIT, looking).await {
        Ok(Ok(found)) => found,
        _ => Vec::new(),
    }
}

async fn live_nodes(states: &[NodeState]) -> Vec<Check> {
    let mut checks = nodes(states);
    for found in detours(states).await {
        match checks.iter_mut().find(|check| check.name == found.name) {
            Some(check) if check.status != Health::Fail => *check = found,
            _ => {}
        }
    }
    checks
}

pub fn planned_nodes(nodes: &[NodeReport]) -> Vec<Check> {
    let mut checks: Vec<Check> = nodes
        .iter()
        .map(|node| {
            let name = format!("node {}", node.name);
            match &node.problem {
                None => ok(name, "configured"),
                Some(problem) => bad(
                    Health::Fail,
                    name,
                    problem.clone(),
                    "correct the node in the configuration",
                ),
            }
        })
        .collect();
    if nodes
        .iter()
        .all(|node| !LLM_DRIVERS.contains(&node.driver.as_str()))
    {
        checks.push(no_model());
    }
    checks
}

pub fn folders(shared: &[(String, String)]) -> Vec<Check> {
    shared
        .iter()
        .map(|(one, other)| {
            bad(
                Health::Warn,
                format!("folder of {one} and {other}"),
                "one is inside the other, so what a program writes through one node loses its origin when it is read through the other",
                "give each node its own folder in the configuration",
            )
        })
        .collect()
}

pub fn programs(stale: &[(String, String)]) -> Vec<Check> {
    if stale.is_empty() {
        return vec![ok("programs", "none has an old format")];
    }
    stale
        .iter()
        .map(|(name, problem)| {
            bad(
                Health::Warn,
                format!("program {name}"),
                problem.clone(),
                format!("grusmi program install <file of {name}>"),
            )
        })
        .collect()
}

fn schedule_check(row: &ScheduleRow) -> Option<Check> {
    let name = &row.name;
    let (detail, fix) = if let Some(reason) = &row.paused {
        let fix = if is_unreadable(row) {
            format!("grusmi schedule remove {name}, then create it again")
        } else {
            format!("correct the cause, then grusmi schedule resume {name}")
        };
        (format!("paused: {reason}"), fix)
    } else {
        let run = row.last_failure()?;
        let reason = run.reason.iter().map(|reason| format!(": {reason}"));
        let detail = format!(
            "its run of {} {}{}",
            local_time(&run.due),
            run.state.label(),
            reason.collect::<String>()
        );
        let fix = match run.job {
            Some(job) => format!("grusmi job trace {}", job.0),
            None => format!("grusmi schedule show {name}"),
        };
        (detail, fix)
    };
    Some(bad(Health::Warn, format!("schedule {name}"), detail, fix))
}

pub fn sessions(rows: &[SessionRow]) -> Vec<Check> {
    rows.iter()
        .map(|row| {
            let name = format!("session {}", row.name);
            let account = printable(&row.signed_in.account.to_string());
            match &row.problem {
                None => ok(name, format!("signed in as {account}")),
                Some(problem) => bad(
                    Health::Fail,
                    name,
                    format!("ended: {}", printable(problem)),
                    start_command(&row.name),
                ),
            }
        })
        .collect()
}

pub fn schedules(rows: &[ScheduleRow]) -> Vec<Check> {
    let checks: Vec<Check> = rows.iter().filter_map(schedule_check).collect();
    if checks.is_empty() && !rows.is_empty() {
        return vec![ok("schedules", "none is paused and no last run failed")];
    }
    checks
}

pub fn disk(state_dir: &Path, free: Option<u64>) -> Check {
    let name = "disk";
    let shown = state_dir.display();
    let Some(free) = free else {
        return bad(
            Health::Warn,
            name,
            format!("cannot read the free space for {shown}"),
            "check that the disk is mounted",
        );
    };
    let detail = format!("{:.1} GB free for {shown}", free as f64 / 1e9);
    let status = match free {
        0..FULL_DISK => Health::Fail,
        FULL_DISK..LOW_DISK => Health::Warn,
        _ => return ok(name, detail),
    };
    bad(
        status,
        name,
        detail,
        "free some space: the log and jobs live there",
    )
}

fn correction(failure: &LaunchFailure) -> &'static str {
    let says = |text: &str| failure.reason.contains(text);
    match failure.layer {
        Layer::Protocol if says("os error 2)") => "install grusmi-launcher next to grusmid",
        Layer::ExecutableMemory if says("os error 13)") => "set vm.memfd_noexec to 0 or 1",
        Layer::ExecutableMemory if says("statically linked") => {
            "install a grusmi-launcher built for the musl target next to grusmid"
        }
        Layer::Filesystem if says("landlock") && says("os error 95)") => {
            "add landlock to lsm= in the kernel command line"
        }
        Layer::Filesystem if says("mount namespace") => {
            "allow unprivileged user namespaces, or enable landlock"
        }
        _ => "read the whole report with grusmid --check-host",
    }
}

pub fn isolation(report: &Result<HostReport, String>, is_needed: bool) -> Vec<Check> {
    let (layers, files) = ("isolation", "isolation files");
    let missing = |name: &str, detail: String, fix: &str| {
        let status = if is_needed {
            Health::Fail
        } else {
            Health::Warn
        };
        bad(status, name, detail, fix)
    };
    let report = match report {
        Ok(report) => report,
        Err(reason) => {
            return vec![bad(
                Health::Warn,
                layers,
                format!("cannot be measured: {reason}"),
                "install the same version of grusmi and grusmid, then restart the daemon",
            )];
        }
    };
    let mut working = Vec::new();
    let mut failures = Vec::new();
    for result in [&report.landlock, &report.mount_namespace] {
        match result {
            ProbeResult::Works { fence } => working.push(fence.label()),
            ProbeResult::Fails(failure) => failures.push(failure),
        }
    }
    if !working.is_empty() {
        return vec![
            ok(layers, "sealed memory, system calls, limits"),
            ok(files, working.join(", ")),
        ];
    }
    let earlier = failures
        .iter()
        .find(|failure| failure.layer != Layer::Filesystem);
    if let Some(failure) = earlier {
        let fix = correction(failure);
        let unknown = format!("not measured: {} fails first", failure.layer.label());
        return vec![
            missing(layers, failure.to_string(), fix),
            missing(files, unknown, fix),
        ];
    }
    let reasons: Vec<&str> = failures
        .iter()
        .map(|failure| failure.reason.as_str())
        .collect();
    let mut fixes: Vec<&str> = failures.iter().map(|failure| correction(failure)).collect();
    fixes.dedup();
    let fix = fixes.join("; or ");
    vec![
        missing(
            layers,
            "sealed memory; the system calls and limits were not reached".to_owned(),
            &fix,
        ),
        missing(files, reasons.join("; "), &fix),
    ]
}

pub fn server(node: &NodeManifest, survey: &Result<Survey, String>) -> Check {
    let name = format!("server of {}", node.name);
    let compare = format!("grusmi node draft {} --compare", node.name);
    let survey = match survey {
        Ok(survey) => survey,
        Err(reason) => {
            let fix = command_in(reason).unwrap_or_else(|| {
                let fix = if node.server_box.is_some() {
                    "check its image, its program and its folders, then try again"
                } else {
                    "check its address and its secret, then try again"
                };
                fix.to_owned()
            });
            return bad(
                Health::Warn,
                name,
                format!("its tools cannot be listed: {reason}"),
                fix,
            );
        }
    };
    let (mut blocked, mut reworded) = (Vec::new(), Vec::new());
    for op in &node.ops {
        match survey.standing_of(op) {
            Standing::Same => {}
            Standing::OtherText(_) => reworded.push(op.name.clone()),
            Standing::Changed(_) | Standing::Gone => blocked.push(op.name.clone()),
        }
    }
    if !blocked.is_empty() {
        let detail = format!(
            "it changed the tools of {}, and they are blocked",
            join_with(&blocked, "and")
        );
        return bad(Health::Fail, name, detail, compare);
    }
    let incomplete: Vec<String> = node
        .ops
        .iter()
        .map(|op| (op, survey.missing_in(op)))
        .filter(|(_, missing)| !missing.is_empty())
        .map(|(op, missing)| format!("{} does not send {}", op.name, missing_told(&missing)))
        .collect();
    if !incomplete.is_empty() {
        let detail = format!(
            "{}, which the server requires: every call fails",
            join_with(&incomplete, "and")
        );
        return bad(Health::Fail, name, detail, compare);
    }
    if !reworded.is_empty() {
        let detail = format!(
            "it changed the text of {}, and nothing else",
            join_with(&reworded, "and")
        );
        return bad(Health::Warn, name, detail, compare);
    }
    ok(name, "its tools are the approved ones")
}

async fn servers(socket: &Path) -> Vec<Check> {
    let Ok(view) = ask::<RegistryView>(socket, Call::Registry).await else {
        return Vec::new();
    };
    let mut checks = Vec::new();
    for entry in view.nodes.iter().filter(|entry| entry.degraded.is_none()) {
        let used = in_use(entry, &view.revoked).filter(|node| !node.ops.is_empty());
        if let Some(node) = used {
            let call = Call::NodeSurvey {
                manifest: Box::new(node.clone()),
                approve: None,
            };
            checks.push(server(node, &ask(socket, call).await));
        }
    }
    checks
}

fn command_check(command: &CommandReport) -> Check {
    let name = format!("command {}", command.name);
    if command.has_image {
        return ok(name, format!("its image {} is here", command.image));
    }
    bad(
        Health::Fail,
        name,
        format!(
            "not available: its image {} is not on this machine",
            command.image
        ),
        format!(
            "build or load that image, or write another id in [commands.{}] and restart the daemon",
            command.name
        ),
    )
}

fn box_check(trial: &BoxTrial, mode: Mode) -> Check {
    let name = "boxes";
    match trial {
        BoxTrial::Works => ok(name, "one started"),
        BoxTrial::Busy => ok(
            name,
            "not tried: every place of at_once is running a command",
        ),
        BoxTrial::Fails(reason) if mode == Mode::System && reason.contains("newuidmap") => bad(
            Health::Fail,
            name,
            "the system service cannot start boxes: it runs with NoNewPrivileges, which stops newuidmap",
            "use a daemon of your own for the programs that run commands: grusmi daemon start",
        ),
        BoxTrial::Fails(reason) => bad(
            Health::Fail,
            name,
            format!("none starts: {reason}"),
            "run podman info as the user of the daemon, then restart it; podman in [boxes] names the program",
        ),
    }
}

pub fn commands(report: &Result<CommandsReport, String>, mode: Mode) -> Vec<Check> {
    match report {
        Ok(report) => report
            .commands
            .iter()
            .map(command_check)
            .chain(report.boxes.iter().map(|trial| box_check(trial, mode)))
            .collect(),
        Err(reason) => vec![bad(
            Health::Warn,
            "commands",
            format!("cannot be measured: {reason}"),
            "install the same version of grusmi and grusmid, then restart the daemon",
        )],
    }
}

fn runs_commands(live: &Live) -> bool {
    live.nodes.iter().any(|node| node.name == RUN_NODE)
}

pub fn needs_a_fence(nodes: &[NodeState]) -> bool {
    nodes.iter().any(|node| node.is_fenced)
}

async fn read_config(
    program: Option<&Path>,
    locations: &Locations,
) -> Result<ConfigReport, String> {
    let config = &locations.config;
    let program = program.ok_or("grusmid is not next to grusmi nor in PATH")?;
    let mut command = Command::new(program);
    let file = if config.exists() {
        config
    } else {
        Path::new(NO_CONFIG)
    };
    command.arg("--check-config").arg("--config").arg(file);
    if locations.state_dir.is_dir() {
        command.current_dir(&locations.state_dir);
    }
    let output = command
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|error| format!("cannot run `{}`: {error}", program.display()))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("unexpected report from `{}`: {error}", program.display()))
}

struct Live {
    uid: Option<u32>,
    operators: Option<OperatorsReport>,
    taint: Vec<String>,
    nodes: Vec<NodeState>,
    shared_folders: Vec<(String, String)>,
    stale: Vec<(String, String)>,
    schedules: Vec<ScheduleRow>,
    sessions: Vec<SessionRow>,
}

async fn ask_daemon(client: &mut Client, state_dir: &Path) -> Result<Live, Failure> {
    let ps: PsResult = decode(request(client, Call::Ps).await?)?;
    let view: RegistryView = decode(request(client, Call::Registry).await?)?;
    let rows: Vec<ProgramRow> = decode(request(client, Call::Programs).await?)?;
    let schedules = decode(request(client, Call::Schedules).await?)?;
    let sessions = decode(request(client, Call::Sessions).await?)?;
    let used: Vec<NodeManifest> = view
        .nodes
        .iter()
        .filter_map(|entry| in_use(entry, &view.revoked).cloned())
        .collect();
    let nodes = view
        .nodes
        .into_iter()
        .map(|entry| {
            let online = ps
                .cores
                .iter()
                .find(|core| core.id.0 == entry.manifest.name)
                .map(|core| core.online);
            NodeState::of(entry, online, &view.revoked)
        })
        .collect();
    let stale = rows
        .into_iter()
        .filter(|row| row.state == ProgramState::Stale)
        .map(|row| (row.name, row.problem.unwrap_or_default()))
        .collect();
    Ok(Live {
        uid: ps.uid,
        operators: ps.operators,
        taint: ps.taint,
        nodes,
        shared_folders: shared_folders(&used, state_dir),
        stale,
        schedules,
        sessions,
    })
}

async fn look_at_daemon(socket: &Path, state_dir: &Path) -> (DaemonState, Option<Live>) {
    let asked = timeout(ANSWER_LIMIT, async {
        let mut client = match Client::connect(socket).await {
            Ok(client) => client,
            Err(ClientError::Denied(_)) => return Err(DaemonState::Denied),
            Err(_) => return Err(DaemonState::Stopped),
        };
        ask_daemon(&mut client, state_dir)
            .await
            .map_err(|failure| match failure.code {
                ErrorCode::SocketDenied => DaemonState::Denied,
                _ => DaemonState::Silent,
            })
    })
    .await;
    match asked {
        Ok(Ok(live)) => {
            let taint = live.taint.clone();
            (DaemonState::Running { taint }, Some(live))
        }
        Ok(Err(state)) => (state, None),
        Err(_) => (DaemonState::Silent, None),
    }
}

fn stale_on_disk(state_dir: &Path) -> Vec<(String, String)> {
    let mut stale: Vec<(String, String)> = fs::read_dir(state_dir.join("programs"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let file = entry.file_name().into_string().ok()?;
            let name = file.strip_suffix(".json")?;
            if name.ends_with(".allow") {
                return None;
            }
            let text = fs::read_to_string(entry.path()).ok()?;
            Some((name.to_owned(), Executable::from_json(&text).err()?))
        })
        .collect();
    stale.sort();
    stale
}

fn free_space(path: &Path) -> Option<u64> {
    let existing = path.ancestors().find(|ancestor| ancestor.exists())?;
    let stats = rustix::fs::statvfs(existing).ok()?;
    Some(stats.f_bavail.saturating_mul(stats.f_frsize))
}

async fn ask<T: DeserializeOwned>(socket: &Path, call: Call) -> Result<T, String> {
    let asked = async {
        let mut client = Client::connect(socket)
            .await
            .map_err(|error| error.to_string())?;
        let answer = client.call(call).await.map_err(|error| error.to_string())?;
        serde_json::from_value(answer).map_err(|error| format!("unexpected report: {error}"))
    };
    timeout(HOST_LIMIT, asked)
        .await
        .unwrap_or_else(|_| Err("the daemon does not answer".to_owned()))
}

async fn check_host(program: &Path) -> Result<HostReport, String> {
    let mut command = Command::new(program);
    command
        .arg("--check-host")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = timeout(HOST_LIMIT, command.output())
        .await
        .map_err(|_| "grusmid --check-host does not end".to_owned())?
        .map_err(|error| format!("cannot run `{}`: {error}", program.display()))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    serde_json::from_slice(&output.stdout).map_err(|error| format!("unexpected report: {error}"))
}

async fn examine(environment: &Environment, locations: &Locations, own: u32) -> Vec<Check> {
    let mut checks = match locations.mode {
        Mode::User => examine_own(locations, environment.daemon.as_deref(), own).await,
        Mode::System => examine_service(locations, own).await,
    };
    let others = environment.candidates().into_iter().filter(|socket| {
        !is_same_path(socket, &locations.socket) && reach(socket) == Reach::Answers
    });
    checks.extend(others.map(|other| other_daemon(&locations.socket, &other)));
    checks
}

fn live_mode(locations: &Locations, own: u32, live: Option<&Live>) -> Check {
    mode(
        locations.mode,
        own,
        live.and_then(|live| live.uid),
        live.and_then(|live| live.operators.as_ref()),
    )
}

async fn examine_service(locations: &Locations, own: u32) -> Vec<Check> {
    let (state, live) = look_at_daemon(&locations.socket, &locations.state_dir).await;
    let mut checks = vec![live_mode(locations, own, live.as_ref())];
    checks.extend(sockets(&[&locations.socket, &locations.api_socket]));
    checks.push(service(&state));
    if let Some(live) = live {
        let is_needed = needs_a_fence(&live.nodes);
        checks.extend(sessions(&live.sessions));
        checks.extend(live_nodes(&live.nodes).await);
        checks.extend(servers(&locations.socket).await);
        checks.extend(folders(&live.shared_folders));
        checks.extend(programs(&live.stale));
        checks.extend(schedules(&live.schedules));
        checks.extend(isolation(
            &ask(&locations.socket, Call::Isolation).await,
            is_needed,
        ));
        if runs_commands(&live) {
            let report = ask(&locations.socket, Call::Commands).await;
            checks.extend(commands(&report, Mode::System));
        }
    }
    checks.push(disk(&locations.state_dir, free_space(&locations.state_dir)));
    checks
}

async fn examine_own(locations: &Locations, program: Option<&Path>, own: u32) -> Vec<Check> {
    let report = read_config(program, locations).await;
    let (state, live) = look_at_daemon(&locations.socket, &locations.state_dir).await;
    let mut checks = vec![live_mode(locations, own, live.as_ref())];
    if program.is_some() {
        checks.push(configuration(
            &locations.config,
            locations.config.exists(),
            &report,
        ));
    }
    checks.extend(sockets(&[&locations.socket, &locations.api_socket]));
    checks.push(daemon(&state, program));
    if let Ok(report) = &report {
        checks.extend(secrets(&report.secrets, &locations.config));
    }
    match (&live, &report) {
        (Some(live), _) => {
            checks.extend(sessions(&live.sessions));
            checks.extend(live_nodes(&live.nodes).await);
            checks.extend(servers(&locations.socket).await);
            checks.extend(folders(&live.shared_folders));
        }
        (None, Ok(report)) => {
            checks.extend(planned_nodes(&report.nodes));
            checks.extend(folders(&report.shared_folders));
        }
        (None, Err(_)) => {}
    }
    let is_needed = match (&live, &report) {
        (Some(live), _) => needs_a_fence(&live.nodes),
        (None, Ok(report)) => report
            .nodes
            .iter()
            .any(|node| is_fenced(&node.driver, node.isolation)),
        (None, Err(_)) => false,
    };
    let has_commands = live.as_ref().is_some_and(runs_commands);
    let planned = live.as_ref().map(|live| schedules(&live.schedules));
    let stale = live.map_or_else(|| stale_on_disk(&locations.state_dir), |live| live.stale);
    checks.extend(programs(&stale));
    checks.extend(planned.unwrap_or_default());
    checks.push(disk(&locations.state_dir, free_space(&locations.state_dir)));
    match (&state, program) {
        (DaemonState::Running { .. }, _) => {
            checks.extend(isolation(
                &ask(&locations.socket, Call::Isolation).await,
                is_needed,
            ));
            if has_commands {
                let report = ask(&locations.socket, Call::Commands).await;
                checks.extend(commands(&report, Mode::User));
            }
        }
        (_, Some(program)) => checks.extend(isolation(&check_host(program).await, is_needed)),
        (_, None) => {}
    }
    checks
}

fn doctor_text(checks: &[Check]) -> String {
    let width = checks
        .iter()
        .map(|check| check.name.chars().count())
        .max()
        .unwrap_or(0);
    let mut lines = Vec::new();
    for check in checks {
        let row = format!(
            "{:<5} {:<width$}  {}",
            check.status.label(),
            check.name,
            check.detail
        );
        lines.push(printable(&row));
        if let Some(fix) = &check.fix {
            lines.push(printable(&format!("      fix: {fix}")));
        }
    }
    let count = |health| checks.iter().filter(|check| check.status == health).count();
    lines.push(match (count(Health::Fail), count(Health::Warn)) {
        (0, 0) => "everything is in order".to_owned(),
        (failed, warned) => format!("{failed} to correct, {warned} to look at"),
    });
    lines.join("\n")
}

pub(crate) async fn run(context: Context<'_>, out: &mut impl Write) -> Result<u8, Failure> {
    let locations = Locations::resolve(&context.environment, &context.socket)?;
    let json = context.json;
    let checks = examine(&context.environment, &locations, current_uid()?).await;
    let healthy = checks.iter().all(|check| check.status != Health::Fail);
    if json {
        print_value(out, json!({ "ok": healthy, "checks": checks }))?;
    } else {
        print_text(out, &doctor_text(&checks))?;
    }
    Ok(u8::from(!healthy))
}
