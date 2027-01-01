use std::collections::BTreeMap;
use std::num::{NonZeroU64, NonZeroUsize};

use grusmi_abi::command::{Command, CommandOn, CommandResult, RUN_NODE};
use grusmi_abi::{Confidentiality, DriverClass, Isolation, NodeManifest};
use grusmi_devices::{CopyLimits, RUN_DRIVER, commands_manifest};
use serde::{Deserialize, Serialize};

const PODMAN: &str = "podman";
const AT_ONCE: NonZeroUsize = NonZeroUsize::new(2).unwrap();
const SERVERS_AT_ONCE: NonZeroUsize = NonZeroUsize::new(4).unwrap();
const MEMORY_MB: NonZeroU64 = NonZeroU64::new(256).unwrap();
const SECONDS: NonZeroU64 = NonZeroU64::new(60).unwrap();

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct BoxesFile {
    pub podman: String,
    pub at_once: NonZeroUsize,
    pub servers_at_once: NonZeroUsize,
}

impl Default for BoxesFile {
    fn default() -> BoxesFile {
        BoxesFile {
            podman: PODMAN.to_owned(),
            at_once: AT_ONCE,
            servers_at_once: SERVERS_AT_ONCE,
        }
    }
}

impl BoxesFile {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.podman.is_empty() {
            return Err("[boxes] podman cannot be empty".to_owned());
        }
        Ok(())
    }
}

const LARGEST_COPY: NonZeroU64 = NonZeroU64::new(1 << 30).unwrap();
const MOST_FILES: NonZeroU64 = NonZeroU64::new(100_000).unwrap();

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CopiesFile {
    pub max_bytes: NonZeroU64,
    pub max_files: NonZeroU64,
}

impl Default for CopiesFile {
    fn default() -> CopiesFile {
        CopiesFile {
            max_bytes: LARGEST_COPY,
            max_files: MOST_FILES,
        }
    }
}

impl CopiesFile {
    pub fn limits(&self) -> CopyLimits {
        CopyLimits {
            max_bytes: self.max_bytes.get(),
            max_files: self.max_files.get(),
        }
    }
}

fn confidential() -> bool {
    true
}

fn memory_mb() -> NonZeroU64 {
    MEMORY_MB
}

fn seconds() -> NonZeroU64 {
    SECONDS
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandFile {
    pub image: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phrase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<CommandResult>,
    #[serde(default = "confidential")]
    pub confidential: bool,
    #[serde(default = "memory_mb")]
    pub memory_mb: NonZeroU64,
    #[serde(default = "seconds")]
    pub seconds: NonZeroU64,
    #[serde(default, skip_serializing_if = "CommandOn::is_data")]
    pub on: CommandOn,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub free: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<toml::Value>,
}

impl CommandFile {
    fn resolve(&self, name: &str) -> Result<Command, String> {
        if self.network.is_some() {
            return Err(format!(
                "command `{name}`: network does not exist yet, a box always runs without it"
            ));
        }
        let command = Command {
            image: self.image.clone(),
            run: self.run.clone(),
            phrase: self
                .phrase
                .clone()
                .unwrap_or_else(|| self.on.phrase(name, self.free)),
            result: self.result.unwrap_or(CommandResult::by_default(self.free)),
            confidential: self.confidential,
            memory_mb: self.memory_mb,
            seconds: self.seconds,
            on: self.on,
            protected: self.protected.clone(),
            free: self.free,
        };
        command.check(name)?;
        Ok(command)
    }
}

fn encoded(command: &Command) -> Result<String, String> {
    serde_json::to_string(command).map_err(|error| error.to_string())
}

pub(crate) fn run_node(
    files: &BTreeMap<String, CommandFile>,
) -> Result<Option<NodeManifest>, String> {
    if files.is_empty() {
        return Ok(None);
    }
    let settings = files
        .iter()
        .map(|(name, file)| Ok((name.clone(), encoded(&file.resolve(name)?)?)))
        .collect::<Result<BTreeMap<String, String>, String>>()?;
    Ok(Some(NodeManifest {
        name: RUN_NODE.to_owned(),
        driver: RUN_DRIVER.to_owned(),
        class: DriverClass::Device,
        max_confidentiality: Confidentiality::Confidential,
        settings,
        secrets: Vec::new(),
        network: Vec::new(),
        paths: Vec::new(),
        commit: Vec::new(),
        isolation: Isolation::Full,
        core: None,
        server_box: None,
        session: None,
        signed_in: None,
        ops: Vec::new(),
    }))
}

pub fn check_not_run(node: &NodeManifest) -> Result<(), String> {
    let taken = if node.name == RUN_NODE {
        "that name".to_owned()
    } else if node.driver == RUN_DRIVER {
        format!("the driver `{RUN_DRIVER}`")
    } else {
        return Ok(());
    };
    Err(format!(
        "node `{}`: {taken} belongs to the commands of the operator, written in [commands.<name>]",
        node.name
    ))
}

pub fn node_commands(node: &NodeManifest) -> Result<BTreeMap<String, Command>, String> {
    if node.driver != RUN_DRIVER {
        return Ok(BTreeMap::new());
    }
    let commands = node
        .settings
        .iter()
        .map(|(name, text)| {
            let command: Command =
                serde_json::from_str(text).map_err(|error| format!("command `{name}`: {error}"))?;
            command.check(name)?;
            Ok((name.clone(), command))
        })
        .collect::<Result<BTreeMap<String, Command>, String>>()?;
    commands_manifest(&commands).check()?;
    Ok(commands)
}
