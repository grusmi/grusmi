mod add;
mod approval;
mod brief;
mod callback;
mod cli;
mod client;
mod context;
mod daemon;
pub mod doctor;
mod draft;
mod error;
mod fitting;
mod folder;
mod inbox;
mod install;
mod job;
mod live;
mod local;
mod locations;
mod mcp;
mod memory;
mod output;
mod pack;
mod package;
mod program;
mod prompt;
mod reading;
mod registry;
mod render;
mod run;
mod schedule;
mod screen;
mod session;
mod share;
mod source;
mod story;
mod system;
mod testing;

use std::io::Write;

use clap::CommandFactory;
use grusmi_abi::control::Call;
use grusmi_abi::registry::RequestKind;
use serde_json::Value;

pub use approval::{
    Seen, program_approval_view, seen_in_the_inbox, seen_in_the_list, seen_on_install,
};
pub use brief::agent_brief;
pub use callback::{Door, Doorman};
pub use cli::{
    Cli, Command, DaemonCommand, DriverCommand, InboxCommand, JobCommand, MemoryCommand,
    NodeCommand, ProgramCommand,
};
pub use client::{Attached, Client, ClientError, dial};
pub use context::{Context, Display, Downloads, Environment, Reach, discover, reach, socket_for};
pub use daemon::default_config;
pub use draft::{Drafted, case_section, compared, drafted, node_file, suggested_class, tools_text};
pub use error::{ErrorCode, Failure};
pub use fitting::ScreenLine;
pub use live::{ActionLog, Items, JobView, Row, RowState, plain_line, rich_lines};
pub use locations::{Locations, Mode, find_daemon};
pub use mcp::{Allowed, McpServer};
pub use output::{SCHEMA, print_json};
pub use package::read_package;
pub use prompt::{Answers, TerminalAnswers, Typed};
pub use render::{
    driver_approval_view, driver_text, event_line, exit_code, node_approval_view, node_diff,
    node_text, note_text, notes_table, program_text, programs_table, ps_table, summary_text,
    trace_line, watch_line,
};
pub use schedule::{NewSchedule, ScheduleCommand};
pub use screen::{Redraw, Size, fitted, size_of};
pub use session::{NewSession, SessionCommand, granted_text, offer_text, session_text};
pub use share::{ShareFile, SharePlan, share_files};
pub use story::{Entry, story, story_lines};
pub use system::{Binary, SystemFile, SystemPlan, system_files, user_name};

pub(crate) fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, Failure> {
    serde_json::from_value(value)
        .map_err(|error| Failure::daemon(format!("unexpected answer from grusmid: {error}")))
}

pub(crate) async fn request(client: &mut Client, call: Call) -> Result<Value, Failure> {
    Ok(client.call(call).await?)
}

pub fn check_local(command: &Command, json: bool, terminal: bool) -> Result<(), Failure> {
    let interactive = terminal && !json;
    match command {
        Command::Add { source, .. } => add::check(source.as_deref()),
        Command::Run {
            program, inputs, ..
        } => run::check(program, inputs),
        Command::Program {
            command: ProgramCommand::Install { file, .. },
        } => folder::read_program(file).map(drop),
        Command::Program {
            command: ProgramCommand::Allow { exe: Some(exe), .. },
        } => program::executable_path(exe).map(drop),
        Command::Program {
            command: ProgramCommand::Schedule(new),
        } => new.check(),
        Command::Driver {
            command: DriverCommand::Install { dir, .. },
        } => package::read_package(dir).map(drop),
        Command::Node {
            command: NodeCommand::Add { file, .. },
        } => registry::read_manifest(file).map(drop),
        Command::Driver {
            command: DriverCommand::Approve { digest, .. },
        } => registry::needs_digest(RequestKind::Driver, interactive, digest.as_deref()),
        Command::Node {
            command: NodeCommand::Approve { digest, .. },
        } => registry::needs_digest(RequestKind::Node, interactive, digest.as_deref()),
        Command::Session { command } => command.check(interactive),
        _ => Ok(()),
    }
}

pub async fn execute(
    command: Command,
    context: Context<'_>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<u8, Failure> {
    let display = context.display;
    match command {
        Command::Add {
            source,
            digest,
            locked: _,
        } => add::run(source.as_deref(), digest, context, out).await,
        Command::Pack { folder, out: into } => {
            pack::run(&folder, &into, context.json, context.width(), out)
        }
        Command::Run {
            program,
            inputs,
            confidential,
            digest,
            request_id,
            detach,
        } => {
            let request = run::RunRequest {
                program,
                inputs,
                confidential,
                digest,
                request_id,
                detach,
            };
            run::run(request, context, out, err).await
        }
        Command::Test { paths, case } => testing::run(&paths, case.as_deref(), context.json, out),
        Command::Program { command } => program::run(command, context, out).await,
        Command::Schedule { command } => {
            schedule::run(command, &context.socket, context.json, out).await
        }
        Command::Job { command } => {
            job::run(command, &context.socket, context.json, display, out, err).await
        }
        Command::Ps => {
            let command = JobCommand::List;
            job::run(command, &context.socket, context.json, display, out, err).await
        }
        Command::Watch { job } => {
            let command = JobCommand::Watch { job };
            job::run(command, &context.socket, context.json, display, out, err).await
        }
        Command::Memory { command } => {
            memory::run(
                command,
                &context.socket,
                context.json,
                display.terminal,
                out,
            )
            .await
        }
        Command::Driver { command } => registry::driver(command, context, out).await,
        Command::Node { command } => registry::node(command, context, out, err).await,
        Command::Session { command } => session::run(command, context, out).await,
        Command::Daemon { command } => daemon::run(command, context, out).await,
        Command::Doctor => doctor::run(context, out).await,
        Command::AgentBrief => brief::run(&Cli::command(), context.json, out),
        Command::Mcp { allow } => {
            let input = tokio::io::BufReader::new(tokio::io::stdin());
            McpServer::new(context.environment, allow)
                .serve(input, out)
                .await
        }
        Command::Inbox { command } => inbox::run(command, context, out).await,
    }
}
