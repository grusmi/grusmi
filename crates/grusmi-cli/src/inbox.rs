use std::collections::BTreeSet;
use std::io::Write;

use grusmi_abi::control::Call;
use grusmi_abi::device::OpClass;
use grusmi_abi::inbox::{InboxItem, question_text};
use grusmi_abi::registry::{RegistryView, RequestKind};
use grusmi_abi::review::{Action, Review};
use grusmi_abi::schedule::Pausing;
use grusmi_abi::session::start_command;
use grusmi_abi::{Item, JobId, join_with};
use serde_json::{Value, json};

use crate::approval::{inbox_summary, inbox_view, seen_in_the_inbox, shown_in};
use crate::cli::InboxCommand;
use crate::client::Client;
use crate::context::Context;
use crate::error::{ErrorCode, Failure};
use crate::fitting::{ScreenLine, fitted};
use crate::live::printable;
use crate::output::{print_text, print_value, written};
use crate::registry::approval_view;
use crate::render::{identity, permission_list, places_of, table};
use crate::{decode, request};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Text { text: String, public: bool },
    Approve(Option<String>),
    Deny,
}

impl Answer {
    fn verdict(&self) -> &'static str {
        match self {
            Answer::Text { public: false, .. } => "replied",
            Answer::Text { public: true, .. } => "replied as public",
            Answer::Approve(_) => "approved",
            Answer::Deny => "denied",
        }
    }
}

pub(crate) async fn waiting(client: &mut Client) -> Result<Vec<InboxItem>, Failure> {
    decode(request(client, Call::Inbox).await?)
}

pub(crate) fn command_for(item: &InboxItem) -> String {
    match item {
        InboxItem::Question {
            id, public_only, ..
        } => question_command(id, *public_only),
        InboxItem::Approval { id, .. } => approval_command(id),
        InboxItem::Install { id, digest, .. } => {
            format!("grusmi inbox answer {id} --digest {digest}")
        }
        InboxItem::Session { name, .. } => start_command(name),
    }
}

pub(crate) fn question_command(id: &str, public_only: bool) -> String {
    let option = if public_only { " --public" } else { "" };
    format!("grusmi inbox answer {id} <text>{option}")
}

pub(crate) fn approval_command(id: &str) -> String {
    format!("grusmi inbox answer {id} --approve|--deny")
}

fn installing(request: RequestKind) -> &'static str {
    match request {
        RequestKind::Node => "add node",
        RequestKind::Driver => "install driver",
        RequestKind::Program => "install program",
    }
}

fn risks(review: Option<&Review>) -> String {
    let Some(review) = review else {
        return String::new();
    };
    let commits = review
        .actions
        .iter()
        .filter(|action| action.class == Some(OpClass::Commit))
        .map(Action::op)
        .collect();
    let told = [
        (
            "CONFIDENTIAL data goes to ",
            review.confidential_destinations(),
        ),
        ("untrusted text goes to ", review.untrusted_destinations()),
        ("cannot be undone: ", commits),
        (
            "a model can send data out by its own choice",
            Vec::from_iter(
                review
                    .models
                    .iter()
                    .any(|model| model.can_send)
                    .then_some(""),
            ),
        ),
        ("no active node offers ", review.unoffered()),
    ];
    told.into_iter()
        .filter(|(_, what)| !what.is_empty())
        .map(|(risk, what)| format!("; {risk}{}", what.join(", ")))
        .collect()
}

fn authors(review: Option<&Review>) -> String {
    let foreign = review.map_or(&[][..], |review| &review.by_others);
    let files: BTreeSet<&str> = foreign.iter().map(|part| part.file.as_str()).collect();
    if files.is_empty() {
        return String::new();
    }
    let files: Vec<&str> = files.into_iter().collect();
    format!("; has lines written by others: {}", files.join(", "))
}

fn pausing(pauses: &[Pausing]) -> String {
    let names: Vec<String> = pauses
        .iter()
        .map(|pausing| format!("`{}`", pausing.schedule))
        .collect();
    if names.is_empty() {
        return String::new();
    }
    let noun = if names.len() == 1 {
        "schedule"
    } else {
        "schedules"
    };
    format!("; pauses {noun} {}", names.join(", "))
}

fn job_label(job: JobId, title: &str) -> String {
    if title.is_empty() {
        return format!("job {}", job.0);
    }
    format!("job {} ({title})", job.0)
}

pub(crate) fn of_item(item: Option<Item>) -> String {
    item.map_or_else(String::new, |item| format!(", {item},"))
}

pub(crate) fn what(item: &InboxItem) -> String {
    let text = match item {
        InboxItem::Question {
            job,
            item,
            title,
            question,
            public_only,
            ..
        } => format!(
            "{}{} asks: {}",
            job_label(*job, title),
            of_item(*item),
            question_text(question, *public_only)
        ),
        InboxItem::Approval {
            job,
            item,
            title,
            request,
            ..
        } => format!(
            "{}{} wants to {request}",
            job_label(*job, title),
            of_item(*item)
        ),
        InboxItem::Install {
            request,
            name,
            can,
            permissions,
            review,
            pauses,
            ..
        } => {
            let can = permission_list(can, permissions, &places_of(review.as_deref()));
            let start = if can.is_empty() { "" } else { ": " };
            format!(
                "{} {name}{start}{can}{}{}{}",
                installing(*request),
                risks(review.as_deref()),
                authors(review.as_deref()),
                pausing(pauses)
            )
        }
        InboxItem::Session {
            name,
            reason,
            nodes,
            ..
        } => {
            let users = match nodes.as_slice() {
                [] => String::new(),
                nodes => format!("; used by {}", join_with(nodes, "and")),
            };
            format!(
                "session {name} ended: {reason}{users}; sign in again with {}",
                start_command(name)
            )
        }
    };
    printable(&text)
}

pub(crate) fn told(item: &InboxItem) -> Value {
    match seen_in_the_inbox(item) {
        Some(seen) => shown_in(json!(item), &seen),
        None => json!(item),
    }
}

fn inbox_table(items: &[InboxItem], width: Option<usize>) -> String {
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|item| vec![item.id().to_owned(), what(item)])
        .collect();
    let rows = table(&["ID", "WHAT"], &rows);
    let rows: Vec<ScreenLine> = rows.lines().map(ScreenLine::own).collect();
    let views = items.iter().filter_map(|item| inbox_summary(item, width));
    let views: String = views.map(|view| format!("\n{view}\n")).collect();
    let to_answer = items.iter().find(|item| !is_a_session(item));
    let next = match (to_answer, items) {
        (None, [item, ..]) => command_for(item),
        _ => "grusmi inbox answer <id>".to_owned(),
    };
    format!("{}\n{views}next: {next}", fitted(&rows, width).join("\n"))
}

fn is_a_session(item: &InboxItem) -> bool {
    matches!(item, InboxItem::Session { .. })
}

async fn context_of(
    client: &mut Client,
    item: &InboxItem,
    width: Option<usize>,
) -> Result<String, Failure> {
    let InboxItem::Install {
        id, requested_by, ..
    } = item
    else {
        return Ok(ScreenLine::own(what(item)).fitted(width).join("\n"));
    };
    if let Some(view) = inbox_view(item, width) {
        let asked = ScreenLine::own(format!("requested by {}", identity(requested_by)));
        return Ok(format!("{view}\n{}", asked.fitted(width).join("\n")));
    }
    let view: RegistryView = decode(request(client, Call::Registry).await?)?;
    let pending = view
        .requests
        .iter()
        .find(|pending| pending.id == *id)
        .ok_or_else(|| gone(id))?;
    approval_view(&view, pending, width)
}

fn gone(id: &str) -> Failure {
    Failure::new(
        ErrorCode::NotFound,
        format!("`{id}` is not in the inbox: it was answered, it expired or it never existed"),
    )
    .with_hint("list what waits with: grusmi inbox")
}

fn misfit(item: &InboxItem, problem: &str) -> Failure {
    Failure::usage(format!("`{}` {problem}", item.id()))
        .with_hint(format!("answer with: {}", command_for(item)))
}

fn checked(item: &InboxItem, answer: Option<Answer>) -> Result<Answer, Failure> {
    match (item, answer) {
        (InboxItem::Question { .. }, Some(answer @ Answer::Text { .. }))
        | (InboxItem::Approval { .. }, Some(answer @ (Answer::Approve(None) | Answer::Deny)))
        | (InboxItem::Install { .. }, Some(answer @ (Answer::Approve(Some(_)) | Answer::Deny))) => {
            Ok(answer)
        }
        (InboxItem::Session { .. }, _) => {
            Err(misfit(item, "has no answer: it ends when you sign in"))
        }
        (InboxItem::Question { .. }, _) => Err(misfit(item, "is a question: it needs a text")),
        (InboxItem::Approval { .. }, _) => {
            Err(misfit(item, "is an approval: it needs --approve or --deny"))
        }
        (InboxItem::Install { id, digest, .. }, _) => Err(Failure::usage(format!(
            "`{id}` is an install: it needs --digest <hash> or --deny"
        ))
        .with_hint(format!(
            "approve with: grusmi inbox answer {id} --digest {digest}"
        ))),
    }
}

pub(crate) fn prompt_of(item: &InboxItem) -> &'static str {
    match item {
        InboxItem::Question { .. } => "answer (an empty line leaves it waiting): ",
        InboxItem::Approval { .. } | InboxItem::Install { .. } | InboxItem::Session { .. } => {
            "approve? [y/n, an empty line leaves it waiting] "
        }
    }
}

pub(crate) const ASK_IF_PUBLIC: &str = "is it public? [y/N, no keeps it confidential] ";

pub(crate) fn says_public(line: &str) -> bool {
    matches!(line.trim().to_lowercase().as_str(), "y" | "yes")
}

pub(crate) fn typed_answer(item: &InboxItem, line: &str) -> Option<Answer> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    match (item, line.to_lowercase().as_str()) {
        (InboxItem::Question { .. }, _) => Some(Answer::Text {
            text: line.to_owned(),
            public: false,
        }),
        (InboxItem::Approval { .. }, "y" | "yes") => Some(Answer::Approve(None)),
        (InboxItem::Install { digest, .. }, "y" | "yes") => {
            Some(Answer::Approve(Some(digest.clone())))
        }
        (InboxItem::Session { .. }, _) => None,
        (_, "n" | "no") => Some(Answer::Deny),
        _ => None,
    }
}

pub(crate) fn call_for(item: &InboxItem, answer: &Answer) -> Call {
    match (item, answer) {
        (
            InboxItem::Question {
                job, pid, question, ..
            },
            Answer::Text { text, public },
        ) => Call::Reply {
            job: *job,
            text: text.clone(),
            question: Some(question.clone()),
            pid: Some(*pid),
            public: *public,
        },
        (
            InboxItem::Approval {
                job,
                pid,
                request,
                call,
                ..
            },
            answer,
        ) => Call::Approve {
            job: *job,
            pid: *pid,
            request: request.clone(),
            call: call.clone(),
            deny: !matches!(answer, Answer::Approve(_)),
        },
        (InboxItem::Install { id, .. }, Answer::Approve(Some(digest))) => Call::RequestApprove {
            id: id.clone(),
            digest: digest.clone(),
        },
        (InboxItem::Install { id, .. }, _) => Call::RequestDeny { id: id.clone() },
        (InboxItem::Session { .. }, _) => Call::Sessions,
        (
            InboxItem::Question {
                job, pid, question, ..
            },
            _,
        ) => Call::Reply {
            job: *job,
            text: String::new(),
            question: Some(question.clone()),
            pid: Some(*pid),
            public: false,
        },
    }
}

fn still_waiting(item: &InboxItem) -> Failure {
    Failure::new(
        ErrorCode::PendingApproval,
        format!("`{}` still waits in the inbox", item.id()),
    )
    .with_hint(format!("answer with: {}", command_for(item)))
}

async fn ask(
    client: &mut Client,
    item: &InboxItem,
    is_public: bool,
    context: &mut Context<'_>,
    out: &mut impl Write,
) -> Result<Answer, Failure> {
    print_text(out, &context_of(client, item, context.width()).await?)?;
    let prompt = ScreenLine::own(prompt_of(item)).fitted(context.width());
    let line = prompted(context, out, &format!("\n{}", prompt.join("\n")))?;
    match typed_answer(item, &line).ok_or_else(|| still_waiting(item))? {
        Answer::Text { text, .. } => Ok(Answer::Text {
            text,
            public: is_public || says_public(&prompted(context, out, ASK_IF_PUBLIC)?),
        }),
        answer => Ok(answer),
    }
}

fn prompted(
    context: &mut Context<'_>,
    out: &mut impl Write,
    prompt: &str,
) -> Result<String, Failure> {
    written(write!(out, "{prompt}").and_then(|()| out.flush()))?;
    let mut line = String::new();
    context
        .input
        .read_line(&mut line)
        .map_err(|error| Failure::daemon(format!("cannot read the answer: {error}")))?;
    Ok(line)
}

fn outcome(item: &InboxItem, answer: &Answer) -> String {
    let verdict = answer.verdict();
    match item {
        InboxItem::Question { job, .. } | InboxItem::Approval { job, .. } => {
            format!("job {}: {verdict}\nnext: grusmi watch {}", job.0, job.0)
        }
        InboxItem::Install { request, name, .. } => {
            let text = format!("{} {name} {verdict}", request.label());
            if *request == RequestKind::Program && matches!(answer, Answer::Approve(_)) {
                format!("{text}\nnext: grusmi run {name}")
            } else {
                text
            }
        }
        InboxItem::Session { name, .. } => format!("session {name}: {verdict}"),
    }
}

fn given(
    text: Option<String>,
    public: bool,
    approve: bool,
    deny: bool,
    digest: Option<String>,
) -> Option<Answer> {
    match (text, digest) {
        (Some(text), _) => Some(Answer::Text { text, public }),
        (None, Some(digest)) => Some(Answer::Approve(Some(digest))),
        (None, None) if approve => Some(Answer::Approve(None)),
        (None, None) if deny => Some(Answer::Deny),
        (None, None) => None,
    }
}

pub(crate) async fn run(
    command: Option<InboxCommand>,
    mut context: Context<'_>,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let mut client = Client::connect(&context.socket).await?;
    let items = waiting(&mut client).await?;
    let Some(InboxCommand::Answer {
        id,
        text,
        public,
        approve,
        deny,
        digest,
    }) = command
    else {
        if context.json {
            print_value(
                out,
                json!({ "items": items.iter().map(told).collect::<Vec<_>>() }),
            )?;
        } else if items.is_empty() {
            print_text(out, "nothing is waiting for you")?;
        } else {
            print_text(out, &inbox_table(&items, context.width()))?;
        }
        return Ok(0);
    };
    let item = items
        .into_iter()
        .find(|item| item.id() == id)
        .ok_or_else(|| gone(&id))?;
    if public && !matches!(item, InboxItem::Question { .. }) {
        return Err(misfit(
            &item,
            "is not a question: --public goes with a text",
        ));
    }
    let answer = match given(text, public, approve, deny, digest) {
        None if context.interactive() && !is_a_session(&item) => {
            ask(&mut client, &item, public, &mut context, out).await?
        }
        answer => checked(&item, answer)?,
    };
    request(&mut client, call_for(&item, &answer)).await?;
    if context.json {
        print_value(out, json!({ "answered": id, "verdict": answer.verdict() }))?;
    } else {
        print_text(out, &outcome(&item, &answer))?;
    }
    Ok(0)
}
