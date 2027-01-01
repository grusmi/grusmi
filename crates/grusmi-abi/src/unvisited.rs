use serde::{Deserialize, Serialize};

const NOBODY: &str = "No node here goes there";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Way {
    pub node: String,
    pub write: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unvisited {
    pub line: u32,
    pub place: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_an_agent: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ways: Vec<Way>,
}

impl Unvisited {
    pub fn told(&self) -> String {
        let place = &self.place;
        let who = if self.by_an_agent {
            format!("this agent does not go to {place}")
        } else {
            format!("a model does this line, and it does not go to {place}")
        };
        let ways: Vec<String> = self
            .ways
            .iter()
            .map(|Way { node, write }| format!("{node} goes there: write {write}"))
            .collect();
        if ways.is_empty() {
            return format!("{who}. {NOBODY}");
        }
        format!("{who}. {}", ways.join("; "))
    }
}
