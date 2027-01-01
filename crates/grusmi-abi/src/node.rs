use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::bridge::NodeOp;
use crate::server_box::ServerBox;
use crate::session::SignedIn;
use crate::{
    CacheKind, Confidentiality, CoreId, CoreSize, CoreSpec, Cost, DriverClass, Dur, Feature,
    Isolation, VISION,
};

pub const FILES_DRIVER: &str = "files";
pub const FILES_NODE: &str = "files";
pub const FILES_PREFIX: &str = "fs";

fn default_family() -> String {
    "openai_compat".to_owned()
}

fn default_features() -> Vec<Feature> {
    vec![Feature::new("completion"), Feature::new("tools")]
}

fn default_concurrency() -> u32 {
    1
}

fn default_context_window() -> u64 {
    32_768
}

fn default_timeout() -> Dur {
    Dur::from_secs(120)
}

pub const LLM_DRIVERS: [&str; 3] = ["openai", "gemini", "anthropic"];

pub const LARGEST_CONTEXT: u64 = 16 * 1024 * 1024;
const LONGEST_ANSWER: Dur = Dur::from_mins(30);

fn free() -> Cost {
    Cost {
        input: 0.0,
        output: 0.0,
        cached_input: 0.0,
        cache_write: None,
    }
}

fn no_cache() -> CacheKind {
    CacheKind::None
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoreProperties {
    #[serde(default = "default_family")]
    pub family: String,
    #[serde(default = "default_features")]
    pub features: Vec<Feature>,
    #[serde(default = "default_concurrency")]
    pub concurrency: u32,
    #[serde(default = "default_context_window")]
    pub context_window: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<NonZeroU32>,
    #[serde(default = "default_timeout")]
    pub timeout: Dur,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_timeout: Option<Dur>,
    #[serde(default = "free")]
    pub cost: Cost,
    #[serde(default)]
    pub size: CoreSize,
    #[serde(default = "no_cache")]
    pub cache: CacheKind,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub images: bool,
}

impl CoreProperties {
    fn offered(&self) -> Vec<Feature> {
        let mut features = self.features.clone();
        let vision = Feature::new(VISION);
        if self.images && !features.contains(&vision) {
            features.push(vision);
        }
        features
    }

    pub fn accepts_images(&self) -> bool {
        self.offered().contains(&Feature::new(VISION))
    }

    pub fn longest_answer(&self) -> Dur {
        self.total_timeout
            .unwrap_or_else(|| self.timeout.max(LONGEST_ANSWER))
    }
}

impl Default for CoreProperties {
    fn default() -> Self {
        CoreProperties {
            family: default_family(),
            features: default_features(),
            concurrency: default_concurrency(),
            context_window: default_context_window(),
            max_output_tokens: None,
            timeout: default_timeout(),
            total_timeout: None,
            cost: free(),
            size: CoreSize::default(),
            cache: no_cache(),
            images: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeManifest {
    pub name: String,
    pub driver: String,
    pub class: DriverClass,
    pub max_confidentiality: Confidentiality,
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    #[serde(default)]
    pub secrets: Vec<String>,
    #[serde(default)]
    pub network: Vec<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commit: Vec<String>,
    #[serde(default, skip_serializing_if = "Isolation::is_full")]
    pub isolation: Isolation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core: Option<CoreProperties>,
    #[serde(default, rename = "box", skip_serializing_if = "Option::is_none")]
    pub server_box: Option<ServerBox>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in: Option<SignedIn>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ops: Vec<NodeOp>,
}

impl NodeManifest {
    pub fn prefix(&self) -> &str {
        if self.driver == FILES_DRIVER && self.name == FILES_NODE {
            FILES_PREFIX
        } else {
            &self.name
        }
    }

    fn folder(&self, base: &Path) -> Option<PathBuf> {
        let root = self.settings.get("root");
        root.filter(|_| self.driver == FILES_DRIVER)
            .map(|root| base.join(root))
    }

    pub fn shares_a_folder_with(&self, other: &NodeManifest, base: &Path) -> bool {
        let folders = self.folder(base).zip(other.folder(base));
        folders.is_some_and(|(one, other)| one.starts_with(&other) || other.starts_with(&one))
    }

    pub fn digest(&self) -> String {
        let bytes = serde_json::to_vec(self).expect("a node manifest always serializes");
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    pub fn core_spec(&self) -> Result<CoreSpec, String> {
        if self.class != DriverClass::Core {
            return Err(format!("node `{}` is not a core", self.name));
        }
        let properties = self
            .core
            .as_ref()
            .ok_or_else(|| format!("core node `{}` has no core properties", self.name))?;
        if properties.context_window > LARGEST_CONTEXT {
            return Err(format!(
                "core `{}` declares a context of {} tokens, and the largest is {LARGEST_CONTEXT}",
                self.name, properties.context_window
            ));
        }
        Ok(CoreSpec {
            id: CoreId::new(self.name.clone()),
            family: properties.family.clone(),
            features: properties.offered(),
            context_window: properties.context_window,
            max_output_tokens: properties.max_output_tokens,
            cost: properties.cost,
            concurrency: properties.concurrency,
            tokens_per_minute: None,
            speed_tps: 0.0,
            cache: properties.cache,
            size: properties.size,
            max_confidentiality: self.max_confidentiality,
        })
    }
}

pub fn shared_folders(nodes: &[NodeManifest], base: &Path) -> Vec<(String, String)> {
    let mut nodes: Vec<&NodeManifest> = nodes.iter().collect();
    nodes.sort_by_key(|node| &node.name);
    let pairs = nodes.iter().enumerate().flat_map(|(index, one)| {
        nodes[index + 1..]
            .iter()
            .filter(|other| one.shares_a_folder_with(other, base))
            .map(|other| (one.name.clone(), other.name.clone()))
    });
    pairs.collect()
}
