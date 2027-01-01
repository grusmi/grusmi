use std::num::NonZeroU64;
use std::path::PathBuf;

use clap::{ArgGroup, Args, Parser, Subcommand};

use crate::brief::LANGUAGE;
use crate::mcp::Allowed;
use crate::schedule::{NewSchedule, ScheduleCommand};
use crate::session::SessionCommand;
use crate::testing::FORMAT;

#[derive(Debug, Parser)]
#[command(
    name = "grusmi",
    version,
    about = "Control the Grusmi daemon",
    propagate_version = true,
    after_long_help = LANGUAGE
)]
pub struct Cli {
    #[arg(
        long,
        global = true,
        value_name = "PATH",
        help = "Control socket of grusmid; without it, GRUSMI_SOCKET, then the first that answers of $XDG_RUNTIME_DIR/grusmi/grusmi.sock and /run/grusmi/grusmi.sock"
    )]
    pub socket: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        help = "Print JSON with \"schema\": 1 instead of text, and never ask a question"
    )]
    pub json: bool,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    #[command(
        about = "Add a driver or a part written by someone else, after showing what it asks for",
        group = ArgGroup::new("what").required(true).args(["source", "locked"])
    )]
    Add {
        #[arg(
            value_name = "ADDRESS|FOLDER",
            help = "Address (https) of the release.json of one version, or a folder made by `grusmi pack`"
        )]
        source: Option<String>,
        #[arg(
            long,
            value_name = "HASH",
            help = "Approve the package if its files have this digest; needed without a terminal"
        )]
        digest: Option<String>,
        #[arg(
            long,
            conflicts_with_all = ["source", "digest"],
            help = "Bring exactly what the packages.lock of this folder says"
        )]
        locked: bool,
    },
    #[command(
        about = "Check a driver or a part and leave it ready to publish, without using the network"
    )]
    Pack {
        #[arg(
            value_name = "FOLDER",
            default_value = ".",
            help = "Folder with package.toml, LICENSE and the driver or the part"
        )]
        folder: PathBuf,
        #[arg(
            long,
            value_name = "DIR",
            default_value = "dist",
            help = "Folder to write; it must be empty, not exist or come from an earlier pack"
        )]
        out: PathBuf,
    },
    #[command(about = "Run a program and follow it live; its result goes to stdout")]
    Run {
        #[arg(
            value_name = "PROGRAM",
            help = "Installed program name, or a source file or folder to install first (a path with `/` or ending in .grus or .g)"
        )]
        program: String,
        #[arg(
            long = "input",
            value_name = "KEY=VALUE",
            help = "Value of one input of the program; repeat it for each input"
        )]
        inputs: Vec<String>,
        #[arg(
            long = "confidential",
            value_name = "KEY",
            help = "Input to keep confidential although the program makes it public; repeat it for each one"
        )]
        confidential: Vec<String>,
        #[arg(
            long,
            value_name = "HASH",
            help = "Run only this digest; with a file, approve its install if it has this digest"
        )]
        digest: Option<String>,
        #[arg(
            long,
            value_name = "ID",
            help = "Idempotency key: running again with the same id returns the same job"
        )]
        request_id: Option<String>,
        #[arg(long, help = "Print the job number and exit instead of following it")]
        detach: bool,
    },
    #[command(
        about = "Test programs on the kernel with fixed replies, without a daemon or a model",
        after_long_help = FORMAT
    )]
    Test {
        #[arg(
            value_name = "PATH",
            default_value = ".",
            help = "Program (.grus or .g), or folder to search for programs"
        )]
        paths: Vec<PathBuf>,
        #[arg(
            long,
            value_name = "TEXT",
            help = "Run only the cases with this text in their name"
        )]
        case: Option<String>,
    },
    #[command(about = "Install, inspect, schedule, remove and allow programs")]
    Program {
        #[command(subcommand)]
        command: ProgramCommand,
    },
    #[command(about = "List, inspect, pause, resume and remove schedules")]
    Schedule {
        #[command(subcommand)]
        command: ScheduleCommand,
    },
    #[command(about = "Follow, inspect and stop jobs")]
    Job {
        #[command(subcommand)]
        command: JobCommand,
    },
    #[command(about = "Install, inspect, approve, revoke and remove drivers")]
    Driver {
        #[command(subcommand)]
        command: DriverCommand,
    },
    #[command(about = "Add, inspect, approve, deny and remove nodes")]
    Node {
        #[command(subcommand)]
        command: NodeCommand,
    },
    #[command(about = "Sign in to the servers that ask for a person, and close those sessions")]
    Session {
        #[command(subcommand)]
        command: SessionCommand,
    },
    #[command(about = "Read the notes that programs keep")]
    Memory {
        #[command(subcommand)]
        command: MemoryCommand,
    },
    #[command(about = "List the jobs, cores, processes and resources (alias of `grusmi job list`)")]
    Ps,
    #[command(
        about = "Follow one job, or every job without a number (alias of `grusmi job watch`)"
    )]
    Watch {
        #[arg(help = "Job to follow; without it, follow the events of every job")]
        job: Option<u64>,
    },
    #[command(about = "Start, stop and inspect the daemon of this user")]
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
    #[command(about = "Check the configuration, daemon, nodes, disk and sandbox of this machine")]
    Doctor,
    #[command(about = "Print a short manual of grusmi for an agent")]
    AgentBrief,
    #[command(about = "Serve Grusmi to an agent over MCP, on stdin and stdout")]
    Mcp {
        #[arg(
            long,
            value_name = "WHAT",
            value_delimiter = ',',
            help = "Let the agent answer in your name; without it, it can only ask you. Repeat it or separate with commas"
        )]
        allow: Vec<Allowed>,
    },
    #[command(
        about = "List what waits for a person: questions, approvals and installs",
        args_conflicts_with_subcommands = true
    )]
    Inbox {
        #[command(subcommand)]
        command: Option<InboxCommand>,
    },
}

#[derive(Debug, Subcommand)]
pub enum DaemonCommand {
    #[command(about = "Start grusmid in the background, with a default configuration if none")]
    Start,
    #[command(about = "Stop the daemon that grusmi daemon start left running")]
    Stop,
    #[command(about = "Show the process, paths, nodes and jobs of the daemon")]
    Status,
    #[command(
        about = "Write the files that install grusmid as a system service with its own user; it changes nothing by itself"
    )]
    SystemFiles {
        #[arg(
            long,
            value_name = "DIR",
            help = "Folder to write the files in; it must be empty or not exist"
        )]
        out: PathBuf,
        #[arg(
            long = "operator",
            value_name = "USER",
            help = "User who may use grusmi with that daemon; repeat it for each one; without it, the current user"
        )]
        operators: Vec<String>,
        #[arg(
            long = "credential",
            value_name = "NAME",
            help = "Secret the service receives as an encrypted systemd credential; repeat it for each one"
        )]
        credentials: Vec<String>,
    },
    #[command(
        about = "Write the files that let the system daemon use a folder of yours; it changes nothing by itself"
    )]
    Share {
        #[arg(help = "Folder to share; it must be yours and not your whole home")]
        folder: PathBuf,
        #[arg(
            long,
            value_name = "NODE",
            help = "Name of its file node: programs use it as <node>.read, <node>.write and <node>.list"
        )]
        name: String,
        #[arg(
            long,
            value_name = "DIR",
            help = "Folder to write the files in; it must be empty or not exist"
        )]
        out: PathBuf,
        #[arg(long, help = "Let the daemon read the folder and never write in it")]
        read_only: bool,
    },
    #[command(about = "Print the end of the daemon's log")]
    Logs {
        #[arg(
            long,
            default_value_t = 50,
            value_name = "N",
            help = "How many lines to print"
        )]
        lines: usize,
    },
}

#[derive(Debug, Subcommand)]
pub enum InboxCommand {
    #[command(about = "Answer one entry of the inbox; on a terminal, show it and ask")]
    Answer {
        #[arg(help = "Entry to answer, as `grusmi inbox` prints it")]
        id: String,
        #[arg(
            help = "Reply to a question; it is confidential without --public",
            conflicts_with_all = ["approve", "deny", "digest"]
        )]
        text: Option<String>,
        #[arg(
            long,
            conflicts_with_all = ["approve", "deny", "digest"],
            help = "The reply is not confidential: the program may send it out and use a public core"
        )]
        public: bool,
        #[arg(
            long,
            conflicts_with_all = ["deny", "digest"],
            help = "Approve the action a job is waiting on"
        )]
        approve: bool,
        #[arg(
            long,
            conflicts_with = "digest",
            help = "Deny the action or the install"
        )]
        deny: bool,
        #[arg(
            long,
            value_name = "HASH",
            help = "Approve the install if its content has this digest"
        )]
        digest: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProgramCommand {
    #[command(about = "Compile and install a program, approving it in the same step")]
    Install {
        #[arg(
            value_name = "FILE",
            help = "Program source (.grus or .g), or the folder of a program in parts"
        )]
        file: PathBuf,
        #[arg(
            long,
            value_name = "HASH",
            help = "Approve the install if the program has this digest; needed without a terminal"
        )]
        digest: Option<String>,
        #[arg(
            long,
            conflicts_with = "digest",
            help = "Show what the install would ask for, without installing anything"
        )]
        dry_run: bool,
    },
    #[command(about = "List the programs with their state, scopes and clients")]
    List,
    #[command(about = "Show a program, its scopes and any version waiting for approval")]
    Show {
        #[arg(help = "Program name")]
        name: String,
    },
    #[command(about = "Run an installed program on its own, again and again, at the times you say")]
    Schedule(NewSchedule),
    #[command(about = "Remove a program, its clients and its pending request")]
    Remove {
        #[arg(help = "Program name")]
        name: String,
    },
    #[command(
        about = "Let a client of the API run a program, or only read its interface",
        group = ArgGroup::new("client").required(true).multiple(true).args(["exe", "uid"])
    )]
    Allow {
        #[arg(help = "Program name")]
        name: String,
        #[arg(
            long,
            value_name = "PATH",
            help = "Executable of the client; without it, every executable of --uid"
        )]
        exe: Option<PathBuf>,
        #[arg(
            long,
            value_name = "UID",
            help = "User id of the client; without it, the current user"
        )]
        uid: Option<u32>,
        #[arg(
            long,
            help = "Only let the client describe the program, without running it"
        )]
        read: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum JobCommand {
    #[command(about = "List the jobs, cores, processes and resources")]
    List,
    #[command(about = "Follow one job until it ends, or the events of every job")]
    Watch {
        #[arg(help = "Job to follow; without it, follow the events of every job")]
        job: Option<u64>,
    },
    #[command(about = "Tell what a job did, instruction by instruction")]
    Trace {
        #[arg(help = "Job to trace")]
        job: u64,
        #[arg(
            long,
            help = "Print the log lines (WAL) as they are; the only output without \"schema\""
        )]
        raw: bool,
    },
    #[command(about = "Wait for a job and print its result; the summary goes to stderr")]
    Output {
        #[arg(help = "Job whose result to print")]
        job: u64,
    },
    #[command(about = "Stop a job")]
    Kill {
        #[arg(help = "Job to stop")]
        job: u64,
    },
}

#[derive(Debug, Subcommand)]
pub enum MemoryCommand {
    #[command(about = "List the notes that programs keep")]
    List {
        #[arg(
            long,
            value_name = "NAME",
            help = "Only the notes of this program; it may be removed already"
        )]
        program: Option<String>,
    },
    #[command(about = "Print a whole note")]
    Show {
        #[arg(help = "Note id, with or without the `note:` prefix")]
        id: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum DriverCommand {
    #[command(about = "Install a driver package, approving it in the same step")]
    Install {
        #[arg(help = "Directory of the driver package (with driver.toml)")]
        dir: PathBuf,
        #[arg(
            long,
            value_name = "HASH",
            help = "Approve the install if the package has this digest; needed without a terminal"
        )]
        digest: Option<String>,
    },
    #[command(about = "List the built-in and installed drivers")]
    List,
    #[command(about = "Show a driver, its operations and its files")]
    Show {
        #[arg(help = "Driver name")]
        name: String,
    },
    #[command(about = "Remove an installed driver that no node uses")]
    Remove {
        #[arg(help = "Driver name")]
        name: String,
    },
    #[command(about = "Approve the pending request of a driver")]
    Approve {
        #[arg(help = "Driver name")]
        name: String,
        #[arg(
            long,
            value_name = "HASH",
            help = "Digest to approve; required without a terminal"
        )]
        digest: Option<String>,
    },
    #[command(about = "Revoke a digest of a driver or a node")]
    Revoke {
        #[arg(help = "Digest to revoke (64 hexadecimal characters)")]
        digest: String,
    },
}

#[derive(Debug, Args)]
pub struct NewNode {
    #[arg(help = "Name of the node, which names its operations")]
    pub name: String,
    #[arg(
        long,
        value_name = "URL",
        group = "server",
        conflicts_with = "compare",
        help = "Address of the server"
    )]
    pub mcp: Option<String>,
    #[arg(
        long,
        value_name = "IMAGE",
        group = "server",
        conflicts_with = "compare",
        requires = "run",
        help = "Id of the local image of a server that runs in a box, as in sha256:<64 digits>"
    )]
    pub mcp_box: Option<String>,
    #[arg(
        long,
        value_name = "PROGRAM",
        requires = "mcp_box",
        conflicts_with = "mcp",
        help = "Program of the image that serves, with its words: \"stock-mcp /data\""
    )]
    pub run: Option<String>,
    #[arg(
        long = "folder",
        value_name = "FOLDER",
        requires = "mcp_box",
        conflicts_with = "mcp",
        help = "Folder that the box reads, at /data: ~/papers, ~/papers:/data or ~/papers:/data:change; repeat it for several"
    )]
    pub folders: Vec<String>,
    #[arg(
        long,
        value_name = "MIB",
        requires = "mcp_box",
        conflicts_with = "mcp",
        help = "Most memory of the box: 256 without it"
    )]
    pub memory_mb: Option<NonZeroU64>,
    #[arg(
        long = "tool",
        value_name = "TOOL",
        requires = "server",
        help = "Write an operation for this tool; repeat it for several. Without it, list them all"
    )]
    pub tools: Vec<String>,
    #[arg(
        long,
        value_name = "NAME",
        requires = "mcp",
        conflicts_with = "mcp_box",
        help = "Secret of daemon.toml to send as the key"
    )]
    pub secret: Option<String>,
    #[arg(
        long,
        value_name = "NAME",
        requires = "mcp",
        conflicts_with_all = ["mcp_box", "secret"],
        help = "Session to use as the key, from grusmi session start"
    )]
    pub session: Option<String>,
    #[arg(
        long = "header",
        value_name = "NAME: VALUE",
        requires = "mcp",
        conflicts_with = "mcp_box",
        help = "Fixed header to send in every call"
    )]
    pub headers: Vec<String>,
    #[arg(
        long,
        value_name = "RULE",
        requires = "mcp",
        conflicts_with = "mcp_box",
        help = "Network rule of the node, as in tools.lan:8080/private"
    )]
    pub network: Vec<String>,
    #[arg(
        long,
        value_name = "FILE",
        requires = "mcp",
        conflicts_with = "mcp_box",
        help = "Certificate authority of the server, if it has its own"
    )]
    pub ca_file: Option<PathBuf>,
    #[arg(
        long,
        help = "Compare a node you already have with what its server says now"
    )]
    pub compare: bool,
    #[arg(
        long,
        conflicts_with_all = ["server", "compare", "digest"],
        help = "Write a node you already have as a simulated one, for the file of cases of grusmi test"
    )]
    pub cases: bool,
    #[arg(
        long,
        value_name = "HASH",
        help = "Accept giving the server a secret or a private address, or running its image; needed without a terminal"
    )]
    pub digest: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum NodeCommand {
    #[command(about = "Add a node from its manifest file (TOML), approving it in the same step")]
    Add {
        #[arg(value_name = "FILE", help = "Node manifest in TOML")]
        file: PathBuf,
        #[arg(
            long,
            value_name = "HASH",
            help = "Approve the node if its manifest has this digest; needed without a terminal"
        )]
        digest: Option<String>,
    },
    #[command(
        about = "Ask an MCP server for its tools and write a node to correct; it installs nothing"
    )]
    Draft(Box<NewNode>),
    #[command(about = "List the nodes with their state")]
    List,
    #[command(about = "Show a node's manifest and state")]
    Show {
        #[arg(help = "Node name")]
        name: String,
    },
    #[command(about = "Remove a node added with grusmi")]
    Remove {
        #[arg(help = "Node name")]
        name: String,
    },
    #[command(about = "Approve the pending request of a node")]
    Approve {
        #[arg(help = "Node name")]
        name: String,
        #[arg(
            long,
            value_name = "HASH",
            help = "Digest to approve; required without a terminal"
        )]
        digest: Option<String>,
    },
    #[command(about = "Deny the pending request of a node")]
    Deny {
        #[arg(help = "Node name")]
        name: String,
    },
}
