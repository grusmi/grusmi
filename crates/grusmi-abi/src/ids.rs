use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Pid(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct JobId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TurnId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TimerId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CoreId(pub String);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DomainId(pub String);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Feature(pub String);

impl CoreId {
    pub fn new(id: impl Into<String>) -> CoreId {
        CoreId(id.into())
    }
}

impl DomainId {
    pub fn new(id: impl Into<String>) -> DomainId {
        DomainId(id.into())
    }
}

pub const STRUCTURED_OUTPUT: &str = "structured_output";

pub const VISION: &str = "vision";

pub const FEATURES: [&str; 8] = [
    "completion",
    "tools",
    VISION,
    "thinking",
    "embedding",
    "long_context",
    "classify",
    STRUCTURED_OUTPUT,
];

impl Feature {
    pub fn new(name: impl Into<String>) -> Feature {
        Feature(name.into())
    }

    pub fn known(&self) -> bool {
        FEATURES.contains(&self.0.as_str())
            || self
                .0
                .strip_prefix("x-")
                .is_some_and(|rest| !rest.is_empty())
    }

    pub fn check(features: &[Feature]) -> Result<(), String> {
        match features.iter().find(|feature| !feature.known()) {
            None => Ok(()),
            Some(unknown) => Err(format!(
                "unknown feature `{}`; use one of {} or a name starting with x-",
                unknown.0,
                FEATURES.join(", ")
            )),
        }
    }
}
