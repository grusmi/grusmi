use serde::{Deserialize, Serialize};

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Confidentiality {
    Public,
    #[default]
    Confidential,
}

impl Confidentiality {
    pub fn join(self, other: Confidentiality) -> Confidentiality {
        self.max(other)
    }
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Trust {
    Trusted,
    #[default]
    Untrusted,
}

impl Trust {
    pub fn join(self, other: Trust) -> Trust {
        self.max(other)
    }
}
