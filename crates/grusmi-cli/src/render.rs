use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::bridge::{NodeOp, hints_told};
use grusmi_abi::control::{
    Client, CoreRow, JobEvent, JobRow, JobStatus, JobSummary, NoteRow, ProgramRow, ProgramState,
    PsResult, WatchEvent,
};
use grusmi_abi::device::{Manifest, OpSpec};
use grusmi_abi::inbox::{approval_id, question_id, question_text};
use grusmi_abi::registry::{DriverEntry, DriverState, NodeEntry, ProcessView, Request};
use grusmi_abi::wording::Foreign;
use grusmi_abi::{BlockCause, JobId, LogLine, Permission, join_with};

use crate::approval::{below, seen_in_the_list};
use crate::error::ErrorCode;
use crate::fitting::{ScreenLine, fitted};
use crate::inbox::{approval_command, of_item, question_command};
use crate::live::printable;
use crate::local::box_lines;
use grusmi_abi::network::network_rules;
use grusmi_abi::review::{ModelStep, Review, Through};
use grusmi_abi::{Confidentiality, CoreProperties, CoreSize, FileFence, NodeManifest};
use serde::Serialize;

pub fn exit_code(summary: &JobSummary) -> u8 {
    match summary.status {
        JobStatus::Done => 0,
        _ => blocked_code(summary).map_or(1, ErrorCode::exit),
    }
}

pub(crate) fn result_of(summary: &JobSummary) -> Option<&str> {
    summary
        .output
        .as_deref()
        .filter(|_| summary.status == JobStatus::Done)
}

fn page(lines: &[String]) -> String {
    let lines: Vec<String> = lines.iter().map(|line| printable(line)).collect();
    lines.join("\n")
}

pub(crate) fn blocked_code(summary: &JobSummary) -> Option<ErrorCode> {
    if summary.status != JobStatus::Failed || summary.blocked.is_empty() {
        return None;
    }
    let scoped = summary
        .blocked
        .iter()
        .any(|block| block.block.cause == BlockCause::Scope);
    Some(if scoped {
        ErrorCode::Scope
    } else {
        ErrorCode::Blocked
    })
}

fn kilo(tokens: u64) -> String {
    if tokens < 1_000 {
        tokens.to_string()
    } else {
        format!("{}k", tokens / 1_000)
    }
}

fn tokens(row: &JobRow) -> String {
    let Some(budget) = row.budget else {
        return row.tokens.to_string();
    };
    let mark = if row.warned { "!" } else { "" };
    format!("{}/{}{mark}", kilo(row.tokens), kilo(budget.hard_tokens))
}

fn cost(micros: u64) -> String {
    if micros == 0 {
        return "-".to_owned();
    }
    format!("{:.3}", micros as f64 / 1_000_000.0)
}

fn age(millis: u64) -> String {
    let seconds = millis / 1_000;
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3_600 => format!("{}m", seconds / 60),
        _ => format!("{}h", seconds / 3_600),
    }
}

struct Line<'a> {
    job: &'a str,
    state: &'a str,
    age: &'a str,
    tokens: &'a str,
    calls: &'a str,
    cost: &'a str,
    faults: &'a str,
    core: &'a str,
    title: &'a str,
}

fn row_line(line: &Line<'_>) -> String {
    printable(&format!(
        "{:<5} {:<10} {:>5} {:>10} {:>6} {:>7} {:>7} {:<14} {}",
        line.job,
        line.state,
        line.age,
        line.tokens,
        line.calls,
        line.cost,
        line.faults,
        line.core,
        line.title
    ))
}

fn job_list(jobs: &[JobId]) -> String {
    if jobs.is_empty() {
        return "-".to_owned();
    }
    jobs.iter()
        .map(|job| job.0.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

fn processes_table(result: &PsResult) -> String {
    let mut table = format!(
        "{:<5} {:<5} {:<5} {:<8} {:<10} {:<12} {:>8}",
        "PID", "PPID", "JOB", "KIND", "STATE", "PROGRAM", "TOKENS"
    );
    for process in &result.processes {
        let ppid = process
            .ppid
            .map_or_else(|| "-".to_owned(), |ppid| ppid.0.to_string());
        table.push('\n');
        table.push_str(&printable(&format!(
            "{:<5} {:<5} {:<5} {:<8} {:<10} {:<12} {:>8}",
            process.pid.0,
            ppid,
            process.job.0,
            process.kind,
            process.state,
            process.program.as_deref().unwrap_or("-"),
            process.tokens
        )));
    }
    table
}

fn cores_table(cores: &[CoreRow]) -> String {
    let mut table = format!(
        "{:<14} {:<6} {:<8} {:<5} {:>8} INPUT",
        "CORE", "SIZE", "STATE", "LOAD", "CONTEXT"
    );
    for core in cores {
        let size = match core.size {
            CoreSize::Small => "small",
            CoreSize::Large => "large",
        };
        let state = if core.online { "online" } else { "offline" };
        table.push_str(&format!(
            "\n{:<14} {:<6} {:<8} {:<5} {:>8} {}",
            core.id.0,
            size,
            state,
            format!("{}/{}", core.in_flight, core.concurrency),
            core.context_window,
            core.input_cost
        ));
    }
    table
}

pub fn ps_table(result: &PsResult) -> String {
    let mut table = jobs_table(result);
    if !result.taint.is_empty() {
        table.push_str(&format!("\n\ntaint: {}", result.taint.join(", ")));
    }
    if !result.cores.is_empty() {
        table.push_str("\n\n");
        table.push_str(&cores_table(&result.cores));
    }
    if !result.processes.is_empty() {
        table.push_str("\n\n");
        table.push_str(&processes_table(result));
    }
    if !result.resources.is_empty() {
        table.push_str(&format!("\n\n{:<14} {:<10} WAITERS", "LOCK", "HOLDERS"));
        for resource in &result.resources {
            table.push_str(&format!(
                "\n{:<14} {:<10} {}",
                resource.class,
                job_list(&resource.holders),
                job_list(&resource.waiters)
            ));
        }
    }
    table
}

fn faults(row: &JobRow) -> String {
    if row.faults == 0 {
        return "-".to_owned();
    }
    format!("{}/{}", row.faults, row.turns)
}

fn jobs_table(result: &PsResult) -> String {
    let rows = &result.jobs;
    if rows.is_empty() {
        return "no jobs".to_owned();
    }
    let mut table = row_line(&Line {
        job: "JOB",
        state: "STATE",
        age: "AGE",
        tokens: "TOKENS",
        calls: "CALLS",
        cost: "COST",
        faults: "FAULTS",
        core: "CORE",
        title: "TITLE",
    });
    for row in rows {
        let core = row.core.as_ref().map_or("-", |core| core.0.as_str());
        table.push('\n');
        table.push_str(&row_line(&Line {
            job: &row.job.0.to_string(),
            state: &row.state,
            age: &age(row.age_ms),
            tokens: &tokens(row),
            calls: &row.calls.to_string(),
            cost: &cost(row.cost_micros),
            faults: &faults(row),
            core,
            title: &row.title,
        }));
        if let Some(question) = &row.question {
            table.push_str(&format!("\n      asks: {}", printable(question)));
        }
    }
    table
}

pub fn watch_line(event: &WatchEvent) -> String {
    match event {
        WatchEvent::Admitted { job, title } => format!("job {} admitted: {title}", job.0),
        WatchEvent::Question {
            job,
            pid,
            item,
            question,
            public_only,
        } => format!(
            "job {}{} asks: {} (answer with: {})",
            job.0,
            of_item(*item),
            question_text(question, *public_only),
            question_command(&question_id(*job, *pid, question), *public_only)
        ),
        WatchEvent::Suspended { job, pid } => {
            format!("job {} suspended (process {})", job.0, pid.0)
        }
        WatchEvent::Resumed { job, pid } => format!("job {} resumed (process {})", job.0, pid.0),
        WatchEvent::BudgetWarned { job } => {
            format!("job {} crossed its soft token budget", job.0)
        }
        WatchEvent::Stalled { job, pid } => format!("job {} stalled (process {})", job.0, pid.0),
        WatchEvent::Approval {
            job,
            pid,
            item,
            request,
            call,
        } => format!(
            "job {}{} needs approval: {request} (answer with: {})",
            job.0,
            of_item(*item),
            approval_command(&approval_id(*job, *pid, request, call))
        ),
        WatchEvent::Leak { job, tool } => {
            format!("job {} blocked a leak through {tool}", job.0)
        }
        WatchEvent::Finished {
            job,
            ok,
            tokens,
            calls,
            cost_micros,
        } => {
            let verdict = if *ok { "ok" } else { "failed" };
            let mut line = format!(
                "job {} finished {verdict}, {} tokens, {calls} calls",
                job.0,
                kilo(*tokens)
            );
            if *cost_micros > 0 {
                line.push_str(&format!(", {}", cost(*cost_micros)));
            }
            line
        }
    }
}

pub fn event_line(event: &JobEvent) -> String {
    match event {
        JobEvent::TurnStarted { core, .. } => format!("turn started on {}", core.0),
        JobEvent::ToolStarted { tool, .. } => format!("tool {tool} started"),
        JobEvent::ToolFinished { tool, .. } => format!("tool {tool} finished"),
        JobEvent::Approval {
            job,
            pid,
            item,
            request,
            call,
            ..
        } => format!(
            "approval needed{}: {request} (answer with: {})",
            of_item(*item).trim_end_matches(','),
            approval_command(&approval_id(*job, *pid, request, call))
        ),
        JobEvent::Question {
            job,
            pid,
            item,
            question,
            public_only,
        } => format!(
            "question{}: {} (answer with: {})",
            of_item(*item).trim_end_matches(','),
            question_text(question, *public_only),
            question_command(&question_id(*job, *pid, question), *public_only)
        ),
        JobEvent::Resolved { id, .. } => format!("{id} no longer waits for an answer"),
        JobEvent::InstructionStarted { .. }
        | JobEvent::LoopAdvanced { .. }
        | JobEvent::InstructionEnded { .. }
        | JobEvent::ScopeDenied { .. }
        | JobEvent::Blocked { .. }
        | JobEvent::ActionStarted { .. }
        | JobEvent::ActionEnded { .. }
        | JobEvent::Migrated { .. }
        | JobEvent::Told { .. }
        | JobEvent::ServerStartedAgain { .. } => crate::live::plain_line(event),
    }
}

pub fn summary_text(summary: &JobSummary) -> String {
    let status = match summary.status {
        JobStatus::Done => "done",
        JobStatus::Failed => "failed",
        JobStatus::Killed => "killed",
        JobStatus::Lost => "lost",
    };
    let reason = summary
        .failure
        .as_ref()
        .map(|reason| format!("reason: {}\n", printable(reason)))
        .unwrap_or_default();
    let blocked: String = summary
        .blocked
        .iter()
        .filter(|_| summary.status == JobStatus::Failed)
        .map(|block| format!("blocked: {}\n", printable(&block.block.describe())))
        .collect();
    format!(
        "job {}: {status}\n{reason}{blocked}files: {}",
        summary.job.0, summary.dir
    )
}

fn json<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

pub fn trace_line(line: &LogLine) -> String {
    match line {
        LogLine::Header { kind, .. } => format!("{:>9} header {kind:?}", ""),
        LogLine::Input { ts, input } => format!("{:>9} input  {}", ts.0, json(input)),
        LogLine::Output { ts, output } => format!("{:>9} output {}", ts.0, json(output)),
        LogLine::Trace { ts, event } => format!("{:>9} trace  {}", ts.0, json(event)),
        LogLine::Invoked {
            ts,
            pid,
            turn,
            core,
            digest,
        } => format!(
            "{:>9} invoke process {} turn {} on {} ({digest:016x})",
            ts.0, pid.0, turn.0, core.0
        ),
    }
}

fn note_owner(row: &NoteRow) -> String {
    row.owner
        .map_or_else(|| "unknown".to_owned(), |uid| format!("uid {uid}"))
}

pub fn notes_table(rows: &[NoteRow]) -> String {
    if rows.is_empty() {
        return "no notes".to_owned();
    }
    let owners: Vec<String> = rows.iter().map(note_owner).collect();
    let widest = |title: &str, lengths: &mut dyn Iterator<Item = usize>| {
        lengths.max().unwrap_or_default().max(title.len())
    };
    let owner_width = widest("OWNER", &mut owners.iter().map(String::len));
    let width = widest("PROGRAM", &mut rows.iter().map(|row| row.program.len()));
    let mut table = format!(
        "{:<6} {:<4} {:<owner_width$} {:<width$} TEXT",
        "NOTE", "JOB", "OWNER", "PROGRAM"
    );
    for (row, owner) in rows.iter().zip(&owners) {
        table.push_str(&format!(
            "\n{:<6} {:<4} {:<owner_width$} {:<width$} {}",
            row.id,
            row.job.0,
            owner,
            row.program,
            row.text.lines().next().unwrap_or_default()
        ));
    }
    table
}

pub fn note_text(row: &NoteRow) -> String {
    let mut header = format!(
        "note:{} of {} in program {}, from job {}, process {}",
        row.id,
        note_owner(row),
        row.program,
        row.job.0,
        row.pid.0
    );
    if let Some(old) = &row.replaces {
        header.push_str(&format!(", replaces note:{old}"));
    }
    format!("{header}\n{}", row.text)
}

fn short(digest: &str) -> &str {
    &digest[..12.min(digest.len())]
}

fn clients(allowed: &[Client]) -> Vec<String> {
    allowed
        .iter()
        .map(|client| match &client.exe {
            Some(exe) => format!("{}:{exe}", client.uid),
            None => client.uid.to_string(),
        })
        .collect()
}

fn permitted(row: &ProgramRow) -> Vec<String> {
    let readers = clients(&row.readers)
        .into_iter()
        .map(|client| format!("{client} (describe)"));
    clients(&row.allowed).into_iter().chain(readers).collect()
}

fn joined(items: &[String]) -> String {
    if items.is_empty() {
        "-".to_owned()
    } else {
        items.join(", ")
    }
}

pub fn programs_table(rows: &[ProgramRow]) -> String {
    if rows.is_empty() {
        return "no programs installed".to_owned();
    }
    let body: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            let digest = if row.digest.is_empty() {
                "-".to_owned()
            } else {
                short(&row.digest).to_owned()
            };
            vec![
                row.name.clone(),
                row.state.label().to_owned(),
                digest,
                joined(&row.can),
                joined(&permitted(row)),
            ]
        })
        .collect();
    let mut text = table(&["NAME", "STATE", "DIGEST", "CAN", "ALLOWED"], &body);
    for row in rows {
        if let Some(problem) = &row.problem {
            text.push_str(&format!(
                "\n{}: {} (grusmi program install <file.grus>)",
                printable(&row.name),
                printable(problem)
            ));
        }
    }
    text
}

pub(crate) type LinePlaces = BTreeMap<u32, String>;

pub(crate) fn places_of(review: Option<&Review>) -> LinePlaces {
    review
        .map(|review| review.places.clone())
        .unwrap_or_default()
}

fn place_list(lines: &[u32], places: &LinePlaces) -> Option<String> {
    if places.is_empty() {
        return line_list(lines);
    }
    let mut named: Vec<String> = Vec::new();
    for line in lines {
        let place = places.get(line).cloned();
        let place = place.unwrap_or_else(|| format!("line {line}"));
        if !named.contains(&place) {
            named.push(place);
        }
    }
    (!named.is_empty()).then(|| named.join(", "))
}

fn line_list(lines: &[u32]) -> Option<String> {
    let numbers: Vec<String> = lines.iter().map(ToString::to_string).collect();
    let word = match lines.len() {
        0 => return None,
        1 => "line",
        _ => "lines",
    };
    Some(format!("{word} {}", numbers.join(", ")))
}

fn used_in(all: &[u32], repeats: &[u32], places: &LinePlaces) -> Option<String> {
    let lines = place_list(all, places)?;
    let Some(repeated) = place_list(repeats, places) else {
        return Some(lines);
    };
    let verb = match repeats.len() {
        1 => "repeats",
        _ => "repeat",
    };
    Some(if repeats == all {
        format!("{lines}, which {verb} for each item")
    } else {
        format!("{lines}; {repeated} {verb} for each item")
    })
}

fn lines_of(permissions: &[Permission], can: &str, places: &LinePlaces) -> Option<String> {
    let known = permissions
        .iter()
        .find(|permission| permission.can == can)?;
    used_in(&known.lines, &known.repeats, places)
}

pub(crate) fn permission_lines(
    can: &[String],
    permissions: &[Permission],
    places: &LinePlaces,
) -> Vec<String> {
    let shown: Vec<String> = can.iter().map(|can| printable(can)).collect();
    let width = shown.iter().map(String::len).max().unwrap_or(0);
    shown
        .iter()
        .zip(can)
        .map(|(shown, can)| match lines_of(permissions, can, places) {
            Some(lines) => format!("{shown:<width$}  {lines}"),
            None => shown.clone(),
        })
        .collect()
}

pub(crate) fn permission_list(
    can: &[String],
    permissions: &[Permission],
    places: &LinePlaces,
) -> String {
    can.iter()
        .map(|can| match lines_of(permissions, can, places) {
            Some(lines) => format!("{can} ({lines})"),
            None => can.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn permission_block(can: &[String], permissions: &[Permission]) -> Vec<String> {
    if can.is_empty() {
        return vec!["    (none)".to_owned()];
    }
    permission_lines(can, permissions, &LinePlaces::new())
        .iter()
        .map(|line| format!("    {line}"))
        .collect()
}

fn reviewed_lines(review: &Review, lines: &[u32]) -> String {
    used_in(lines, &review.repeated(lines), &review.places).unwrap_or_default()
}

fn aligned(rows: Vec<(String, String, String)>) -> Vec<String> {
    let widest = |cell: fn(&(String, String, String)) -> &String| {
        let lengths = rows.iter().map(|row| cell(row).chars().count());
        lengths.max().unwrap_or(0)
    };
    let (first, second) = (widest(|row| &row.0), widest(|row| &row.1));
    rows.iter()
        .map(|(tag, text, lines)| {
            let row = format!("    {tag:<first$}  {text:<second$}  {lines}");
            row.trim_end().to_owned()
        })
        .collect()
}

pub(crate) fn action_lines(review: &Review) -> Vec<String> {
    if review.actions.is_empty() {
        return vec!["  does: nothing outside the program".to_owned()];
    }
    let rows = review
        .actions
        .iter()
        .map(|action| {
            (
                action.class_label().to_owned(),
                printable(&action.deed()),
                reviewed_lines(review, &action.lines),
            )
        })
        .collect();
    let loops = review.sending.iter().map(|sending| {
        format!(
            "    the loop of {} {}",
            review.label(sending.line),
            printable(&sending.label())
        )
    });
    let mut lines = vec!["  does:".to_owned()];
    lines.extend(aligned(rows));
    lines.extend(loops);
    let totals = review.totals.iter();
    lines.extend(totals.map(|total| format!("    in one run: {}", printable(&total.label()))));
    lines
}

pub(crate) fn through_lines(review: &Review) -> Vec<String> {
    let accounts: Vec<&Through> = review
        .nodes
        .iter()
        .filter(|through| through.is_an_account())
        .collect();
    if accounts.is_empty() {
        return Vec::new();
    }
    let widest = accounts.iter().map(|through| through.node.len()).max();
    let widest = widest.unwrap_or(0);
    let rows = accounts.iter().map(|through| {
        let identity = printable(&through.identity.to_string());
        format!("    {:<widest$}  {identity}", printable(&through.node))
    });
    std::iter::once("  through:".to_owned())
        .chain(rows)
        .collect()
}

pub(crate) fn copy_lines(review: &Review) -> Vec<String> {
    if review.copies.is_empty() {
        return Vec::new();
    }
    let rows = review
        .copies
        .iter()
        .map(|copy| {
            (
                "copy".to_owned(),
                format!("{} {}", printable(&copy.name), printable(&copy.origin())),
                reviewed_lines(review, &copy.lines),
            )
        })
        .collect();
    [vec!["  copies:".to_owned()], aligned(rows)].concat()
}

pub(crate) fn command_lines(review: &Review) -> Vec<String> {
    if review.commands.is_empty() {
        return Vec::new();
    }
    let rows = review
        .commands
        .iter()
        .map(|command| {
            (
                printable(&command.op),
                printable(&command.terms),
                String::new(),
            )
        })
        .collect();
    [
        vec!["  runs in a box without network:".to_owned()],
        aligned(rows),
        review
            .box_warnings()
            .iter()
            .map(|warning| format!("    warning: {}", printable(warning)))
            .collect(),
    ]
    .concat()
}

pub(crate) fn input_lines(review: &Review) -> Vec<String> {
    if review.public_inputs.is_empty() {
        return Vec::new();
    }
    vec![format!(
        "  public inputs: {}",
        review.public_inputs.join(", ")
    )]
}

pub(crate) fn flow_lines(review: &Review) -> Vec<String> {
    let title = if review.flows.is_empty() {
        "  data that leaves: none"
    } else if review.confidential_destinations().is_empty() {
        "  data that leaves: none confidential"
    } else {
        "  data that leaves:"
    };
    let rows = review
        .flows
        .iter()
        .map(|flow| {
            (
                flow.level_label().to_owned(),
                printable(&flow.told()),
                reviewed_lines(review, &flow.lines),
            )
        })
        .collect();
    let tags = review.flows.iter().map(|flow| flow.level_label().len());
    let hang = " ".repeat(tags.max().unwrap_or(0) + 6);
    let mut lines = vec![title.to_owned()];
    for (row, flow) in aligned(rows).into_iter().zip(&review.flows) {
        lines.push(row);
        let shares = flow.shares.iter();
        lines.extend(shares.map(|share| format!("{hang}allowed by: {share}")));
    }
    let unused = review.unused_shares.iter();
    lines.extend(unused.map(|share| format!("    nothing uses: {share}")));
    lines.extend(
        review
            .warnings()
            .iter()
            .map(|warning| format!("    warning: {warning}")),
    );
    lines
}

const MOST_ROWS_THAT_THINK: usize = 3;

fn only_thinks(model: &ModelStep) -> bool {
    model.agent.is_none() && model.tools.is_empty() && !model.can_send
}

fn label_of_models(review: &Review, models: &[ModelStep]) -> String {
    let [first, .., last] = models else {
        let label = models.first().map(|model| review.label(model.line));
        let label = label.unwrap_or_default();
        return if review.places.is_empty() {
            label
        } else {
            format!("at {label}")
        };
    };
    if review.places.is_empty() {
        return format!("lines {} to {}", first.line, last.line);
    }
    format!(
        "at {} to {}",
        review.label(first.line),
        review.label(last.line)
    )
}

pub(crate) fn model_lines(review: &Review) -> Vec<String> {
    if review.models.is_empty() {
        return vec!["  models: none".to_owned()];
    }
    let repeats = |model: &ModelStep| !review.repeated(&[model.line]).is_empty();
    let models: Vec<&[ModelStep]> = review
        .models
        .chunk_by(|one, next| {
            only_thinks(one) && only_thinks(next) && repeats(one) == repeats(next)
        })
        .flat_map(|models| {
            let at_once = if models.len() > MOST_ROWS_THAT_THINK {
                models.len()
            } else {
                1
            };
            models.chunks(at_once)
        })
        .collect();
    let labels: Vec<String> = models
        .iter()
        .map(|models| label_of_models(review, models))
        .collect();
    let widest = labels.iter().map(String::len).max().unwrap_or(0);
    let mut lines = vec!["  models:".to_owned()];
    for (label, models) in labels.iter().zip(models) {
        let Some(model) = models.first() else {
            continue;
        };
        let (work, often) = match (models.len(), repeats(model)) {
            (1, false) => (model.work(), ""),
            (1, true) => (model.work(), ", repeats for each item"),
            (count, false) => (format!("only think, {count} in all"), ""),
            (count, true) => (
                format!("only think, {count} in all"),
                ", repeat for each item",
            ),
        };
        lines.push(format!("    {label:<widest$}  {work}{often}"));
        if model.can_send {
            let messages = model
                .messages()
                .map(|messages| format!(": {}", printable(&messages)))
                .unwrap_or_default();
            lines.push(format!(
                "    warning: {} can send data out by its own choice{messages}",
                review.label(model.line)
            ));
        }
    }
    lines
}

pub(crate) fn what_goes_through(foreign: &Foreign) -> String {
    let braced = |names: &[String]| {
        let names: Vec<String> = names.iter().map(|name| format!("{{{name}}}")).collect();
        join_with(&names, "and")
    };
    let gets = match foreign.gets.as_slice() {
        [] => "gets nothing".to_owned(),
        names => format!("gets {}", braced(names)),
    };
    let gives = match &foreign.gives {
        Some(name) => format!("gives {}", braced(std::slice::from_ref(name))),
        None => "gives nothing back".to_owned(),
    };
    format!("  by {}: {gets}, {gives}", foreign.file)
}

pub(crate) fn allow_lines(review: &Review) -> Vec<String> {
    let allows: Vec<String> = review
        .by_others
        .iter()
        .flat_map(|foreign| &foreign.allows)
        .map(|allow| format!("    {}", printable(allow)))
        .collect();
    if allows.is_empty() {
        return allows;
    }
    [vec!["  allowed to parts by others:".to_owned()], allows].concat()
}

fn program_lines(
    header: String,
    row: &ProgramRow,
    approved: Option<&ProgramRow>,
    width: Option<usize>,
) -> Vec<String> {
    let mut summary = vec![ScreenLine::own(header)];
    let problem = row.problem.iter();
    summary.extend(problem.map(|problem| ScreenLine::own(format!("  problem: {problem}"))));
    if row.state == ProgramState::Stale {
        return fitted(&summary, width);
    }
    summary.push(ScreenLine::own(format!("  digest: {}", row.digest)));
    let seen = seen_in_the_list(row, approved);
    summary.extend(seen.summary());
    if row.state == ProgramState::Approved {
        let allowed = joined(&clients(&row.allowed));
        summary.push(ScreenLine::own(format!("  allowed: {allowed}")));
        if !row.readers.is_empty() {
            let readers = joined(&clients(&row.readers));
            summary.push(ScreenLine::own(format!("  readers: {readers}")));
        }
    }
    fitted(&below(seen.texts(), summary), width)
}

pub fn program_text(
    program: Option<&ProgramRow>,
    pending: Option<&ProgramRow>,
    width: Option<usize>,
) -> String {
    let approved = program.filter(|row| row.state == ProgramState::Approved);
    let known = program.map(|row| {
        let header = format!("program {} ({})", row.name, row.state.label());
        program_lines(header, row, None, width)
    });
    let waiting = pending.map(|row| {
        let header = match program {
            None => format!("program {} (pending approval)", row.name),
            Some(_) => "version waiting for approval:".to_owned(),
        };
        program_lines(header, row, approved, width)
    });
    let rows: Vec<String> = known
        .into_iter()
        .chain(waiting)
        .map(|lines| lines.join("\n"))
        .collect();
    rows.join("\n\n")
}

pub(crate) fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|row| row.iter().map(|cell| printable(cell)).collect())
        .collect();
    let widths: Vec<usize> = headers
        .iter()
        .enumerate()
        .map(|(column, header)| {
            rows.iter()
                .map(|row| row.get(column).map_or(0, String::len))
                .chain([header.len()])
                .max()
                .unwrap_or(0)
        })
        .collect();
    let line = |cells: Vec<&str>| {
        cells
            .iter()
            .zip(&widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_owned()
    };
    let mut lines = vec![line(headers.to_vec())];
    lines.extend(
        rows.iter()
            .map(|row| line(row.iter().map(String::as_str).collect())),
    );
    lines.join("\n")
}

fn flatten(prefix: &str, value: &serde_json::Value, out: &mut BTreeMap<String, serde_json::Value>) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, inner) in map {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten(&path, inner, out);
            }
        }
        other => {
            out.insert(prefix.to_owned(), other.clone());
        }
    }
}

fn shown(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => format!("{text:?}"),
        other => other.to_string(),
    }
}

fn diff_values(old: &serde_json::Value, new: &serde_json::Value) -> Vec<String> {
    let mut before = BTreeMap::new();
    let mut after = BTreeMap::new();
    flatten("", old, &mut before);
    flatten("", new, &mut after);
    let mut lines = Vec::new();
    let paths: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    for path in paths {
        match (before.get(path), after.get(path)) {
            (Some(old), Some(new)) if old == new => {}
            (Some(serde_json::Value::Array(old)), Some(serde_json::Value::Array(new))) => {
                for item in old.iter().filter(|item| !new.contains(item)) {
                    lines.push(format!("- {path}: {}", shown(item)));
                }
                for item in new.iter().filter(|item| !old.contains(item)) {
                    lines.push(format!("+ {path}: {}", shown(item)));
                }
            }
            (Some(old), Some(new)) => {
                lines.push(format!("~ {path}: {} -> {}", shown(old), shown(new)));
            }
            (Some(old), None) => lines.push(format!("- {path}: {}", shown(old))),
            (None, Some(new)) => lines.push(format!("+ {path}: {}", shown(new))),
            (None, None) => {}
        }
    }
    lines
}

pub fn node_diff(old: &NodeManifest, new: &NodeManifest) -> Vec<String> {
    let bare = |node: &NodeManifest| {
        let bare = NodeManifest {
            signed_in: None,
            ..node.clone()
        };
        serde_json::to_value(bare).unwrap_or_default()
    };
    let mut lines = diff_values(&bare(old), &bare(new));
    lines.extend(match (&old.signed_in, &new.signed_in) {
        (Some(before), Some(now)) => now
            .changes_since(before)
            .iter()
            .map(|change| format!("~ {change}"))
            .collect(),
        (None, Some(now)) => vec![format!("+ it signs in as {now}")],
        (Some(before), None) => vec![format!("- it signed in as {before}")],
        (None, None) => Vec::new(),
    });
    lines
}

fn session_lines(node: &NodeManifest) -> Vec<String> {
    let Some(name) = &node.session else {
        return Vec::new();
    };
    let mut lines = vec![format!("  session:             {name}")];
    match &node.signed_in {
        Some(signed_in) => lines.extend([
            format!("  account:             {}", signed_in.account),
            format!("  issuer:              {}", signed_in.issuer),
            format!("  permissions:         {}", signed_in.permissions()),
        ]),
        None => lines.push("  account:             nobody signed in yet".to_owned()),
    }
    lines
}

fn listed(items: &[String]) -> String {
    if items.is_empty() {
        "(none)".to_owned()
    } else {
        items.join(", ")
    }
}

fn network_text(node: &NodeManifest) -> String {
    let network = match network_rules(node) {
        Ok(network) => network,
        Err(reason) => return format!("{} (invalid: {reason})", listed(&node.network)),
    };
    let rules: Vec<String> = network
        .rules
        .iter()
        .map(|rule| {
            let mark = if rule.private { " (private)" } else { "" };
            format!("{}:{}{mark}", rule.host, rule.port)
        })
        .collect();
    let origin = network
        .derived_from
        .map(|setting| format!(" (from {setting})"))
        .unwrap_or_default();
    format!("{}{origin}", listed(&rules))
}

fn confidentiality_label(level: Confidentiality) -> &'static str {
    match level {
        Confidentiality::Public => "public",
        Confidentiality::Confidential => "confidential",
    }
}

pub(crate) fn identity(client: &Client) -> String {
    match &client.exe {
        Some(exe) => format!("uid {} running {}", client.uid, printable(exe)),
        None => format!("uid {}", client.uid),
    }
}

fn isolation_line(node: &NodeManifest) -> Option<String> {
    (!node.isolation.is_full()).then(|| {
        format!(
            "  isolation:           {} — if this host cannot fence files, the driver can read every file of the daemon's user",
            node.isolation.label()
        )
    })
}

fn commit_line(node: &NodeManifest) -> Option<String> {
    (!node.commit.is_empty()).then(|| {
        format!(
            "  commit:              {} — a program can do what cannot be undone",
            node.commit.join(", ")
        )
    })
}

fn images_line(node: &NodeManifest) -> Option<String> {
    node.core
        .as_ref()
        .is_some_and(CoreProperties::accepts_images)
        .then(|| {
            "  images:              accepted — a program can send it the pictures it reads"
                .to_owned()
        })
}

pub fn node_approval_view(entry: &NodeEntry, request: &Request) -> String {
    let node = &entry.manifest;
    let mut lines = vec![
        format!("node {} (pending approval)", node.name),
        format!("  driver:              {}", node.driver),
        format!("  class:               {}", node.class.label()),
        format!(
            "  max confidentiality: {}",
            confidentiality_label(node.max_confidentiality)
        ),
        "  settings:".to_owned(),
    ];
    if node.settings.is_empty() {
        lines.push("    (none)".to_owned());
    }
    for (key, value) in &node.settings {
        lines.push(format!("    {key} = {value}"));
    }
    lines.push(format!("  secrets:             {}", listed(&node.secrets)));
    lines.extend(session_lines(node));
    lines.push(format!("  network:             {}", network_text(node)));
    lines.push(format!("  paths:               {}", listed(&node.paths)));
    lines.extend(node.server_box.iter().flat_map(box_lines));
    lines.extend(images_line(node));
    lines.extend(commit_line(node));
    lines.extend(isolation_line(node));
    lines.extend(node_op_lines(node));
    lines.push(format!("  digest:              {}", request.digest));
    lines.push(format!(
        "  requested by:        {}",
        identity(&request.requested_by)
    ));
    match (&entry.approved, &request.previous_digest) {
        (Some(approved), _) => {
            lines.push(format!(
                "changes since the approved version ({}):",
                &approved.digest()[..12]
            ));
            let diff = node_diff(approved, node);
            if diff.is_empty() {
                lines.push("  (no field differs)".to_owned());
            }
            lines.extend(diff.into_iter().map(|line| format!("  {line}")));
        }
        (None, Some(previous)) => lines.push(format!(
            "changes since the approved version ({}): its manifest is not recorded",
            &previous[..12.min(previous.len())]
        )),
        (None, None) => {}
    }
    page(&lines)
}

fn sent_with(op: &NodeOp) -> String {
    let sent: Vec<String> = op
        .arguments
        .iter()
        .map(|(name, value)| format!("{name} = {value:?}"))
        .collect();
    if sent.is_empty() {
        "nothing".to_owned()
    } else {
        sent.join(", ")
    }
}

fn reach_told(node: &NodeManifest, op: &NodeOp) -> String {
    let receivers = node.settings.get(&op.to).map(String::as_str);
    match (&node.server_box, receivers) {
        (None, receivers) => {
            format!(
                "sends what it is given to {}",
                receivers.unwrap_or("nobody")
            )
        }
        (Some(_), None) => "sends nothing out".to_owned(),
        (Some(_), Some(place)) => format!("sends nothing out, and changes {place} for good"),
    }
}

fn node_op_lines(node: &NodeManifest) -> Vec<String> {
    if node.ops.is_empty() {
        return Vec::new();
    }
    let mut lines = vec!["  operations:".to_owned()];
    for op in &node.ops {
        let mode = op.mode.iter().map(|mode| format!(", mode {mode}"));
        lines.push(format!(
            "    {}.{}  {}, {}{}",
            node.prefix(),
            op.name,
            op.class.label(),
            reach_told(node, op),
            mode.collect::<String>()
        ));
        lines.push(format!("      line:   {}", op.phrase));
        lines.push(format!("      calls:  {} with {}", op.tool, sent_with(op)));
        lines.push(format!("|     server: {}", hints_told(&op.hints)));
        lines.extend(
            op.warnings()
                .into_iter()
                .map(|warning| format!("      warning: {warning}")),
        );
    }
    lines.push(
        "  the class is what you decided; the server can lie about what a tool does".to_owned(),
    );
    lines
}

fn driver_op_lines(manifest: &Manifest) -> Vec<String> {
    if manifest.takes_node_ops() {
        return vec!["    (each node writes its own)".to_owned()];
    }
    if manifest.ops.is_empty() {
        return vec!["    (none)".to_owned()];
    }
    manifest.ops.iter().flat_map(operation_lines).collect()
}

pub(crate) fn operation_lines(op: &OpSpec) -> Vec<String> {
    let effects = if op.effects { "effects" } else { "no effects" };
    let exports = if op.exports { ", exports" } else { "" };
    let destinations = if op.destinations.is_empty() {
        String::new()
    } else {
        format!(", destination {}", op.destinations.join(" and "))
    };
    let mode = op
        .mode
        .as_ref()
        .map(|mode| format!(", mode {mode}"))
        .unwrap_or_default();
    let head = format!(
        "    {} ({}, {}, {effects}{exports}{destinations}{mode}): {}",
        op.name,
        op.class.label(),
        confidentiality_label(op.confidentiality),
        op.description
    );
    let phrases = op.phrases.iter();
    std::iter::once(head)
        .chain(phrases.map(|phrase| format!("      phrase: {phrase}")))
        .collect()
}

pub fn driver_approval_view(entry: &DriverEntry, request: &Request) -> String {
    let manifest = &entry.manifest;
    let abi: Vec<String> = manifest.abi.iter().map(u32::to_string).collect();
    let mut lines = vec![
        format!(
            "driver {} version {} (pending approval)",
            entry.name, manifest.version
        ),
        format!("  class:     {}", manifest.class.label()),
        format!("  abi:       {}", abi.join(", ")),
        format!("  flags:     {}", listed(&manifest.flags)),
        "  operations:".to_owned(),
    ];
    lines.extend(driver_op_lines(manifest));
    lines.push(format!("  binary:    {}", entry.binary));
    lines.push("  files:".to_owned());
    for file in &entry.files {
        lines.push(format!(
            "    {}  {}",
            &file.sha256[..12.min(file.sha256.len())],
            file.path
        ));
    }
    lines.push(format!("  digest:    {}", request.digest));
    lines.push(format!(
        "  requested by: {}",
        identity(&request.requested_by)
    ));
    if let Some(approved) = &entry.approved {
        lines.push(format!(
            "changes since the approved version ({}):",
            &request.previous_digest.clone().unwrap_or_default()
                [..12.min(request.previous_digest.clone().unwrap_or_default().len())]
        ));
        let mut diff = diff_values(
            &serde_json::to_value(&approved.manifest).unwrap_or_default(),
            &serde_json::to_value(manifest).unwrap_or_default(),
        );
        for file in &entry.files {
            match approved.files.iter().find(|old| old.path == file.path) {
                None => diff.push(format!("+ file {}", file.path)),
                Some(old) if old.sha256 != file.sha256 => diff.push(format!(
                    "~ file {}: {} -> {}",
                    file.path,
                    &old.sha256[..12.min(old.sha256.len())],
                    &file.sha256[..12.min(file.sha256.len())]
                )),
                Some(_) => {}
            }
        }
        for old in &approved.files {
            if !entry.files.iter().any(|file| file.path == old.path) {
                diff.push(format!("- file {}", old.path));
            }
        }
        if diff.is_empty() {
            lines.push("  (no field differs)".to_owned());
        }
        lines.extend(diff.into_iter().map(|line| format!("  {line}")));
    }
    page(&lines)
}

fn manifest_lines(node: &NodeManifest, lines: &mut Vec<String>) {
    lines.push(format!("  driver:              {}", node.driver));
    lines.push(format!("  class:               {}", node.class.label()));
    lines.push(format!(
        "  max confidentiality: {}",
        confidentiality_label(node.max_confidentiality)
    ));
    lines.push("  settings:".to_owned());
    if node.settings.is_empty() {
        lines.push("    (none)".to_owned());
    }
    for (key, value) in &node.settings {
        lines.push(format!("    {key} = {value}"));
    }
    lines.push(format!("  secrets:             {}", listed(&node.secrets)));
    lines.extend(session_lines(node));
    lines.push(format!("  network:             {}", network_text(node)));
    lines.push(format!("  paths:               {}", listed(&node.paths)));
    lines.extend(node.server_box.iter().flat_map(box_lines));
    lines.extend(images_line(node));
    lines.extend(commit_line(node));
    lines.extend(isolation_line(node));
    lines.extend(node_op_lines(node));
}

fn process_text(process: &ProcessView) -> String {
    let mut parts = vec![process.state.label().to_owned()];
    if process.state == DriverState::Idle {
        parts.push("it starts on first use".to_owned());
    }
    if process.generation > 0 {
        parts.push(format!("generation {}", process.generation));
    }
    parts.extend(process.pid.map(|pid| format!("pid {pid}")));
    parts.extend(process.fence.map(FileFence::label));
    let state = parts.join(", ");
    match &process.reason {
        Some(reason) => format!("{state}: {reason}"),
        None => state,
    }
}

pub fn node_text(entry: &NodeEntry, request: Option<&Request>) -> String {
    let node = &entry.manifest;
    let mut header = format!("node {} ({})", node.name, entry.state.label());
    if let Some(reason) = &entry.degraded {
        header.push_str(&format!(", degraded: {reason}"));
    }
    let mut lines = vec![header];
    manifest_lines(node, &mut lines);
    lines.push(format!("  digest:              {}", entry.digest));
    lines.push(format!(
        "  approved digest:     {}",
        entry.approved_digest.as_deref().unwrap_or("(none)")
    ));
    lines.push(format!("  origin:              {}", entry.origin.label()));
    if let Some(process) = &entry.process {
        lines.push(format!("  process:             {}", process_text(process)));
    }
    if let Some(request) = request {
        lines.push(format!("  pending request:     {}", request.id));
    }
    page(&lines)
}

pub fn driver_text(entry: &DriverEntry, request: Option<&Request>) -> String {
    let manifest = &entry.manifest;
    let abi: Vec<String> = manifest.abi.iter().map(u32::to_string).collect();
    let mut lines = vec![
        format!(
            "driver {} version {} ({})",
            entry.name,
            manifest.version,
            entry.state.label()
        ),
        format!("  class:     {}", manifest.class.label()),
        format!("  abi:       {}", abi.join(", ")),
        format!("  flags:     {}", listed(&manifest.flags)),
        "  operations:".to_owned(),
    ];
    lines.extend(driver_op_lines(manifest));
    lines.push(format!("  binary:    {}", entry.binary));
    lines.push("  files:".to_owned());
    for file in &entry.files {
        lines.push(format!("    {}  {}", short(&file.sha256), file.path));
    }
    lines.push(format!("  digest:    {}", entry.tree_digest));
    lines.push(format!(
        "  approved:  {}",
        entry.approved_digest.as_deref().unwrap_or("(none)")
    ));
    if let Some(request) = request {
        lines.push(format!("  pending request: {}", request.id));
    }
    page(&lines)
}
