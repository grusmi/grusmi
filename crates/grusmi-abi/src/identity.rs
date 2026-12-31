use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::destinations::is_address;
use crate::device::OpSpec;
use crate::join_with;
use crate::network::{HTTP_DRIVER, MAIL_DRIVER};
use crate::node::{FILES_DRIVER, NodeManifest};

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
            0 => Ok(()),
            1 => write!(formatter, ", secret {}", self.secrets_told()),
            _ => write!(formatter, ", secrets {}", self.secrets_told()),
        }
    }
}
