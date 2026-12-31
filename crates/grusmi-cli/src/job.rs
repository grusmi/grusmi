use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use grusmi_abi::control::{Call, JobSummary, PsResult};
use grusmi_abi::{JobId, LineTable, LogLine};
use serde_json::{Value, json};

use crate::cli::JobCommand;
use crate::client::{Attached, Client};
use crate::context::Display;
use crate::error::{ErrorCode, Failure};
use crate::live::{JobView, printable, rich_lines};
use crate::output::{flat, print_json, print_result, print_text, print_value, written};
use crate::prompt::Dialog;
use crate::render::{blocked_code, exit_code, ps_table, result_of, summary_text, watch_line};
use crate::screen::{Redraw, Size, fitted};
use crate::story::{story, story_lines};
use crate::{decode, request};

const TICK: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Show {
    Json,
    Plain,
    Rich { color: bool, size: Size },
}

impl Show {
    pub(crate) fn of(terminal: bool, display: Display) -> Show {
        if terminal {
            Show::Rich {
                color: display.color,
                size: display.size,
            }
        } else {
            Show::Plain
        }
    }
}

pub(crate) fn code_of(summary: &JobSummary) -> Value {
    json!(blocked_code(summary).map(ErrorCode::as_str))
}

pub(crate) async fn run(
    command: JobCommand,
    socket: &Path,
    json: bool,
    display: Display,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<u8, Failure> {
    let show = if json {
        Show::Json
    } else {
        Show::of(display.stdout, display)
    };
    let mut client = Client::connect(socket).await?;
    match command {
        JobCommand::List => {
            let result: PsResult = decode(request(&mut client, Call::Ps).await?)?;
            if json {
                print_json(out, flat(&result)?)?;
            } else {
                print_text(out, &ps_table(&result))?;
            }
            Ok(0)
        }
        JobCommand::Watch { job: Some(job) } => watch_one(&mut client, JobId(job), show, out).await,
        JobCommand::Watch { job: None } => watch_all(&mut client, json, out).await,
        JobCommand::Trace { job, raw } => {
            let lines: Vec<LogLine> =
                decode(request(&mut client, Call::Trace { job: JobId(job) }).await?)?;
            if raw {
                for line in &lines {
                    let text = serde_json::to_string(line)
                        .map_err(|error| Failure::daemon(error.to_string()))?;
                    print_result(out, &text, display.terminal)?;
                }
            } else if json {
                let table = LineTable::of_job(&lines, JobId(job));
                for entry in story(&lines, JobId(job)) {
                    let mut object = flat(&entry)?;
                    object.insert("job".to_owned(), json!(job));
                    let place = entry.line().and_then(|line| table.place(line));
                    object.extend(place.map(|place| ("place".to_owned(), json!(place))));
                    print_json(out, object)?;
                }
            } else {
                let table = LineTable::of_job(&lines, JobId(job));
                for line in story_lines(&story(&lines, JobId(job)), &table) {
                    print_text(out, &line)?;
                }
            }
            Ok(0)
        }
        JobCommand::Output { job } => {
            let value = client.attach(JobId(job), |_| {}).await?;
            let summary: JobSummary = decode(value)?;
            if json {
                print_value(
                    out,
                    json!({ "summary": summary, "code": code_of(&summary) }),
                )?;
            } else {
                if let Some(output) = result_of(&summary) {
                    print_result(out, output, display.terminal)?;
                }
                print_text(err, &summary_text(&summary))?;
            }
            Ok(exit_code(&summary))
        }
        JobCommand::Kill { job } => {
            request(&mut client, Call::Kill { job: JobId(job) }).await?;
            if json {
                print_value(out, json!({ "killed": job }))?;
            } else {
                print_text(out, &format!("job {job} killed"))?;
            }
            Ok(0)
        }
    }
}

pub(crate) async fn follow(
    client: &mut Client,
    job: JobId,
    program: &str,
    show: Show,
    mut dialog: Option<Dialog<'_>>,
    out: &mut impl Write,
) -> Result<JobSummary, Failure> {
    let id = client.start_attach(job).await?;
    let mut view = JobView::new(job, program);
    let mut screen = Redraw::new(out);
    let started = Instant::now();
    let mut ticker = tokio::time::interval(TICK);
    let mut frame: u64 = 0;
    let ticking = matches!(show, Show::Rich { .. }) || dialog.is_some();
    loop {
        let finished = tokio::select! {
            next = client.next_attached(id) => match next? {
                Attached::Event(placed) => {
                    view.locate(&placed);
                    let event = &placed.event;
                    view.apply(event);
                    if let Some(dialog) = &mut dialog {
                        dialog.notice(event);
                    }
                    match show {
                        Show::Json => print_json(screen.out(), flat(&placed)?)?,
                        Show::Plain => {
                            if let Some(line) = view.plain(event) {
                                print_text(screen.out(), &line)?;
                            }
                        }
                        Show::Rich { .. } => {}
                    }
                    None
                }
                Attached::Done(value) => {
                    let summary: JobSummary = decode(value)?;
                    view.finish(&summary);
                    Some(summary)
                }
            },
            _ = ticker.tick(), if ticking => {
                frame += 1;
                if let Some(dialog) = &mut dialog
                    && let Some(id) = dialog.tick(screen.out()).await?
                {
                    view.answered(&id);
                }
                None
            }
        };
        let held = dialog.as_ref().is_some_and(Dialog::holds_the_screen);
        if held && finished.is_some() {
            print_text(screen.out(), "")?;
        }
        if let Show::Rich { color, size } = show
            && (!held || finished.is_some())
        {
            let lines = rich_lines(&view, frame, started.elapsed(), color, size.width);
            let lines = match finished {
                Some(_) => lines,
                None => fitted(lines, size.height),
            };
            written(screen.draw(&lines))?;
        }
        if let Some(summary) = finished {
            written(screen.keep())?;
            return Ok(summary);
        }
        if let Some(dialog) = dialog.as_mut().filter(|dialog| dialog.must_ask()) {
            written(screen.keep())?;
            dialog.ask(screen.out())?;
        }
    }
}

async fn watch_one(
    client: &mut Client,
    job: JobId,
    show: Show,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let summary = follow(client, job, "", show, None, out).await?;
    if show == Show::Json {
        print_value(
            out,
            json!({ "summary": summary, "code": code_of(&summary) }),
        )?;
    } else {
        print_text(out, &summary_text(&summary))?;
    }
    Ok(exit_code(&summary))
}

async fn watch_all(client: &mut Client, json: bool, out: &mut impl Write) -> Result<u8, Failure> {
    let mut failed = Ok(());
    client
        .watch(|event| {
            failed = if json {
                flat(event).and_then(|object| print_json(out, object))
            } else {
                print_text(out, &printable(&watch_line(event)))
            };
            failed.is_ok()
        })
        .await?;
    failed?;
    Ok(0)
}
