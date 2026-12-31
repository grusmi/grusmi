use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{Dur, operation_label, valid_name};

pub const OP_CLONE: &str = "clone";
pub const OP_ACQUIRE: &str = "acquire";
pub const ANY_OP: &str = "*";
pub const SYSCALL_OPS: [&str; 2] = [OP_CLONE, OP_ACQUIRE];

const MAX_ASK: Dur = Dur::from_hours(24);
const MIN_ASK: Dur = Dur::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Allow,
    Ask,
    Deny,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Enforce,
    Complain,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub name: String,
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    pub action: Action,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Dur>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otherwise: Option<Action>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub profile: String,
    #[serde(default)]
    pub mode: Mode,
    pub default: Action,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Rule>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub action: Action,
    pub rule: Option<String>,
    pub timeout: Option<Dur>,
    pub otherwise: Action,
}

pub fn is_syscall_op(op: &str) -> bool {
    SYSCALL_OPS.contains(&op)
}

pub fn normalize_path(path: &str) -> Option<String> {
    if path.starts_with('/') {
        return None;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

fn segment_match(pattern: &[char], text: &[char]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some(('*', rest)) => (0..=text.len()).any(|skip| segment_match(rest, &text[skip..])),
        Some(('?', rest)) => !text.is_empty() && segment_match(rest, &text[1..]),
        Some((first, rest)) => text.first() == Some(first) && segment_match(rest, &text[1..]),
    }
}

fn segments_match(pattern: &[&str], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|skip| segments_match(rest, &path[skip..])),
        Some((first, rest)) => path.split_first().is_some_and(|(head, tail)| {
            let pattern: Vec<char> = first.chars().collect();
            let text: Vec<char> = head.chars().collect();
            segment_match(&pattern, &text) && segments_match(rest, tail)
        }),
    }
}

pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pattern: Vec<&str> = pattern.split('/').filter(|part| !part.is_empty()).collect();
    let path: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    segments_match(&pattern, &path)
}

impl Operation {
    pub fn target(&self) -> &str {
        [&self.path, &self.kind, &self.resource]
            .into_iter()
            .find_map(Option::as_deref)
            .unwrap_or_default()
    }

    fn named(op: &str) -> Operation {
        Operation {
            op: op.to_owned(),
            path: None,
            kind: None,
            resource: None,
            message: None,
        }
    }

    pub fn tool(name: &str, path: Option<&str>) -> Operation {
        Operation {
            path: path.map(|path| normalize_path(path).unwrap_or_else(|| path.to_owned())),
            ..Operation::named(name)
        }
    }

    pub fn fetching(name: &str, url: &str) -> Operation {
        Operation {
            path: Some(url.to_owned()),
            ..Operation::named(name)
        }
    }

    pub fn cloning(kind: &str) -> Operation {
        Operation {
            kind: Some(kind.to_owned()),
            ..Operation::named(OP_CLONE)
        }
    }

    pub fn acquire(resource: &str) -> Operation {
        Operation {
            resource: Some(resource.to_owned()),
            ..Operation::named(OP_ACQUIRE)
        }
    }

    pub fn describe(&self) -> String {
        let shown: Vec<&str> = [self.target(), self.message.as_deref().unwrap_or_default()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect();
        operation_label(&self.op, &shown.join(", "))
    }
}

fn filter_matches(filter: &Option<String>, value: &Option<String>, glob: bool) -> bool {
    match (filter, value) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(filter), Some(value)) if glob => glob_match(filter, value),
        (Some(filter), Some(value)) => filter == value,
    }
}

impl Rule {
    pub fn matches(&self, operation: &Operation) -> bool {
        (self.op == ANY_OP || self.op == operation.op)
            && filter_matches(&self.path, &operation.path, true)
            && filter_matches(&self.kind, &operation.kind, false)
            && filter_matches(&self.resource, &operation.resource, false)
    }

    fn decision(&self) -> Decision {
        Decision {
            action: self.action,
            rule: Some(self.name.clone()),
            timeout: self.timeout,
            otherwise: self.otherwise.unwrap_or(Action::Deny),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let name = &self.name;
        if !valid_name(name) {
            return Err(format!(
                "rule name `{name}` must use lowercase letters, digits, `_` or `-`"
            ));
        }
        if let Some(pattern) = &self.path
            && (pattern.is_empty()
                || pattern.starts_with('/')
                || pattern.split('/').any(|part| part == ".."))
        {
            return Err(format!(
                "rule `{name}`: the path pattern `{pattern}` must be relative and stay inside its root"
            ));
        }
        let any = self.op == ANY_OP;
        let misplaced = [
            ("path", self.path.is_some(), any || !is_syscall_op(&self.op)),
            ("kind", self.kind.is_some(), any || self.op == OP_CLONE),
            (
                "resource",
                self.resource.is_some(),
                any || self.op == OP_ACQUIRE,
            ),
        ]
        .into_iter()
        .find(|(_, present, fits)| *present && !fits);
        if let Some((filter, _, _)) = misplaced {
            return Err(format!(
                "rule `{name}`: `{filter}` does not apply to `{}`",
                self.op
            ));
        }
        if self.action == Action::Ask {
            if any || is_syscall_op(&self.op) {
                return Err(format!(
                    "rule `{name}`: ask only applies to tool operations, not `{}`",
                    self.op
                ));
            }
            match self.timeout {
                Some(timeout) if (MIN_ASK..=MAX_ASK).contains(&timeout) => {}
                _ => {
                    return Err(format!(
                        "rule `{name}`: ask needs a timeout between 1s and 24h"
                    ));
                }
            }
            if self.otherwise == Some(Action::Ask) {
                return Err(format!("rule `{name}`: otherwise must be allow or deny"));
            }
        } else if self.otherwise.is_some() || self.timeout.is_some() {
            return Err(format!(
                "rule `{name}`: timeout and otherwise only go with ask"
            ));
        }
        Ok(())
    }
}

fn first_match(rules: &[Rule], operation: &Operation) -> Option<Decision> {
    rules
        .iter()
        .find(|rule| rule.matches(operation))
        .map(Rule::decision)
}

fn check_rules(rules: &[Rule]) -> Result<(), String> {
    let mut names = BTreeSet::new();
    for rule in rules {
        rule.validate()?;
        if !names.insert(rule.name.as_str()) {
            return Err(format!("rule `{}` appears twice", rule.name));
        }
    }
    Ok(())
}

impl Default for Policy {
    fn default() -> Policy {
        Policy {
            profile: "default".to_owned(),
            mode: Mode::Enforce,
            default: Action::Allow,
            rules: Vec::new(),
        }
    }
}

impl Policy {
    pub fn decide(&self, operation: &Operation) -> Decision {
        first_match(&self.rules, operation).unwrap_or(Decision {
            action: self.default,
            rule: None,
            timeout: None,
            otherwise: Action::Deny,
        })
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.default == Action::Ask {
            return Err(format!(
                "profile `{}`: the default must be allow or deny",
                self.profile
            ));
        }
        check_rules(&self.rules)
    }
}
