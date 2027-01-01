use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::time::Duration;

use grusmi_abi::control::{JobEvent, JobStatus, JobSummary, PlacedEvent};
use grusmi_abi::exe::counted;
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::server_box::started_again;
use grusmi_abi::{ActionOutcome, Block, BlockCause, CoreId, Item, JobId, Pid, operation_label};

use crate::inbox::{command_for, what};
use crate::output::clean;
use crate::render::event_line;

const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const DIM: &str = "2";
const RED: &str = "31";
const GREEN: &str = "32";
const YELLOW: &str = "33";
const RECENT_ACTIONS: usize = 3;
const BLOCKS_SHOWN: usize = 5;
const LABEL_WIDTH: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowState {
    Running,
    Done,
    Failed,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecentAction {
    label: String,
    outcome: Option<ActionOutcome>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActionLog {
    total: u32,
    refused: u32,
    blocked: u32,
    left: Option<u32>,
    recent: VecDeque<RecentAction>,
}

impl ActionLog {
    fn note(&mut self, label: String, outcome: Option<ActionOutcome>) {
        self.total += 1;
        self.recent.push_back(RecentAction { label, outcome });
        if self.recent.len() > RECENT_ACTIONS {
            self.recent.pop_front();
        }
    }

    fn started(&mut self, label: String, left: Option<u32>) {
        self.left = left;
        self.note(label, None);
    }

    fn ended(&mut self, label: String, outcome: ActionOutcome, left: Option<u32>) {
        self.left = left;
        match outcome {
            ActionOutcome::Done => {}
            ActionOutcome::Refused => self.refused += 1,
            ActionOutcome::Blocked => self.blocked += 1,
        }
        let open = self
            .recent
            .iter_mut()
            .find(|action| action.outcome.is_none() && action.label == label);
        match open {
            Some(action) => action.outcome = Some(outcome),
            None if outcome == ActionOutcome::Blocked => self.note(label, Some(outcome)),
            None => {}
        }
    }

    fn summary(&self) -> String {
        let counts = [(self.refused, "refused"), (self.blocked, "blocked")];
        let mut parts = vec![counted(self.total, "action")];
        parts.extend(self.left.map(|left| format!("{left} left")));
        parts.extend(
            counts
                .into_iter()
                .filter(|(count, _)| *count > 0)
                .map(|(count, word)| format!("{count} {word}")),
        );
        parts.join(", ")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub pid: Pid,
    pub line: u32,
    pub text: String,
    pub state: RowState,
    pub core: Option<CoreId>,
    pub elapsed_ms: u64,
    pub cost_micros: u64,
    pub excerpt: String,
    pub blocked: Vec<String>,
    pub moved: Vec<CoreId>,
    pub told: Vec<String>,
    pub actions: ActionLog,
    pub items: Items,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Items {
    #[default]
    Once,
    Running(u32),
    Done {
        done: u32,
        total: u32,
    },
}

impl Row {
    fn new(pid: Pid, line: u32, text: &str) -> Row {
        Row {
            pid,
            line,
            text: text.to_owned(),
            state: RowState::Running,
            core: None,
            elapsed_ms: 0,
            cost_micros: 0,
            excerpt: String::new(),
            blocked: Vec::new(),
            moved: Vec::new(),
            told: Vec::new(),
            actions: ActionLog::default(),
            items: Items::Once,
        }
    }

    fn belongs_to(&self, pid: Pid, line: u32) -> bool {
        self.line == line && (self.pid == pid || matches!(self.items, Items::Running(_)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobView {
    job: JobId,
    program: String,
    rows: Vec<Row>,
    blocked: Vec<String>,
    restarted: Vec<String>,
    notices: Vec<InboxItem>,
    activity: Option<String>,
    status: Option<JobStatus>,
    places: BTreeMap<u32, String>,
}

impl JobView {
    pub fn new(job: JobId, program: &str) -> JobView {
        JobView {
            job,
            program: program.to_owned(),
            rows: Vec::new(),
            blocked: Vec::new(),
            restarted: Vec::new(),
            notices: Vec::new(),
            activity: None,
            status: None,
            places: BTreeMap::new(),
        }
    }

    pub fn locate(&mut self, placed: &PlacedEvent) {
        if let (Some(line), Some(place)) = (placed.event.line(), &placed.place) {
            self.places.insert(line, place.clone());
        }
    }

    fn label(&self, line: u32) -> String {
        let place = self.places.get(&line).cloned();
        place.unwrap_or_else(|| short_label(line))
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    fn row_of(&mut self, pid: Pid, line: u32) -> Option<&mut Row> {
        self.rows
            .iter_mut()
            .rev()
            .find(|row| row.belongs_to(pid, line))
    }

    fn block(&mut self, pid: Pid, line: Option<u32>, block: &Block) {
        let denial = block.describe();
        let blocked = match line.and_then(|line| self.row_of(pid, line)) {
            Some(row) => &mut row.blocked,
            None => &mut self.blocked,
        };
        if !blocked.contains(&denial) {
            blocked.push(denial);
        }
    }

    fn start_item(&mut self, pid: Pid, line: u32, text: &str) {
        let index = self.rows.iter().position(|row| row.line == line);
        let index = index.unwrap_or_else(|| {
            self.rows.push(Row::new(pid, line, text));
            self.rows.len() - 1
        });
        let row = &mut self.rows[index];
        let running = match row.items {
            Items::Running(running) => running,
            _ => 0,
        };
        row.pid = pid;
        row.items = Items::Running(running + 1);
        row.state = RowState::Running;
    }

    fn advance(&mut self, line: u32, text: &str, done: u32, total: u32) {
        let index = self.rows.iter().position(|row| row.line == line);
        let index = index.unwrap_or_else(|| {
            self.rows.push(Row::new(Pid(u64::MAX), line, text));
            self.rows.len() - 1
        });
        let row = &mut self.rows[index];
        row.items = Items::Done { done, total };
        if done == total {
            row.state = RowState::Done;
        }
    }

    fn actions_of(
        &mut self,
        pid: Pid,
        line: Option<u32>,
        left: Option<u32>,
    ) -> Option<(&mut ActionLog, Option<u32>)> {
        let row = self.row_of(pid, line?)?;
        let left = left.filter(|_| row.items == Items::Once);
        Some((&mut row.actions, left))
    }

    fn has_an_agent_at_work(&self) -> bool {
        self.rows
            .iter()
            .any(|row| row.state == RowState::Running && row.actions.total > 0)
    }

    pub fn plain(&self, event: &JobEvent) -> Option<String> {
        let is_noise = match event {
            JobEvent::TurnStarted { .. } => self.has_an_agent_at_work(),
            JobEvent::ActionEnded { outcome, .. } => *outcome != ActionOutcome::Refused,
            _ => false,
        };
        (!is_noise).then(|| told_with(event, &|line| self.label(line)))
    }

    pub fn apply(&mut self, event: &JobEvent) {
        match event {
            JobEvent::InstructionStarted {
                line,
                pid,
                text,
                item: None,
                ..
            } => self.rows.push(Row::new(*pid, *line, text)),
            JobEvent::InstructionStarted {
                line, pid, text, ..
            } => self.start_item(*pid, *line, text),
            JobEvent::LoopAdvanced {
                line,
                text,
                done,
                total,
                ..
            } => self.advance(*line, text, *done, *total),
            JobEvent::InstructionEnded {
                line,
                pid,
                ok,
                core,
                elapsed_ms,
                cost_micros,
                excerpt,
                ..
            } => {
                if let Some(row) = self.row_of(*pid, *line) {
                    if let Items::Running(running) = &mut row.items {
                        *running = running.saturating_sub(1);
                    }
                    row.core = core.clone().or_else(|| row.core.clone());
                    row.elapsed_ms += *elapsed_ms;
                    row.cost_micros += *cost_micros;
                    if row.state == RowState::Failed {
                        return;
                    }
                    row.excerpt = excerpt.clone();
                    row.state = match (*ok, row.items) {
                        (false, _) => RowState::Failed,
                        (true, Items::Running(1..)) => RowState::Running,
                        (true, _) => RowState::Done,
                    };
                }
            }
            JobEvent::ScopeDenied {
                pid,
                line,
                op,
                target,
                ..
            } => {
                self.block(*pid, *line, &out_of_scope(op, target));
            }
            JobEvent::Blocked {
                pid, line, block, ..
            } => self.block(*pid, *line, block),
            JobEvent::Migrated { pid, line, to, .. } => {
                if let Some(row) = line.and_then(|line| self.row_of(*pid, line)) {
                    row.moved.push(to.clone());
                    row.core = Some(to.clone());
                }
            }
            JobEvent::TurnStarted { core, .. } => {
                self.activity = Some(event_line(event));
                let mut running = self
                    .rows
                    .iter_mut()
                    .filter(|row| row.state == RowState::Running)
                    .filter(|row| !matches!(row.items, Items::Done { .. }));
                if let (Some(row), None) = (running.next(), running.next()) {
                    row.core = Some(core.clone());
                }
            }
            JobEvent::Question { .. } | JobEvent::Approval { .. } => {
                self.notices
                    .extend(InboxItem::of_event(event, &self.program));
            }
            JobEvent::Told {
                line, text, item, ..
            } => {
                if let Some(row) = self.rows.iter_mut().rev().find(|row| row.line == *line) {
                    row.told.push(by_item(*item, text));
                }
            }
            JobEvent::ServerStartedAgain { node, .. } => self.restarted.push(node.clone()),
            JobEvent::Resolved { id, .. } => self.answered(id),
            JobEvent::ActionStarted {
                pid,
                line,
                op,
                target,
                left,
                ..
            } => {
                if let Some((actions, left)) = self.actions_of(*pid, *line, *left) {
                    actions.started(operation_label(op, target), left);
                }
            }
            JobEvent::ActionEnded {
                pid,
                line,
                op,
                target,
                outcome,
                left,
                ..
            } => {
                if let Some((actions, left)) = self.actions_of(*pid, *line, *left) {
                    actions.ended(operation_label(op, target), *outcome, left);
                }
            }
            JobEvent::ToolStarted { .. } | JobEvent::ToolFinished { .. } => {
                self.activity = Some(event_line(event));
            }
        }
    }

    pub fn answered(&mut self, id: &str) {
        self.notices.retain(|item| item.id() != id);
    }

    pub fn finish(&mut self, summary: &JobSummary) {
        for row in &mut self.rows {
            if row.state == RowState::Running {
                row.state = RowState::Stopped;
            }
        }
        self.notices.clear();
        self.activity = None;
        self.status = Some(summary.status);
    }

    pub fn cost_micros(&self) -> u64 {
        self.rows.iter().map(|row| row.cost_micros).sum()
    }
}

fn status_word(status: Option<JobStatus>) -> &'static str {
    match status {
        None => "running",
        Some(JobStatus::Done) => "done",
        Some(JobStatus::Failed) => "failed",
        Some(JobStatus::Killed) => "killed",
        Some(JobStatus::Lost) => "lost",
    }
}

pub(crate) fn dollars(micros: u64) -> String {
    format!("${:.4}", micros as f64 / 1_000_000.0)
}

pub(crate) fn seconds(millis: u64) -> String {
    format!("{:.1} s", millis as f64 / 1_000.0)
}

pub(crate) fn printable(text: &str) -> String {
    clean(text).replace(['\n', '\t'], " ")
}

pub(crate) fn shown(path: &Path) -> String {
    printable(&path.display().to_string())
}

fn cut(line: &str, width: usize) -> String {
    printable(line).chars().take(width).collect()
}

fn paint(text: &str, code: &str, color: bool) -> String {
    if color && !text.is_empty() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}

fn pad(text: &str, width: usize) -> String {
    let missing = width.saturating_sub(text.chars().count());
    format!("{text}{}", " ".repeat(missing))
}

fn mark(row: &Row, frame: u64) -> (char, &'static str) {
    match row.state {
        RowState::Running => (SPINNER[(frame % SPINNER.len() as u64) as usize], YELLOW),
        RowState::Done => ('✓', GREEN),
        RowState::Failed => ('✗', RED),
        RowState::Stopped => ('■', YELLOW),
    }
}

fn action_lines(row: &Row, frame: u64, color: bool, width: usize) -> Vec<String> {
    if row.actions.total == 0 {
        return Vec::new();
    }
    let summary = cut(&format!("      {}", row.actions.summary()), width);
    let mut lines = vec![paint(&summary, DIM, color)];
    if row.state != RowState::Running {
        return lines;
    }
    lines.extend(row.actions.recent.iter().map(|action| {
        let (symbol, code) = match action.outcome {
            None => mark(row, frame),
            Some(ActionOutcome::Done) => ('✓', GREEN),
            Some(ActionOutcome::Refused | ActionOutcome::Blocked) => ('✗', RED),
        };
        let fate = match action.outcome {
            None | Some(ActionOutcome::Done) => String::new(),
            Some(outcome) => format!(": {}", outcome.label()),
        };
        let line = cut(&format!("      {symbol} {}{fate}", action.label), width);
        let rest: String = line.chars().skip(7).collect();
        format!("      {}{rest}", paint(&symbol.to_string(), code, color))
    }));
    lines
}

fn quoted(excerpt: &str) -> Option<String> {
    (!excerpt.is_empty()).then(|| format!("→ \"{excerpt}\""))
}

fn result_of(row: &Row) -> String {
    if let Items::Done { done, total } = row.items {
        return format!("{done} of {total}");
    }
    match row.state {
        RowState::Done | RowState::Failed => quoted(&row.excerpt).unwrap_or_default(),
        RowState::Running | RowState::Stopped => String::new(),
    }
}

struct Widths {
    label: usize,
    text: usize,
    result: usize,
}

fn row_line(
    row: &Row,
    label: &str,
    frame: u64,
    widths: &Widths,
    color: bool,
    width: usize,
) -> String {
    let (symbol, code) = mark(row, frame);
    let time = match row.state {
        RowState::Done | RowState::Failed if !matches!(row.items, Items::Done { .. }) => {
            seconds(row.elapsed_ms)
        }
        _ => String::new(),
    };
    let core = row.core.as_ref().map_or("", |core| core.0.as_str());
    let body = format!(
        "{}{}  {}  {}  {time}",
        pad(label, widths.label),
        pad(&row.text, widths.text),
        pad(&result_of(row), widths.result),
        pad(core, 6),
    );
    let line = cut(&format!("  {symbol} {}", body.trim_end()), width);
    let rest: String = line.chars().skip(3).collect();
    format!("  {}{rest}", paint(&symbol.to_string(), code, color))
}

pub fn rich_lines(
    view: &JobView,
    frame: u64,
    running_for: Duration,
    color: bool,
    width: usize,
) -> Vec<String> {
    let mut parts = Vec::new();
    if !view.program.is_empty() {
        parts.push(view.program.clone());
    }
    parts.extend([
        format!("job {}", view.job.0),
        status_word(view.status).to_owned(),
        format!("{} s", running_for.as_secs()),
        dollars(view.cost_micros()),
    ]);
    let header = parts.join("  ·  ");
    let mut lines = vec![cut(&header, width)];
    let widest = |cell: &dyn Fn(&Row) -> String| {
        let lengths = view.rows.iter().map(|row| cell(row).chars().count());
        lengths.max().unwrap_or(0)
    };
    let widths = Widths {
        label: (widest(&|row| view.label(row.line)) + 1).max(LABEL_WIDTH),
        text: widest(&|row| row.text.clone()),
        result: widest(&result_of),
    };
    let note = |text: String, code: &str| paint(&cut(&text, width), code, color);
    let blocks = |indent: &str, blocked: &[String]| -> Vec<String> {
        let shown = blocked.iter().take(BLOCKS_SHOWN);
        let mut lines: Vec<String> = shown
            .map(|denial| note(format!("{indent}blocked: {denial}"), RED))
            .collect();
        if let Some(more) = blocked.len().checked_sub(BLOCKS_SHOWN + 1) {
            let command = format!("grusmi job trace {}", view.job.0);
            lines.push(note(format!("{indent}{} more: {command}", more + 1), DIM));
        }
        lines
    };
    lines.extend(blocks("  ", &view.blocked));
    for node in &view.restarted {
        lines.push(note(format!("  {}", started_again(node)), YELLOW));
    }
    for row in &view.rows {
        let label = view.label(row.line);
        lines.push(row_line(row, &label, frame, &widths, color, width));
        lines.extend(action_lines(row, frame, color, width));
        lines.extend(blocks("      ", &row.blocked));
        for core in &row.moved {
            lines.push(note(
                format!("      moved to {}: confidential data", core.0),
                DIM,
            ));
        }
        for text in &row.told {
            lines.extend(hanging(&format!("      {TOLD}"), text, width));
        }
    }
    if view.rows.is_empty()
        && let Some(activity) = &view.activity
    {
        lines.push(note(format!("  {activity}"), DIM));
    }
    for item in &view.notices {
        lines.push(note(format!("  {}", what(item)), YELLOW));
        lines.push(note(
            format!("      answer with: {}", command_for(item)),
            YELLOW,
        ));
    }
    lines
}

fn out_of_scope(op: &str, target: &str) -> Block {
    Block {
        op: op.to_owned(),
        target: target.to_owned(),
        cause: BlockCause::Scope,
    }
}

const TOLD: &str = "told: ";

pub(crate) fn told_lines(text: &str) -> Vec<String> {
    hanging(TOLD, text, usize::MAX)
}

fn hanging(label: &str, text: &str, width: usize) -> Vec<String> {
    let hang = " ".repeat(label.chars().count());
    let room = width.saturating_sub(hang.len()).max(1);
    text.lines()
        .flat_map(|line| {
            let line: Vec<char> = printable(line).chars().collect();
            match line.is_empty() {
                true => vec![String::new()],
                false => line.chunks(room).map(String::from_iter).collect(),
            }
        })
        .enumerate()
        .map(|(index, line)| {
            let start = if index == 0 { label } else { &hang };
            format!("{start}{line}").trim_end().to_owned()
        })
        .collect()
}

fn short_label(line: u32) -> String {
    format!("L{line}")
}

type Label<'l> = &'l dyn Fn(u32) -> String;

pub fn plain_line(event: &JobEvent) -> String {
    told_with(event, &short_label)
}

fn told_with(event: &JobEvent, label: Label<'_>) -> String {
    if let JobEvent::Told {
        line, text, item, ..
    } = event
    {
        let told = by_item(*item, text);
        return hanging(
            &format!("{} {:<9}", label(*line), "told"),
            &told,
            usize::MAX,
        )
        .join("\n");
    }
    printable(&describe(event, label))
}

fn by_item(item: Option<Item>, text: &str) -> String {
    match item {
        Some(item) => format!("{item}: {text}"),
        None => text.to_owned(),
    }
}

fn describe(event: &JobEvent, label: Label<'_>) -> String {
    let labelled = |line: Option<u32>, word: &str, rest: &str| {
        let place = line.map_or_else(|| "job".to_owned(), label);
        format!("{place} {word:<9}{rest}")
    };
    match event {
        JobEvent::InstructionStarted {
            line, text, item, ..
        } => labelled(Some(*line), "started", &by_item(*item, text)),
        JobEvent::InstructionEnded {
            line,
            ok,
            core,
            elapsed_ms,
            cost_micros,
            excerpt,
            ..
        } => {
            let mut parts = Vec::from_iter(quoted(excerpt));
            parts.extend(core.as_ref().map(|core| core.0.clone()));
            parts.push(seconds(*elapsed_ms));
            parts.push(dollars(*cost_micros));
            let word = if *ok { "done" } else { "failed" };
            labelled(Some(*line), word, &parts.join(" · "))
        }
        JobEvent::ScopeDenied {
            line, op, target, ..
        } => labelled(*line, "blocked", &out_of_scope(op, target).describe()),
        JobEvent::Blocked { line, block, .. } => labelled(*line, "blocked", &block.describe()),
        JobEvent::Migrated { line, from, to, .. } => labelled(
            *line,
            "moved",
            &format!("{} → {}: confidential data", from.0, to.0),
        ),
        JobEvent::ServerStartedAgain { node, .. } => labelled(None, "server", &started_again(node)),
        JobEvent::ActionStarted {
            line,
            op,
            target,
            left,
            ..
        } => {
            let mut parts = vec![operation_label(op, target)];
            parts.extend(left.map(|left| format!("{left} left")));
            labelled(*line, "action", &parts.join(" · "))
        }
        JobEvent::ActionEnded {
            line,
            op,
            target,
            outcome,
            ..
        } => labelled(*line, outcome.label(), &operation_label(op, target)),
        JobEvent::TurnStarted { .. }
        | JobEvent::ToolStarted { .. }
        | JobEvent::ToolFinished { .. }
        | JobEvent::Question { .. }
        | JobEvent::Approval { .. }
        | JobEvent::Resolved { .. }
        | JobEvent::Told { .. } => event_line(event),
        JobEvent::LoopAdvanced {
            line, done, total, ..
        } => labelled(Some(*line), "repeats", &format!("{done} of {total}")),
    }
}
