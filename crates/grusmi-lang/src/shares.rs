use std::collections::BTreeSet;
use std::mem::discriminant;

use grusmi_abi::destinations::canonical;
use grusmi_abi::exe::Share;
use grusmi_abi::flows::{Flow, Sink, Source, flows};
use grusmi_abi::places::Places;
use grusmi_abi::{Executable, join_with};

use crate::CompileError;
use crate::header::keyword_rest;
use crate::lines::Line;
use crate::phrases::Phrases;

pub(crate) const SHARE: &str = "Share";
const WITH: &str = " with ";
const IN: &str = " in ";

pub(crate) fn share_rest(line: &Line) -> Option<&str> {
    keyword_rest(&line.text, SHARE)
}

pub(crate) fn refuse_share(line: &Line) -> Result<(), CompileError> {
    if share_rest(line).is_none() {
        return Ok(());
    }
    Err(CompileError::new(
        line.number,
        "Share goes in the header, before the first step; to ask a model instead, start with another word",
    ))
}

fn placed(text: &str) -> Option<(String, Option<String>)> {
    let is_word = |text: &str| !text.is_empty() && !text.contains(char::is_whitespace);
    let (name, node) = match text.split_once(IN) {
        Some((name, node)) => (name, Some(node)),
        None => (text, None),
    };
    (is_word(name) && node.is_none_or(is_word)).then(|| (name.to_owned(), node.map(str::to_owned)))
}

pub(crate) fn parse_share(line: u32, rest: &str) -> Result<Share, CompileError> {
    rest.split_once(WITH)
        .and_then(|(source, destination)| Some((placed(source)?, placed(destination)?)))
        .map(
            |((source, source_node), (destination, destination_node))| Share {
                line,
                source,
                source_node,
                destination,
                destination_node,
            },
        )
        .ok_or_else(|| {
            CompileError::new(line, "a share must read Share <source> with <destination>")
        })
}

fn kind_of(source: &Source) -> String {
    match source {
        Source::Path { .. } => "a file or a folder".to_owned(),
        Source::Host { .. } => "a site".to_owned(),
        Source::Node(node) => format!("what the node {node} gives"),
        Source::Input(_) => "an input".to_owned(),
        Source::Operator => "what the operator answers".to_owned(),
        Source::Model => "what a model writes".to_owned(),
        Source::Unknown => "an unknown source".to_owned(),
    }
}

fn check_one_kind(name: &str, named: &[&Source]) -> Result<(), String> {
    let mut sources = named.to_vec();
    sources.sort_by_key(|source| !matches!(source, Source::Input(_)));
    let Some((first, others)) = sources.split_first() else {
        return Ok(());
    };
    let other = others
        .iter()
        .find(|source| discriminant(**source) != discriminant(*first));
    let Some(other) = other else {
        return Ok(());
    };
    let remedy = if matches!(first, Source::Input(_)) {
        "rename the input to share one of them"
    } else {
        "a Share names only one"
    };
    Err(format!(
        "{name} is {} and also {}: {remedy}",
        kind_of(first),
        kind_of(other)
    ))
}

fn only_node<'n>(
    nodes: impl Iterator<Item = &'n str>,
    problem: &str,
    choosing: impl Fn(String) -> Share,
) -> Result<Option<String>, String> {
    let nodes: BTreeSet<String> = nodes.map(str::to_owned).collect();
    if nodes.len() < 2 {
        return Ok(nodes.into_iter().next());
    }
    let nodes: Vec<String> = nodes.into_iter().collect();
    let choices: Vec<String> = nodes
        .iter()
        .map(|node| choosing(node.clone()).to_string())
        .collect();
    Err(format!(
        "{problem} {}: choose one with {}",
        join_with(&nodes, "and"),
        choices.join(" or ")
    ))
}

fn settled(written: &Share, places: &Places, found: &[Flow]) -> Result<Share, String> {
    let sources = places.sources_named(&written.source);
    check_one_kind(&written.source, &sources)?;
    let mut share = written.clone();
    if share.source_node.is_none() {
        let nodes = sources.iter().filter_map(|source| source.chosen_node());
        share.source_node = only_node(nodes, &format!("{} is in", written.source), |node| Share {
            source_node: Some(node),
            ..written.clone()
        })?;
    }
    let sinks = places.sinks_named(&written.destination);
    let is_a_site = sinks.iter().any(|sink| matches!(sink, Sink::Host(_)));
    let nodes: Vec<&str> = sinks.iter().filter_map(|sink| sink.chosen_node()).collect();
    if share.destination_node.is_none() && is_a_site && !nodes.is_empty() {
        return Err(format!(
            "{} is a site and also a destination of {}: a Share names only one",
            written.destination, nodes[0]
        ));
    }
    if share.destination_node.is_none() {
        let problem = format!("{} is served by", written.destination);
        share.destination_node = only_node(nodes.into_iter(), &problem, |node| Share {
            destination_node: Some(node),
            ..written.clone()
        })?;
    }
    if sources
        .iter()
        .any(|source| matches!(source, Source::Host { .. }))
    {
        share.source.make_ascii_lowercase();
    }
    if is_a_site && share.destination_node.is_none() {
        share.destination.make_ascii_lowercase();
    }
    if found
        .iter()
        .any(|flow| share.covers(&flow.source, &flow.sink))
    {
        return Ok(share);
    }
    let (source, destination) = ends(written);
    Err(format!(
        "no data of {source} goes to {destination} in this program: remove the Share"
    ))
}

fn ends(share: &Share) -> (String, String) {
    let end = |name: &str, node: &Option<String>| match node {
        Some(node) => format!("{name}{IN}{node}"),
        None => name.to_owned(),
    };
    (
        end(&share.source, &share.source_node),
        end(&share.destination, &share.destination_node),
    )
}

pub fn settle_shares(executable: &mut Executable, phrases: &Phrases) -> Result<(), CompileError> {
    let facts = |op: &str| phrases.facts(op);
    let found = flows(executable, &facts);
    let places = Places::of(executable, &found, &facts);
    let mut shares: Vec<Share> = Vec::new();
    for written in &executable.shares {
        let written = &Share {
            destination: canonical(&written.destination),
            ..written.clone()
        };
        let refused = |message: String| CompileError::new(written.line, message);
        let share = settled(written, &places, &found).map_err(refused)?;
        if shares.iter().any(|known| ends(known) == ends(&share)) {
            let (source, destination) = ends(written);
            return Err(refused(format!(
                "this program already shares {source} with {destination}"
            )));
        }
        shares.push(share);
    }
    executable.shares = shares;
    Ok(())
}
