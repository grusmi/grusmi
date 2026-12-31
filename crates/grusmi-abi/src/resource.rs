use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockMode {
    Read,
    Write,
    Use,
}

impl fmt::Display for LockMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            LockMode::Read => "read",
            LockMode::Write => "write",
            LockMode::Use => "use",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Grant {
    Tool(Option<String>),
    Resource {
        class: Option<String>,
        read_only: bool,
    },
}

pub fn valid_class_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn pattern(text: &str) -> Result<Option<String>, ()> {
    if text == "*" {
        return Ok(None);
    }
    if valid_class_name(text) {
        Ok(Some(text.to_owned()))
    } else {
        Err(())
    }
}

fn matches(pattern: &Option<String>, name: &str) -> bool {
    pattern.as_deref().is_none_or(|expected| expected == name)
}

fn wider(outer: &Option<String>, inner: &Option<String>) -> bool {
    match (outer, inner) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(outer), Some(inner)) => outer == inner,
    }
}

impl Grant {
    pub fn parse(text: &str) -> Result<Grant, String> {
        let invalid = || {
            format!(
                "invalid capability `{text}`: use tool:<name>, resource:<class> or resource:<class>:read"
            )
        };
        let parts: Vec<&str> = text.split(':').collect();
        match parts.as_slice() {
            ["tool", name] => pattern(name).map(Grant::Tool).map_err(|()| invalid()),
            ["resource", class] => pattern(class)
                .map(|class| Grant::Resource {
                    class,
                    read_only: false,
                })
                .map_err(|()| invalid()),
            ["resource", class, "read"] => pattern(class)
                .map(|class| Grant::Resource {
                    class,
                    read_only: true,
                })
                .map_err(|()| invalid()),
            _ => Err(invalid()),
        }
    }

    pub fn covers(&self, other: &Grant) -> bool {
        match (self, other) {
            (Grant::Tool(outer), Grant::Tool(inner)) => wider(outer, inner),
            (
                Grant::Resource {
                    class: outer,
                    read_only: outer_read,
                },
                Grant::Resource {
                    class: inner,
                    read_only: inner_read,
                },
            ) => wider(outer, inner) && (!outer_read || *inner_read),
            _ => false,
        }
    }

    pub fn allows_tool(grants: &[Grant], name: &str) -> bool {
        grants
            .iter()
            .any(|grant| matches!(grant, Grant::Tool(pattern) if matches(pattern, name)))
    }

    pub fn allows_resource(grants: &[Grant], class: &str, mode: LockMode) -> bool {
        grants.iter().any(|grant| match grant {
            Grant::Resource {
                class: pattern,
                read_only,
            } => matches(pattern, class) && (!read_only || mode == LockMode::Read),
            Grant::Tool(_) => false,
        })
    }

    pub fn everything() -> Vec<Grant> {
        vec![
            Grant::Tool(None),
            Grant::Resource {
                class: None,
                read_only: false,
            },
        ]
    }
}

pub fn uncovered(ceiling: &[Grant], requested: &[Grant]) -> Option<Grant> {
    requested
        .iter()
        .find(|wanted| !ceiling.iter().any(|held| held.covers(wanted)))
        .cloned()
}

impl fmt::Display for Grant {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = |pattern: &Option<String>| pattern.clone().unwrap_or_else(|| "*".to_owned());
        match self {
            Grant::Tool(pattern) => write!(formatter, "tool:{}", name(pattern)),
            Grant::Resource { class, read_only } => {
                write!(formatter, "resource:{}", name(class))?;
                if *read_only {
                    formatter.write_str(":read")?;
                }
                Ok(())
            }
        }
    }
}

impl TryFrom<String> for Grant {
    type Error = String;

    fn try_from(text: String) -> Result<Grant, String> {
        Grant::parse(&text)
    }
}

impl From<Grant> for String {
    fn from(grant: Grant) -> String {
        grant.to_string()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockClass {
    pub capacity: u32,
    pub rw: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassSpec {
    pub name: String,
    pub lock: LockClass,
}
