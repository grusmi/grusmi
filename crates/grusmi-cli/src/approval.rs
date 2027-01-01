use grusmi_abi::control::{Installed, ProgramRow, ProgramState};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::registry::RequestKind;
use grusmi_abi::review::Review;
use grusmi_abi::schedule::Pausing;
use grusmi_abi::wording::{Foreign, Written};
use grusmi_abi::{Permission, join_with};
use serde::Serialize;
use serde_json::{Value, json};

use crate::fitting::{ScreenLine, fitted};
use crate::live::printable;
use crate::render::{
    action_lines, allow_lines, command_lines, copy_lines, flow_lines, input_lines, model_lines,
    permission_block, through_lines, what_goes_through,
};

const WAITING: &str = "pending approval";
const UNCHANGED: &str = "(no instruction, permission or destination changed)";
const ONLY_REWORDED: &str = "(what it does, what leaves and what its models use stay the same)";

struct Subject<'s> {
    can: &'s [String],
    permissions: &'s [Permission],
    review: Option<&'s Review>,
    previous_can: Option<&'s [String]>,
    previous: Option<&'s Review>,
    is_approved: bool,
    unoffered: Vec<String>,
    pauses: &'s [Pausing],
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Seen {
    pub instructions_never_approved: Vec<ScreenLine>,
    pub by_others: Vec<ScreenLine>,
    pub instructions_that_changed: Vec<ScreenLine>,
    pub does: Vec<ScreenLine>,
    pub leaves: Vec<ScreenLine>,
    pub models: Vec<ScreenLine>,
    pub allows: Vec<ScreenLine>,
    pub copies: Vec<ScreenLine>,
    pub changes: Option<Vec<ScreenLine>>,
    pub warnings: Vec<ScreenLine>,
}

fn titled(title: &str, lines: &[ScreenLine]) -> Vec<ScreenLine> {
    if lines.is_empty() {
        return Vec::new();
    }
    let mut titled = vec![ScreenLine::own(title)];
    titled.extend_from_slice(lines);
    titled
}

pub(crate) fn below(texts: Vec<ScreenLine>, summary: Vec<ScreenLine>) -> Vec<ScreenLine> {
    if texts.is_empty() {
        return summary;
    }
    [texts, vec![ScreenLine::own("")], summary].concat()
}

impl Seen {
    pub(crate) fn texts(&self) -> Vec<ScreenLine> {
        [
            titled("instructions:", &self.instructions_never_approved),
            titled("written by others:", &self.by_others),
            titled(
                "instructions that changed:",
                &self.instructions_that_changed,
            ),
        ]
        .concat()
    }

    pub(crate) fn summary(&self) -> Vec<ScreenLine> {
        let changes = self.changes.as_deref().unwrap_or_default();
        [
            self.does.clone(),
            self.leaves.clone(),
            self.models.clone(),
            self.allows.clone(),
            self.copies.clone(),
            titled("changes since the approved version:", changes),
            self.warnings.clone(),
        ]
        .concat()
    }

    pub fn lines(&self, width: Option<usize>) -> Vec<String> {
        fitted(&below(self.texts(), self.summary()), width)
    }

    fn to_read(&self, name: &str) -> Vec<ScreenLine> {
        let counted = |lines: &[ScreenLine], what: &str| {
            let count = lines.iter().filter(|line| line.is_quoted()).count();
            let plural = if count == 1 { "" } else { "s" };
            (count > 0).then(|| format!("{count} line{plural} {what}"))
        };
        let told: Vec<String> = [
            counted(&self.instructions_never_approved, "of instructions"),
            counted(
                &self.instructions_that_changed,
                "of instructions that changed",
            ),
            counted(&self.by_others, "written by others"),
        ]
        .into_iter()
        .flatten()
        .collect();
        if told.is_empty() {
            return Vec::new();
        }
        vec![
            ScreenLine::own(format!("  to read: {}, with:", join_with(&told, "and"))),
            ScreenLine::own(format!("    grusmi program show {name}")),
        ]
    }
}

pub(crate) fn shown_in(mut value: Value, seen: &Seen) -> Value {
    value["shown"] = json!(seen);
    value
}

fn pausing_lines(pauses: &[Pausing]) -> impl Iterator<Item = String> {
    pauses.iter().map(|Pausing { schedule, reason }| {
        format!("warning: this version pauses schedule `{schedule}`: {reason}")
    })
}

pub(crate) fn pausing_text(pauses: &[Pausing], width: Option<usize>) -> String {
    let lines: Vec<ScreenLine> = pausing_lines(pauses).map(ScreenLine::own).collect();
    fitted(&lines, width).join("\n")
}

fn unvisited_lines(review: Option<&Review>) -> Vec<String> {
    let told = |review: &Review| -> Vec<String> {
        let unvisited = review.unvisited.iter();
        unvisited
            .map(|found| format!("warning: {}: {}", review.label(found.line), found.told()))
            .collect()
    };
    review.map(told).unwrap_or_default()
}

fn warnings(review: Option<&Review>, unoffered: &[String], pauses: &[Pausing]) -> Vec<String> {
    let missing = unoffered
        .iter()
        .map(|op| format!("warning: no active node offers {op}; it counts as able to commit and to send data out, and a step that uses it will fail"));
    missing
        .chain(unvisited_lines(review))
        .chain(pausing_lines(pauses))
        .collect()
}

pub(crate) fn install_warnings(installed: &Installed) -> Vec<String> {
    let review = installed.review.as_ref();
    let told = warnings(review, &installed.unoffered, &installed.pauses);
    told.iter().map(|line| printable(line)).collect()
}

fn or(told: Vec<String>, nothing: &str) -> Vec<String> {
    if told.is_empty() {
        return vec![nothing.to_owned()];
    }
    told
}

fn place_of(written: &Written) -> String {
    match (&written.place, written.line) {
        (Some(place), _) => place.clone(),
        (None, 0) => String::new(),
        (None, line) => line.to_string(),
    }
}

fn quoted<'w>(rows: impl IntoIterator<Item = (String, &'w Written)>) -> Vec<ScreenLine> {
    let rows: Vec<(String, &Written)> = rows.into_iter().collect();
    let widest = rows.iter().map(|(label, _)| label.len()).max().unwrap_or(0);
    rows.iter()
        .map(|(label, written)| ScreenLine::quoted(&format!("{label:<widest$}"), &written.text))
        .collect()
}

fn instructions(review: &Review) -> Vec<ScreenLine> {
    let text = review.text.iter();
    quoted(text.map(|written| (place_of(written), written)))
}

fn reworded(review: &Review, before: &Review) -> Vec<ScreenLine> {
    let reworded = review.rewording_since(before);
    let rows = reworded.iter().map(|reworded| {
        let written = &reworded.written;
        (
            format!("{} {}", reworded.sign(), place_of(written)),
            written,
        )
    });
    quoted(rows)
}

fn parts_by_others(review: &Review) -> Vec<ScreenLine> {
    let part = |foreign: &Foreign| {
        let lines = foreign.lines.iter();
        let quoted = quoted(lines.map(|written| (place_of(written), written)));
        [vec![ScreenLine::own(what_goes_through(foreign))], quoted].concat()
    };
    review.by_others.iter().flat_map(part).collect()
}

fn changed_capabilities(now: &[String], before: &[String]) -> Vec<String> {
    let missing = |sign: &str, from: &[String], known: &[String]| -> Vec<String> {
        let new = from.iter().filter(|can| !known.contains(can));
        new.map(|can| format!("{sign} {can}")).collect()
    };
    [missing("+", now, before), missing("-", before, now)].concat()
}

fn own(lines: Vec<String>) -> Vec<ScreenLine> {
    lines.iter().map(ScreenLine::own).collect()
}

fn told_changes(changes: Vec<String>, nothing: &str) -> Vec<ScreenLine> {
    let changes = or(changes, nothing);
    changes
        .iter()
        .map(|change| ScreenLine::own(format!("  {change}")))
        .collect()
}

fn seen(subject: &Subject<'_>) -> Seen {
    let warnings = own(warnings(subject.review, &subject.unoffered, subject.pauses));
    let Some(review) = subject.review else {
        let mut does = vec!["  can:".to_owned()];
        does.extend(permission_block(subject.can, subject.permissions));
        let changes = |before| changed_capabilities(subject.can, before);
        return Seen {
            does: own(does),
            changes: subject
                .previous_can
                .map(|before| told_changes(changes(before), "(no capability differs)")),
            warnings,
            ..Seen::default()
        };
    };
    let reworded = subject.previous.map(|before| reworded(review, before));
    let reworded = reworded.unwrap_or_default();
    let nothing = if reworded.is_empty() {
        UNCHANGED
    } else {
        ONLY_REWORDED
    };
    let is_new = subject.previous.is_none() && !subject.is_approved;
    let does = [
        action_lines(review),
        through_lines(review),
        command_lines(review),
        input_lines(review),
    ];
    Seen {
        instructions_never_approved: if is_new {
            instructions(review)
        } else {
            Vec::new()
        },
        by_others: parts_by_others(review),
        instructions_that_changed: reworded,
        does: own(does.concat()),
        leaves: own(flow_lines(review)),
        models: own(model_lines(review)),
        allows: own(allow_lines(review)),
        copies: own(copy_lines(review)),
        changes: subject
            .previous
            .map(|before| told_changes(review.changes_since(before), nothing)),
        warnings,
    }
}

pub fn seen_on_install(installed: &Installed) -> Seen {
    seen(&Subject {
        can: &installed.can,
        permissions: &installed.permissions,
        review: installed.review.as_ref(),
        previous_can: installed.previous_can.as_deref(),
        previous: installed.previous_review.as_ref(),
        is_approved: installed.state == ProgramState::Approved,
        unoffered: installed.unoffered.clone(),
        pauses: &installed.pauses,
    })
}

fn unoffered_by(review: Option<&Review>) -> Vec<String> {
    let ops = review.map_or_else(Vec::new, Review::unoffered);
    ops.into_iter().map(str::to_owned).collect()
}

pub fn seen_in_the_list(row: &ProgramRow, approved: Option<&ProgramRow>) -> Seen {
    let review = row.review.as_ref();
    let is_approved = row.state == ProgramState::Approved;
    let before = approved.filter(|_| !is_approved);
    seen(&Subject {
        can: &row.can,
        permissions: &row.permissions,
        review,
        previous_can: before.map(|before| before.can.as_slice()),
        previous: before.and_then(|before| before.review.as_ref()),
        is_approved,
        unoffered: unoffered_by(review),
        pauses: &row.pauses,
    })
}

fn header(name: &str, label: &str, digest: &str) -> Vec<ScreenLine> {
    vec![
        ScreenLine::own(format!("program {name} ({label})")),
        ScreenLine::own(format!("  digest: {digest}")),
    ]
}

fn view(header: Vec<ScreenLine>, seen: &Seen, width: Option<usize>) -> String {
    let summary = [header, seen.summary()].concat();
    fitted(&below(seen.texts(), summary), width).join("\n")
}

pub(crate) fn program_view(installed: &Installed, label: &str, width: Option<usize>) -> String {
    let header = header(&installed.name, label, &installed.digest);
    view(header, &seen_on_install(installed), width)
}

pub fn program_approval_view(installed: &Installed, width: Option<usize>) -> String {
    program_view(installed, WAITING, width)
}

pub(crate) fn inbox_view(item: &InboxItem, width: Option<usize>) -> Option<String> {
    let InboxItem::Install { name, digest, .. } = item else {
        return None;
    };
    Some(view(
        header(name, WAITING, digest),
        &seen_in_the_inbox(item)?,
        width,
    ))
}

pub(crate) fn inbox_summary(item: &InboxItem, width: Option<usize>) -> Option<String> {
    let InboxItem::Install { name, digest, .. } = item else {
        return None;
    };
    let seen = seen_in_the_inbox(item)?;
    let mut lines = header(name, WAITING, digest);
    lines.extend(seen.to_read(name));
    lines.extend(seen.summary());
    Some(fitted(&lines, width).join("\n"))
}

pub fn seen_in_the_inbox(item: &InboxItem) -> Option<Seen> {
    let InboxItem::Install {
        request: RequestKind::Program,
        can,
        permissions,
        review,
        previous_can,
        previous_review,
        pauses,
        ..
    } = item
    else {
        return None;
    };
    let review = review.as_deref();
    Some(seen(&Subject {
        can,
        permissions,
        review,
        previous_can: previous_can.as_deref(),
        previous: previous_review.as_deref(),
        is_approved: false,
        unoffered: unoffered_by(review),
        pauses,
    }))
}
