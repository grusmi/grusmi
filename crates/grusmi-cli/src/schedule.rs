use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::Path;

use clap::{Args, Subcommand};
use grusmi_abi::control::Call;
use grusmi_abi::schedule::{ScheduleAdded, ScheduleRow, ScheduleRun};
use serde_json::json;

use crate::client::Client;
use crate::context::Context;
use crate::error::{ErrorCode, Failure};
use crate::live::printable;
use crate::output::{print_text, print_value};
use crate::reading::{read_data, read_input};
use crate::render::table;
use crate::run::{parse_inputs, parse_pairs};
use crate::{decode, request};

const NOTHING: &str = "-";
const STANDARD_INPUT: &str = "-";
const MINUTES: usize = "2026-12-29 06:00".len();
const SECONDS: usize = "2026-12-29 06:00:00".len();

#[derive(Debug, Args)]
pub struct NewSchedule {
    #[arg(value_name = "PROGRAM", help = "Installed program name")]
    pub program: String,
    #[arg(
        long,
        value_name = "WHEN",
        help = "`15 minutes`, `2 hours`, `hour :30`, `day 06:00`, `weekday 06:00`, `monday 06:00` or `month 1 06:00`"
    )]
    pub every: String,
    #[arg(
        long,
        value_name = "NAME",
        help = "Name of the schedule; without it, the name of the program"
    )]
    pub name: Option<String>,
    #[arg(
        long,
        value_name = "ZONE",
        help = "Time zone, such as America/Lima; without it, the one of this machine"
    )]
    pub zone: Option<String>,
    #[arg(
        long = "input",
        value_name = "KEY=VALUE",
        help = "Value of one input of the program, saved for every run; repeat it for each input"
    )]
    pub inputs: Vec<String>,
    #[arg(
        long = "input-file",
        value_name = "KEY=PATH",
        help = "Value of one input read from a file, or from the standard input with KEY=-, to keep it out of the command line; one line break at its end is dropped"
    )]
    pub input_files: Vec<String>,
}

impl NewSchedule {
    fn files(&self) -> Result<BTreeMap<String, String>, Failure> {
        let written = parse_inputs(&self.inputs)?;
        let files = parse_pairs("--input-file", &self.input_files)?;
        if let Some(name) = files.keys().find(|name| written.contains_key(*name)) {
            return Err(Failure::usage(format!("input `{name}` is given twice")));
        }
        let piped = files.values().filter(|path| *path == STANDARD_INPUT);
        if piped.count() > 1 {
            return Err(Failure::usage(
                "only one input can come from the standard input",
            ));
        }
        Ok(files)
    }

    pub(crate) fn check(&self) -> Result<(), Failure> {
        self.files().map(drop)
    }

    fn arguments(&self, input: &mut dyn BufRead) -> Result<BTreeMap<String, String>, Failure> {
        let mut arguments = parse_inputs(&self.inputs)?;
        for (name, path) in self.files()? {
            arguments.insert(name, read_value(&path, input)?);
        }
        Ok(arguments)
    }
}

fn read_value(path: &str, input: &mut dyn BufRead) -> Result<String, Failure> {
    let text = if path == STANDARD_INPUT {
        read_input(input)
            .map_err(|error| Failure::usage(format!("cannot read the standard input: {error}")))?
    } else {
        read_data(Path::new(path))?
    };
    let line = text.strip_suffix('\n').unwrap_or(&text);
    Ok(line.strip_suffix('\r').unwrap_or(line).to_owned())
}

#[derive(Debug, Subcommand)]
pub enum ScheduleCommand {
    #[command(about = "List the schedules with their next and last runs")]
    List,
    #[command(about = "Show a schedule and its last 20 runs")]
    Show {
        #[arg(help = "Schedule name")]
        name: String,
    },
    #[command(about = "Stop launching a schedule until it is resumed")]
    Pause {
        #[arg(help = "Schedule name")]
        name: String,
    },
    #[command(about = "Launch a paused schedule again from its next time")]
    Resume {
        #[arg(help = "Schedule name")]
        name: String,
    },
    #[command(about = "Remove a schedule; the jobs it launched are kept")]
    Remove {
        #[arg(help = "Schedule name")]
        name: String,
    },
}

pub(crate) async fn add(
    new: NewSchedule,
    context: Context<'_>,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let call = Call::ScheduleAdd {
        arguments: new.arguments(context.input)?,
        program: new.program,
        every: new.every,
        name: new.name,
        zone: new.zone,
    };
    let mut client = Client::connect(&context.socket).await?;
    let added: ScheduleAdded = decode(request(&mut client, call).await?)?;
    if context.json {
        print_value(
            out,
            json!({ "schedule": added.schedule, "notes": added.notes }),
        )?;
        return Ok(0);
    }
    let row = &added.schedule;
    let mut lines = vec![format!("schedule {} created: {}", row.name, what(row))];
    lines.extend(next_run(row));
    lines.extend(added.notes.iter().map(|note| format!("note: {note}")));
    lines.push(format!("next: grusmi schedule show {}", row.name));
    print_text(out, &lines.join("\n"))?;
    Ok(0)
}

pub(crate) async fn run(
    command: ScheduleCommand,
    socket: &Path,
    json: bool,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let mut client = Client::connect(socket).await?;
    match command {
        ScheduleCommand::List => {
            let rows = rows(&mut client).await?;
            if json {
                print_value(out, json!({ "schedules": rows }))?;
            } else {
                print_text(out, &schedules_table(&rows))?;
            }
        }
        ScheduleCommand::Show { name } => {
            let rows = rows(&mut client).await?;
            let row = rows.into_iter().find(|row| row.name == name);
            let row = row.ok_or_else(|| {
                Failure::new(
                    ErrorCode::NotFound,
                    format!("there is no schedule `{name}`"),
                )
            })?;
            print_row(&row, &schedule_text(&row), json, out)?;
        }
        ScheduleCommand::Pause { name } => {
            let call = Call::SchedulePause { name };
            let row: ScheduleRow = decode(request(&mut client, call).await?)?;
            let name = &row.name;
            let text = format!("schedule {name} paused\nnext: grusmi schedule resume {name}");
            print_row(&row, &text, json, out)?;
        }
        ScheduleCommand::Resume { name } => {
            let call = Call::ScheduleResume { name };
            let row: ScheduleRow = decode(request(&mut client, call).await?)?;
            let mut lines = vec![format!("schedule {} resumed", row.name)];
            lines.extend(next_run(&row));
            print_row(&row, &lines.join("\n"), json, out)?;
        }
        ScheduleCommand::Remove { name } => {
            request(&mut client, Call::ScheduleRemove { name: name.clone() }).await?;
            if json {
                let removed = json!({ "kind": "schedule", "name": name });
                print_value(out, json!({ "removed": removed }))?;
            } else {
                print_text(out, &format!("schedule {name} removed"))?;
            }
        }
    }
    Ok(0)
}

fn print_row(
    row: &ScheduleRow,
    text: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    if json {
        print_value(out, json!({ "schedule": row }))
    } else {
        print_text(out, text)
    }
}

async fn rows(client: &mut Client) -> Result<Vec<ScheduleRow>, Failure> {
    decode(request(client, Call::Schedules).await?)
}

pub(crate) fn local_time(written: &str) -> String {
    let time: String = written.chars().take(SECONDS).collect();
    let time = time.replace('T', " ");
    match time.strip_suffix(":00") {
        Some(minutes) if minutes.len() == MINUTES => minutes.to_owned(),
        _ => time,
    }
}

fn what(row: &ScheduleRow) -> String {
    format!("{}, every {} ({})", row.program, row.every, row.zone)
}

fn next_run(row: &ScheduleRow) -> Option<String> {
    let next = row.next.as_deref()?;
    Some(format!("next run {}", local_time(next)))
}

fn last_run(run: &ScheduleRun) -> String {
    format!("{} {}", local_time(&run.due), run.state.label())
}

fn schedules_table(rows: &[ScheduleRow]) -> String {
    if rows.is_empty() {
        return "no schedules".to_owned();
    }
    let body: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            let next = row.next.as_deref().map(local_time);
            vec![
                row.name.clone(),
                row.program.clone(),
                row.every.clone(),
                row.zone.clone(),
                next.unwrap_or_else(|| "paused".to_owned()),
                row.runs.last().map_or(NOTHING.to_owned(), last_run),
            ]
        })
        .collect();
    let headers = ["NAME", "PROGRAM", "EVERY", "ZONE", "NEXT", "LAST"];
    let mut lines = vec![table(&headers, &body)];
    lines.extend(rows.iter().filter_map(|row| {
        let reason = row.paused.as_deref()?;
        Some(format!("{}: {}", printable(&row.name), printable(reason)))
    }));
    lines.join("\n")
}

fn runs_table(runs: &[ScheduleRun]) -> String {
    let body: Vec<Vec<String>> = runs
        .iter()
        .rev()
        .map(|run| {
            let job = run.job.map(|job| job.0.to_string());
            vec![
                local_time(&run.due),
                run.state.label().to_owned(),
                job.unwrap_or_else(|| NOTHING.to_owned()),
                run.reason.clone().unwrap_or_else(|| NOTHING.to_owned()),
            ]
        })
        .collect();
    table(&["DUE", "STATE", "JOB", "REASON"], &body)
}

pub(crate) fn is_unreadable(row: &ScheduleRow) -> bool {
    row.program.is_empty()
}

fn next_step(row: &ScheduleRow) -> Option<String> {
    let name = &row.name;
    if is_unreadable(row) {
        return Some(format!("next: grusmi schedule remove {name}"));
    }
    if row.paused.is_some() {
        return Some(format!("next: grusmi schedule resume {name}"));
    }
    let job = row.last_failure()?.job?;
    Some(format!("next: grusmi job trace {}", job.0))
}

fn schedule_text(row: &ScheduleRow) -> String {
    let mut lines = vec![if is_unreadable(row) {
        format!("schedule {}", row.name)
    } else {
        format!("schedule {}: {}", row.name, what(row))
    }];
    lines.extend(
        row.paused
            .iter()
            .map(|reason| format!("paused: {}", printable(reason))),
    );
    lines.extend(next_run(row));
    if !row.inputs.is_empty() {
        let names = row.inputs.join(", ");
        lines.push(format!("saved inputs, not shown: {names}"));
    }
    lines.push(if row.runs.is_empty() {
        "no runs yet".to_owned()
    } else {
        runs_table(&row.runs)
    });
    lines.extend(next_step(row));
    lines.join("\n")
}
