use std::collections::BTreeMap;
use std::io::Write;

use grusmi_abi::{content_digest, join_with, owner_and_name};
use grusmi_lang::PartFacts;
use grusmi_package::{PartBody, part_files};
use grusmi_testing::{PartUse, part_use};
use serde_json::json;

use super::changes::{Changes, between_versions};
use super::files::Place;
use super::incoming::Incoming;
use super::lock::{LockFile, Locked};
use super::{Added, Consent};
use crate::context::Context;
use crate::error::{ErrorCode, Failure};
use crate::fitting::{ScreenLine, fitted};
use crate::install::quoted;
use crate::live::{printable, shown};
use crate::output::print_text;

struct Files<'a> {
    owner: &'a str,
    source: String,
    cases: String,
    short: String,
    body: &'a PartBody,
}

#[derive(Debug, PartialEq, Eq)]
struct Found {
    source: Option<Vec<u8>>,
    cases: Option<Vec<u8>>,
}

impl<'a> Files<'a> {
    fn new(name: &'a str, body: &'a PartBody) -> Files<'a> {
        let [source, cases] = part_files(name);
        Files {
            owner: owner_and_name(name).map_or("", |(owner, _)| owner),
            short: source.replace(".grus", ".g"),
            source,
            cases,
            body,
        }
    }

    fn find(&self, place: &Place, locked: Option<&Locked>) -> Result<Found, Failure> {
        let Some(folder) = place.inside(self.owner)? else {
            return Ok(Found {
                source: None,
                cases: None,
            });
        };
        if folder.read(&self.short)?.is_some() {
            return Err(Failure::usage(format!(
                "`{}` is the same part with another ending: remove it or keep it, and do not add this one",
                shown(&folder.path.join(&self.short))
            )));
        }
        let mine = |name: &str, new: &str| {
            let found = folder.read(name)?;
            let is_known = found.as_ref().is_none_or(|bytes| {
                let known = locked.and_then(|locked| locked.files.get(name));
                bytes == new.as_bytes() || known == Some(&content_digest(bytes))
            });
            if is_known {
                return Ok(found);
            }
            Err(Failure::usage(format!(
                "`{}` is not as it was added, and it was not touched",
                shown(&folder.path.join(name))
            ))
            .with_hint("keep your changes in a file with another name, remove this one and add the package again"))
        };
        Ok(Found {
            source: mine(&self.source, &self.body.source)?,
            cases: mine(&self.cases, &self.body.cases)?,
        })
    }

    fn are_there(&self, found: &Found) -> bool {
        found.source.as_deref() == Some(self.body.source.as_bytes())
            && found.cases.as_deref() == Some(self.body.cases.as_bytes())
    }

    fn write(&self, place: &Place) -> Result<(), Failure> {
        let (folder, made) = place.make_inside(self.owner)?;
        let written = folder.write_all(&[
            (&self.cases, self.body.cases.as_bytes()),
            (&self.source, self.body.source.as_bytes()),
        ]);
        if written.is_err() && made {
            place.remove_folder(self.owner);
        }
        written
    }

    fn hashes(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            (
                self.source.clone(),
                content_digest(self.body.source.as_bytes()),
            ),
            (
                self.cases.clone(),
                content_digest(self.body.cases.as_bytes()),
            ),
        ])
    }
}

fn changes(
    incoming: &Incoming,
    facts: &PartFacts,
    found: &Found,
    locked: Option<&Locked>,
) -> Changes {
    let (Some(locked), Some(source)) = (locked, &found.source) else {
        return Changes::default();
    };
    let cases = found.cases.as_deref().unwrap_or_default();
    let before = part_use(
        &incoming.release.name,
        &String::from_utf8_lossy(source),
        &String::from_utf8_lossy(cases),
    );
    let before = before.map(|used| used.facts.allows).unwrap_or_default();
    let more = facts.allows.iter().filter(|allow| !before.contains(allow));
    Changes {
        since: Some(locked.version),
        more: more.cloned().collect(),
        notes: between_versions(locked.version, incoming.release.version)
            .into_iter()
            .collect(),
    }
}

fn text_lines(source: &str) -> Vec<ScreenLine> {
    let width = source.lines().count().to_string().len();
    let lines = source.lines().zip(1..);
    lines
        .map(|(line, number): (&str, usize)| ScreenLine::quoted(&format!("{number:>width$}"), line))
        .collect()
}

fn how_to_use(name: &str, used: &PartUse) -> Vec<ScreenLine> {
    let facts = &used.facts;
    let result = if facts.returns { ", into answer" } else { "" };
    let mut lines = vec![
        ScreenLine::own("To use it, write in your program:"),
        ScreenLine::own(format!("  {}, using {name}{result}", facts.phrase)),
    ];
    if facts.allows.is_empty() {
        lines.push(ScreenLine::own("It only thinks: it asks for nothing else."));
        return lines;
    }
    lines.push(ScreenLine::own(
        "It does more than think, so your program needs these lines in its header:",
    ));
    let allows = facts.allows.iter();
    lines.extend(allows.map(|allow| ScreenLine::own(format!("  {allow}"))));
    lines.extend(node_lines(used).into_iter().map(ScreenLine::own));
    lines
}

fn node_lines(used: &PartUse) -> Vec<String> {
    let quoted = |nodes: Vec<&String>| {
        let nodes: Vec<String> = nodes.iter().map(|node| format!("`{node}`")).collect();
        (!nodes.is_empty()).then(|| join_with(&nodes, "and"))
    };
    let (named, free) = used
        .facts
        .nodes
        .iter()
        .partition(|node| used.names.contains(node));
    let free = quoted(free).map(|nodes| {
        format!("In them {nodes} is the name in its cases: write the name of your node, and that chooses it.")
    });
    let named = quoted(named).map(|nodes| {
        format!("Its text names {nodes}, so it only works with a node of yours with that name.")
    });
    free.into_iter().chain(named).collect()
}

fn waiting(incoming: &Incoming, changes: &Changes, body: &PartBody, used: &PartUse) -> Failure {
    let name = &incoming.release.name;
    Failure::new(
        ErrorCode::PendingApproval,
        format!(
            "part `{name}` was not copied: it waits for approval at digest {}",
            incoming.tree
        ),
    )
    .with_hint(format!(
        "approve with: grusmi add {} --digest {}",
        quoted(&incoming.from),
        incoming.tree
    ))
    .with_data("kind", json!("part"))
    .with_data("name", json!(name))
    .with_data("digest", json!(incoming.tree))
    .with_data("package", incoming.facts(changes))
    .with_data("text", json!(body.source))
    .with_data("allows", json!(used.facts.allows))
    .with_data("names_nodes", json!(used.names))
}

pub(crate) fn add(
    incoming: &Incoming,
    body: &PartBody,
    place: &Place,
    lock: &LockFile,
    consent: &Consent,
    context: &mut Context<'_>,
    out: &mut impl Write,
) -> Result<Added, Failure> {
    let name = &incoming.release.name;
    let used = part_use(name, &body.source, &body.cases).map_err(|reason| {
        Failure::package(format!(
            "{name} does not compile with this grusmi: {}",
            printable(&reason)
        ))
    })?;
    let files = Files::new(name, body);
    let locked = lock.find(name);
    let found = files.find(place, locked)?;
    let changes = changes(incoming, &used.facts, &found, locked);
    let path = place.path.join(files.owner).join(&files.source);
    let path = shown(path.strip_prefix(".").unwrap_or(&path));
    let are_there = files.are_there(&found);
    if !are_there {
        if *consent == Consent::Asked && context.interactive() {
            let mut lines = incoming.header(&changes);
            lines.extend(text_lines(&body.source));
            lines.push(ScreenLine::own(""));
            print_text(out, &fitted(&lines, context.width()).join("\n"))?;
            let verb = if found.source.is_some() {
                "Replace"
            } else {
                "Copy it to"
            };
            if !context.asks(&format!("{verb} {path}?"), out)? {
                return Err(waiting(incoming, &changes, body, &used));
            }
        } else if *consent == Consent::Asked {
            return Err(waiting(incoming, &changes, body, &used));
        }
        if files.find(place, locked)? != found {
            return Err(Failure::usage(format!(
                "{path} changed while it was being added; run the command again"
            )));
        }
        files.write(place)?;
    }
    LockFile::record(place, incoming.locked(files.hashes()))?;
    let state = if are_there { "already there" } else { "copied" };
    let mut lines = vec![ScreenLine::own(format!(
        "part {name} {}: {path}",
        if are_there {
            "was already there"
        } else {
            "copied"
        }
    ))];
    lines.extend(how_to_use(name, &used));
    let mut value = incoming.facts(&changes);
    value["state"] = json!(state);
    value["path"] = json!(path);
    value["allows"] = json!(used.facts.allows);
    value["names_nodes"] = json!(used.names);
    Ok(Added {
        text: fitted(&lines, context.width()),
        value,
    })
}
