use std::collections::BTreeSet;

use crate::destinations::written_destinations;
use crate::exe::{Executable, Share};
use crate::flows::{Flow, OpFacts, Sink, Source, node_of};
use crate::{LineTable, is_syscall};

pub struct Places {
    sources: BTreeSet<Source>,
    sinks: BTreeSet<Sink>,
    line_table: LineTable,
}

fn overlap(one: &str, other: &str) -> bool {
    let holds = |outer: &str, inner: &str| outer.ends_with('/') && inner.starts_with(outer);
    one == other || holds(one, other) || holds(other, one)
}

fn placed(name: String, node: Option<&str>) -> String {
    match node {
        Some(node) => format!("{name} in {node}"),
        None => name,
    }
}

impl Places {
    pub fn of(
        executable: &Executable,
        found: &[Flow],
        ops: &impl Fn(&str) -> Option<OpFacts>,
    ) -> Places {
        let inputs = executable.inputs.iter();
        let given = executable.can.iter().filter(|held| !is_syscall(&held.op));
        let written = written_destinations(executable, ops);
        Places {
            sources: inputs
                .map(|input| Source::Input(input.name.clone()))
                .chain([Source::Operator, Source::Model])
                .chain(given.map(|held| Source::at(&held.op, held.scope.as_ref())))
                .chain(found.iter().map(|flow| flow.source.clone()))
                .collect(),
            sinks: written
                .into_iter()
                .map(|written| Sink::Address {
                    node: node_of(&written.op).to_owned(),
                    address: written.address,
                })
                .chain(found.iter().map(|flow| flow.sink.clone()))
                .collect(),
            line_table: executable.line_table.clone(),
        }
    }

    pub fn label(&self, line: u32) -> String {
        self.line_table.label(line)
    }

    pub fn sources_named(&self, name: &str) -> Vec<&Source> {
        let sources = self.sources.iter();
        sources
            .filter(|source| source.is_named(name, source.chosen_node()))
            .collect()
    }

    pub fn sinks_named(&self, name: &str) -> Vec<&Sink> {
        let sinks = self.sinks.iter();
        sinks
            .filter(|sink| sink.is_named(name, sink.chosen_node()))
            .collect()
    }

    fn source_node<'n>(&self, name: &str, node: Option<&'n str>) -> Option<&'n str> {
        node.filter(|chosen| {
            self.sources.iter().any(|other| match other {
                Source::Path { node, path } => node != chosen && overlap(path, name),
                _ => false,
            })
        })
    }

    fn sink_node<'n>(&self, name: &str, node: Option<&'n str>) -> Option<&'n str> {
        node.filter(|chosen| {
            let mut named = self.sinks_named(name).into_iter();
            named.any(|other| other.chosen_node() != Some(chosen))
        })
    }

    pub fn source(&self, source: &Source) -> String {
        let name = source.to_string();
        let node = self.source_node(&name, source.chosen_node());
        placed(name, node)
    }

    pub fn sink(&self, sink: &Sink) -> String {
        let name = sink.to_string();
        let node = self.sink_node(&name, sink.chosen_node());
        placed(name, node)
    }

    pub fn share(&self, share: &Share) -> String {
        let source = self.source_node(&share.source, share.source_node.as_deref());
        let destination = self.sink_node(&share.destination, share.destination_node.as_deref());
        Share {
            source_node: source.map(str::to_owned),
            destination_node: destination.map(str::to_owned),
            ..share.clone()
        }
        .to_string()
    }
}
