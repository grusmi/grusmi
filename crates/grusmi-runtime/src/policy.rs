use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::exe::valid_op;
use grusmi_abi::{ANY_OP, Action, Mode, Policy, Rule, is_syscall_op};
use serde::{Deserialize, Serialize};

fn allow() -> Action {
    Action::Allow
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileFile {
    #[serde(default)]
    pub mode: Mode,
    #[serde(default = "allow")]
    pub default: Action,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Rule>,
}

fn is_builtin_op(op: &str) -> bool {
    op == ANY_OP || is_syscall_op(op)
}

fn check_ops(rules: &[Rule]) -> Result<(), String> {
    match rules
        .iter()
        .find(|rule| !is_builtin_op(&rule.op) && !valid_op(&rule.op))
    {
        Some(rule) => Err(format!(
            "rule `{}` names invalid operation `{}`",
            rule.name, rule.op
        )),
        None => Ok(()),
    }
}

fn unoffered(source: &str, rules: &[Rule], offered: &BTreeSet<String>) -> Vec<String> {
    rules
        .iter()
        .filter(|rule| !is_builtin_op(&rule.op) && !offered.contains(&rule.op))
        .map(|rule| {
            format!(
                "{source}: rule `{}` names `{}`, which no node offers",
                rule.name, rule.op
            )
        })
        .collect()
}

pub fn check_rule_name(
    profiles: &BTreeMap<String, ProfileFile>,
    node: &str,
    own: &str,
    shown: &str,
) -> Result<(), String> {
    for (name, profile) in profiles {
        if let Some(rule) = profile.rules.iter().find(|rule| rule.op == own) {
            return Err(format!(
                "profile `{name}`: rule `{}` names `{own}`, and the node `{node}` offers it as `{shown}`: write op = \"{shown}\" in the rule",
                rule.name
            ));
        }
    }
    Ok(())
}

pub fn check_profiles(profiles: &BTreeMap<String, ProfileFile>) -> Result<(), String> {
    for (name, profile) in profiles {
        let policy = Policy {
            profile: name.clone(),
            mode: profile.mode,
            default: profile.default,
            rules: profile.rules.clone(),
        };
        policy
            .validate()
            .map_err(|error| format!("profile `{name}`: {error}"))?;
        check_ops(&profile.rules).map_err(|error| format!("profile `{name}`: {error}"))?;
    }
    Ok(())
}

pub fn resolve_policy(
    profiles: &BTreeMap<String, ProfileFile>,
    profile: Option<&str>,
) -> Result<Policy, String> {
    let Some(name) = profile else {
        return Ok(Policy::default());
    };
    let found = profiles
        .get(name)
        .ok_or_else(|| format!("unknown policy profile `{name}`"))?;
    Ok(Policy {
        profile: name.to_owned(),
        mode: found.mode,
        default: found.default,
        rules: found.rules.clone(),
    })
}

fn unfiltered(rule: &Rule) -> bool {
    rule.path.is_none() && rule.kind.is_none() && rule.resource.is_none()
}

fn shadowed(source: &str, rules: &[Rule]) -> Vec<String> {
    rules
        .iter()
        .enumerate()
        .filter_map(|(index, rule)| {
            rules[..index]
                .iter()
                .find(|earlier| {
                    unfiltered(earlier) && (earlier.op == rule.op || earlier.op == ANY_OP)
                })
                .map(|earlier| {
                    format!(
                        "{source}: rule `{}` never applies: rule `{}` comes first and covers it",
                        rule.name, earlier.name
                    )
                })
        })
        .collect()
}

pub fn profile_warnings(
    profiles: &BTreeMap<String, ProfileFile>,
    offered: &BTreeSet<String>,
) -> Vec<String> {
    profiles
        .iter()
        .flat_map(|(name, profile)| {
            let source = format!("profile `{name}`");
            let mut warnings = shadowed(&source, &profile.rules);
            warnings.extend(unoffered(&source, &profile.rules, offered));
            warnings
        })
        .collect()
}
