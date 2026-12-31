mod address;
mod changes;
mod driver;
mod fetch;
mod files;
mod incoming;
mod lock;
mod node;
mod part;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use grusmi_package::Body;
use serde_json::{Value, json};

use address::Source;
use files::Place;
use incoming::{Incoming, bring, wrong_source};
use lock::{LOCK, LockFile, Locked};

use crate::context::Context;
use crate::error::{ErrorCode, Failure};
use crate::output::{print_text, print_value};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Consent {
    Asked,
    Given(String),
    Pinned,
}

struct Added {
    text: Vec<String>,
    value: Value,
}

impl Incoming {
    fn locked(&self, files: BTreeMap<String, String>) -> Locked {
        Locked {
            name: self.release.name.clone(),
            version: self.release.version,
            release: self.digest.clone(),
            from: self.from.clone(),
            files,
        }
    }
}

pub(crate) fn check(source: Option<&str>) -> Result<(), Failure> {
    source.map_or(Ok(()), |source| {
        Source::parse(source)
            .map(drop)
            .map_err(|reason| wrong_source(source, &reason))
    })
}

async fn add(
    incoming: &Incoming,
    place: &Place,
    lock: &LockFile,
    consent: &Consent,
    context: &mut Context<'_>,
    out: &mut impl Write,
) -> Result<Added, Failure> {
    if let Consent::Given(digest) = consent
        && *digest != incoming.tree
    {
        return Err(Failure::usage(format!(
            "--digest {digest} is not the digest of {} {}, which is {}; nothing was added",
            incoming.release.name, incoming.release.version, incoming.tree
        )));
    }
    match &incoming.body {
        Body::Driver(body) => driver::add(incoming, body, place, consent, context, out).await,
        Body::Part(body) => part::add(incoming, body, place, lock, consent, context, out),
    }
}

async fn add_locked(
    locked: &Locked,
    place: &Place,
    lock: &LockFile,
    context: &mut Context<'_>,
    out: &mut impl Write,
) -> Result<Added, Failure> {
    let downloads = context.environment.downloads.clone();
    let incoming = bring(&locked.from, &downloads, Some(&locked.release)).await?;
    let found = (&incoming.release.name, incoming.release.version);
    if found != (&locked.name, locked.version) {
        return Err(Failure::package(format!(
            "{LOCK} says {} {} and its release is {} {}",
            locked.name, locked.version, found.0, found.1
        )));
    }
    add(&incoming, place, lock, &Consent::Pinned, context, out).await
}

async fn run_locked(
    place: &Place,
    lock: &LockFile,
    context: &mut Context<'_>,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    if lock.packages.is_empty() {
        return Err(Failure::usage(format!("there is no package in {LOCK}")));
    }
    let mut values = Vec::new();
    let mut waiting: Vec<Failure> = Vec::new();
    for locked in &lock.packages {
        match add_locked(locked, place, lock, context, out).await {
            Ok(added) if context.json => values.push(added.value),
            Ok(added) => print_text(out, &added.text.join("\n"))?,
            Err(failure) if failure.code == ErrorCode::PendingApproval => waiting.push(failure),
            Err(failure) => return Err(failure),
        }
    }
    if waiting.is_empty() {
        if context.json {
            print_value(out, json!({ "packages": values }))?;
        }
        return Ok(0);
    }
    let messages: Vec<&str> = waiting.iter().map(|one| one.message.as_str()).collect();
    let hints: Vec<&str> = waiting
        .iter()
        .filter_map(|one| one.hint.as_deref())
        .collect();
    let data: Vec<Value> = waiting.iter().map(|one| json!(one.data)).collect();
    Err(
        Failure::new(ErrorCode::PendingApproval, messages.join("\n"))
            .with_hint(hints.join("\n"))
            .with_data("waiting", json!(data)),
    )
}

pub(crate) async fn run(
    source: Option<&str>,
    digest: Option<String>,
    mut context: Context<'_>,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let folder = context.environment.folder.clone();
    let place = Place::open(folder.as_deref().unwrap_or(Path::new(".")))?;
    let lock = LockFile::read(&place)?;
    let Some(source) = source else {
        return run_locked(&place, &lock, &mut context, out).await;
    };
    let downloads = context.environment.downloads.clone();
    let incoming = bring(source, &downloads, None).await?;
    let consent = digest.map_or(Consent::Asked, Consent::Given);
    let added = add(&incoming, &place, &lock, &consent, &mut context, out).await?;
    if context.json {
        print_value(out, added.value)?;
    } else {
        print_text(out, &added.text.join("\n"))?;
    }
    Ok(0)
}
