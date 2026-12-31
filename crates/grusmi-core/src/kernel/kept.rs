use std::collections::BTreeMap;

use grusmi_abi::exe::lists_a_folder;
use grusmi_abi::flows::{Taint, node_of};
use grusmi_abi::{ToolCall, normalize_path};
use serde_json::Value;

const ROOT: &str = "";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Place {
    node: String,
    path: Option<String>,
}

fn holds(folder: &str, path: &str) -> bool {
    folder == ROOT
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

impl Place {
    pub(super) fn of(call: &ToolCall, resolved: Option<&str>) -> Place {
        let path = match (resolved, call.arguments.get("path")) {
            (Some(path), _) => Some(path.to_owned()),
            (None, Some(Value::String(path))) => normalize_path(path),
            (None, None) if lists_a_folder(&call.name) => Some(ROOT.to_owned()),
            (None, _) => None,
        };
        Place {
            node: node_of(&call.name).to_owned(),
            path,
        }
    }

    fn touches(&self, other: &Place) -> bool {
        let meets = match (&self.path, &other.path) {
            (Some(one), Some(other)) => holds(one, other) || holds(other, one),
            _ => true,
        };
        self.node == other.node && meets
    }
}

#[derive(Default)]
pub(super) struct Kept(BTreeMap<Place, Taint>);

impl Kept {
    pub(super) fn keep(&mut self, place: Place, origins: Taint) {
        self.0.entry(place).or_default().absorb(&origins);
    }

    pub(super) fn found(&self, place: &Place) -> Taint {
        self.0
            .iter()
            .filter(|(known, _)| known.touches(place))
            .fold(Taint::default(), |found, (_, origins)| found.with(origins))
    }
}
