use std::io::Write;

use grusmi_abi::control::Call;
use grusmi_abi::misleads_a_terminal;
use grusmi_abi::registry::RequestKind;
use grusmi_abi::schedule::Pausing;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::client::Client;
use crate::context::Context;
use crate::error::{ErrorCode, Failure};
use crate::fitting::ScreenLine;
use crate::output::{print_json, print_text};

const SHORT: usize = 12;

pub(crate) struct Pending {
    pub kind: RequestKind,
    pub name: String,
    pub digest: String,
    pub request: String,
    pub view: String,
    pub review: Option<Value>,
    pub previous_review: Option<Value>,
    pub shown: Option<Value>,
    pub unoffered: Vec<String>,
    pub pauses: Vec<Pausing>,
}

pub(crate) struct Approved {
    pub kind: RequestKind,
    pub name: String,
    pub digest: String,
    pub extra: Map<String, Value>,
    pub text: Vec<String>,
}

pub(crate) struct Retry<'a> {
    pub command: &'a str,
    pub target: &'a str,
    pub options: &'a [String],
}

pub(crate) fn quoted(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        return word.to_owned();
    }
    if word.chars().any(misleads_a_terminal) {
        return format!("$'{}'", word.chars().map(visible).collect::<String>());
    }
    format!("'{}'", word.replace('\'', "'\\''"))
}

fn visible(c: char) -> String {
    match c {
        '\'' | '\\' => format!("\\{c}"),
        '\n' => "\\n".to_owned(),
        c if misleads_a_terminal(c) => c
            .encode_utf8(&mut [0; 4])
            .bytes()
            .map(|byte| format!("\\x{byte:02x}"))
            .collect(),
        c => c.to_string(),
    }
}

impl Retry<'_> {
    fn line(&self, digest: &str) -> String {
        let mut words = vec![format!("grusmi {}", self.command), quoted(self.target)];
        words.extend(self.options.iter().map(|word| quoted(word)));
        words.push(format!("--digest {digest}"));
        words.join(" ")
    }
}

fn verb(kind: RequestKind) -> &'static str {
    match kind {
        RequestKind::Node => "Add",
        RequestKind::Driver | RequestKind::Program => "Install",
    }
}

pub(crate) fn short(digest: &str) -> &str {
    &digest[..SHORT.min(digest.len())]
}

fn confirms(answer: &str) -> bool {
    matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}

pub(crate) fn pending_failure(pending: &Pending, retry: &Retry<'_>) -> Failure {
    let kind = pending.kind.label();
    let failure = Failure::new(
        ErrorCode::PendingApproval,
        format!(
            "{kind} `{}` is waiting for approval at digest {}",
            pending.name, pending.digest
        ),
    )
    .with_hint(format!("approve with: {}", retry.line(&pending.digest)))
    .with_data("kind", json!(kind))
    .with_data("name", json!(pending.name))
    .with_data("digest", json!(pending.digest))
    .with_data("request", json!(pending.request));
    let known = [
        ("review", pending.review.clone()),
        ("previous_review", pending.previous_review.clone()),
        ("shown", pending.shown.clone()),
        ("unoffered", some_of(&pending.unoffered)),
        ("pauses", some_of(&pending.pauses)),
    ];
    let known = known
        .into_iter()
        .filter_map(|(key, value)| Some((key, value?)));
    known.fold(failure, |failure, (key, value)| {
        failure.with_data(key, value)
    })
}

fn some_of<T: Serialize>(told: &[T]) -> Option<Value> {
    (!told.is_empty()).then(|| json!(told))
}

pub(crate) fn report(approved: &Approved, json: bool, out: &mut impl Write) -> Result<u8, Failure> {
    if json {
        let mut object = approved.extra.clone();
        object.insert("kind".to_owned(), json!(approved.kind.label()));
        object.insert("name".to_owned(), json!(approved.name));
        object.insert("state".to_owned(), json!("approved"));
        object.insert("digest".to_owned(), json!(approved.digest));
        print_json(out, object)?;
    } else {
        print_text(out, &approved.text.join("\n"))?;
    }
    Ok(0)
}

pub(crate) async fn confirm(
    client: &mut Client,
    pending: Pending,
    retry: &Retry<'_>,
    context: &mut Context<'_>,
    out: &mut impl Write,
) -> Result<(), Failure> {
    if !context.interactive() {
        return Err(pending_failure(&pending, retry));
    }
    print_text(out, &pending.view)?;
    let question = ScreenLine::own(format!(
        "{} {} `{}` at digest {}? [y/N] ",
        verb(pending.kind),
        pending.kind.label(),
        pending.name,
        short(&pending.digest)
    ));
    let question = question.fitted(context.width()).join("\n");
    write!(out, "\n{question}")
        .and_then(|()| out.flush())
        .map_err(|error| Failure::daemon(format!("cannot write the output: {error}")))?;
    let mut answer = String::new();
    context
        .input
        .read_line(&mut answer)
        .map_err(|error| Failure::daemon(format!("cannot read the answer: {error}")))?;
    if !confirms(&answer) {
        return Err(pending_failure(&pending, retry));
    }
    client
        .call(Call::RequestApprove {
            id: pending.request.clone(),
            digest: pending.digest.clone(),
        })
        .await?;
    Ok(())
}
