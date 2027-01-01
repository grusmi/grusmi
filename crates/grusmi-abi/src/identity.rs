use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::bridge::NodeOp;
use crate::destinations::is_address;
use crate::device::OpSpec;
use crate::join_with;
use crate::network::{HTTP_DRIVER, MAIL_DRIVER};
use crate::node::{FILES_DRIVER, NodeManifest};
use crate::server_box::ServerBox;
use crate::session::SignedIn;

const NOT_SET: &str = "not set";
const NONE: &str = "none";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeIdentity {
    pub driver: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub secrets: BTreeSet<String>,
    #[serde(default, rename = "box", skip_serializing_if = "Option::is_none")]
    pub server_box: Option<ServerBox>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in: Option<SignedIn>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub ops: BTreeSet<NodeOp>,
}

fn only_limits(driver: &str, setting: &str) -> bool {
    match setting {
        "timeout_secs" => true,
        "confidential" => [FILES_DRIVER, MAIL_DRIVER].contains(&driver),
        "hosts" => driver == HTTP_DRIVER,
        _ => false,
    }
}

impl NodeManifest {
    pub fn identity<'o>(&self, ops: impl IntoIterator<Item = &'o OpSpec>) -> NodeIdentity {
        let NodeManifest {
            driver,
            settings,
            secrets,
            name: _,
            class: _,
            max_confidentiality: _,
            network: _,
            paths: _,
            commit: _,
            isolation: _,
            core: _,
            server_box,
            session: _,
            signed_in,
            ops: declared,
        } = self;
        let receivers: BTreeSet<&String> = ops
            .into_iter()
            .flat_map(|op| &op.destinations)
            .filter(|name| is_address(name))
            .collect();
        let tells_who = |name: &String| !receivers.contains(name) && !only_limits(driver, name);
        NodeIdentity {
            driver: driver.clone(),
            settings: settings
                .iter()
                .filter(|(name, _)| tells_who(name))
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
            secrets: secrets.iter().cloned().collect(),
            server_box: server_box.clone(),
            signed_in: signed_in.clone(),
            ops: declared.iter().map(NodeOp::identified).collect(),
        }
    }
}

impl NodeIdentity {
    fn secrets_told(&self) -> String {
        if self.secrets.is_empty() {
            return NONE.to_owned();
        }
        let secrets: Vec<String> = self.secrets.iter().cloned().collect();
        join_with(&secrets, "and")
    }

    fn op(&self, name: &str) -> Option<&NodeOp> {
        self.ops.iter().find(|op| op.name == name)
    }

    fn changes_of_ops(&self, before: &NodeIdentity) -> Vec<String> {
        let ops = before.ops.iter().chain(&self.ops);
        let names: BTreeSet<&str> = ops.map(|op| op.name.as_str()).collect();
        let change = |name: &str| match (before.op(name), self.op(name)) {
            (Some(old), Some(new)) => {
                let fields: Vec<String> = new
                    .changes_since(old)
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                let fields = join_with(&fields, "and");
                (!fields.is_empty()).then(|| format!("its operation {name} has another {fields}"))
            }
            (None, Some(_)) => Some(format!("its operation {name} is new")),
            _ => Some(format!("its operation {name} is gone")),
        };
        names.into_iter().filter_map(change).collect()
    }

    fn change_of_box(&self, before: &NodeIdentity) -> Option<String> {
        match (&before.server_box, &self.server_box) {
            (Some(old), Some(new)) => {
                let fields = join_with(&new.changes_since(old), "and");
                (!fields.is_empty()).then(|| format!("its box has another {fields}"))
            }
            (None, Some(new)) => Some(format!("its server is now in {new}")),
            (Some(_), None) => Some("its server is no longer in a box".to_owned()),
            (None, None) => None,
        }
    }

    fn changes_of_the_account(&self, before: &NodeIdentity) -> Vec<String> {
        match (&before.signed_in, &self.signed_in) {
            (Some(old), Some(new)) => new.changes_since(old),
            (None, Some(new)) => vec![format!("it now signs in as {new}")],
            (Some(old), None) => vec![format!("it no longer signs in as {old}")],
            (None, None) => Vec::new(),
        }
    }

    pub fn changes_since(&self, before: &NodeIdentity) -> Vec<String> {
        let mut changes = Vec::new();
        if self.driver != before.driver {
            changes.push(format!(
                "driver was {} and is {}",
                before.driver, self.driver
            ));
        }
        let names: BTreeSet<&String> = before.settings.keys().chain(self.settings.keys()).collect();
        for name in names {
            let value = |identity: &NodeIdentity| identity.settings.get(name).cloned();
            let (old, new) = (value(before), value(self));
            if old != new {
                let told = |value: Option<String>| value.unwrap_or_else(|| NOT_SET.to_owned());
                changes.push(format!("{name} was {} and is {}", told(old), told(new)));
            }
        }
        if self.secrets != before.secrets {
            changes.push(format!(
                "its secrets were {} and are {}",
                before.secrets_told(),
                self.secrets_told()
            ));
        }
        changes.extend(self.change_of_box(before));
        changes.extend(self.changes_of_the_account(before));
        changes.extend(self.changes_of_ops(before));
        changes
    }
}

impl fmt::Display for NodeIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.driver)?;
        for (name, value) in &self.settings {
            write!(formatter, ", {name} {value}")?;
        }
        match self.secrets.len() {
            0 => {}
            1 => write!(formatter, ", secret {}", self.secrets_told())?,
            _ => write!(formatter, ", secrets {}", self.secrets_told())?,
        }
        if let Some(server_box) = &self.server_box {
            write!(formatter, ", {server_box}")?;
        }
        if let Some(signed_in) = &self.signed_in {
            write!(formatter, ", signed in as {signed_in}")?;
        }
        for op in &self.ops {
            write!(formatter, ", {} calls {} ({})", op.name, op.tool, op.tag())?;
        }
        Ok(())
    }
}
