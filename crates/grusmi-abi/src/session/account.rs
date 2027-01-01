use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::join_with;

const SHORT: usize = 12;
const START: usize = 8;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Account {
    Named {
        user: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    Unnamed {
        since_ms: u64,
    },
}

type Key<'a> = (Option<(&'a str, Option<&'a str>)>, u64);

fn shortened(id: &str) -> String {
    if id.chars().count() <= SHORT {
        return id.to_owned();
    }
    let start: String = id.chars().take(START).collect();
    format!("{start}…")
}

impl Account {
    fn key(&self) -> Key<'_> {
        match self {
            Account::Named {
                user, workspace, ..
            } => (Some((user, workspace.as_deref())), 0),
            Account::Unnamed { since_ms } => (None, *since_ms),
        }
    }

    pub fn is_another(&self, user: Option<&str>, workspace: Option<&str>) -> bool {
        let Account::Named {
            user: known,
            workspace: place,
            ..
        } = self
        else {
            return false;
        };
        let differs = |said: Option<&str>, known: Option<&str>| {
            said.zip(known).is_some_and(|(said, known)| said != known)
        };
        differs(user, Some(known)) || differs(workspace, place.as_deref())
    }

    fn title(&self) -> Option<&str> {
        match self {
            Account::Named { title, .. } => title.as_deref(),
            Account::Unnamed { .. } => None,
        }
    }

    pub fn changed_from(&self, before: &Account) -> String {
        if matches!(self, Account::Unnamed { .. }) {
            return "someone signed in again, and the server does not say with which account"
                .to_owned();
        }
        let titles = before.title().zip(self.title());
        match titles.filter(|(old, new)| old != new) {
            Some((old, new)) => format!("its account was {old} and is {new}"),
            None => format!("its account was {before} and is {self}"),
        }
    }
}

impl PartialEq for Account {
    fn eq(&self, other: &Account) -> bool {
        self.key() == other.key()
    }
}

impl Eq for Account {}

impl Ord for Account {
    fn cmp(&self, other: &Account) -> Ordering {
        self.key().cmp(&other.key())
    }
}

impl PartialOrd for Account {
    fn partial_cmp(&self, other: &Account) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Account {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Account::Named {
            user,
            workspace,
            title,
        } = self
        else {
            return formatter.write_str("an account that the server does not name");
        };
        write!(formatter, "user {}", shortened(user))?;
        match (title, workspace) {
            (Some(title), Some(_)) => write!(formatter, ", workspace \"{title}\""),
            (None, Some(workspace)) => write!(formatter, ", workspace {}", shortened(workspace)),
            (Some(title), None) => write!(formatter, " \"{title}\""),
            (None, None) => Ok(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedIn {
    pub issuer: String,
    pub account: Account,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub scopes: BTreeSet<String>,
}

fn scopes_told(scopes: &BTreeSet<String>) -> String {
    if scopes.is_empty() {
        return "none named".to_owned();
    }
    join_with(&scopes.iter().cloned().collect::<Vec<_>>(), "and")
}

impl SignedIn {
    pub fn permissions(&self) -> String {
        scopes_told(&self.scopes)
    }

    pub fn changes_since(&self, before: &SignedIn) -> Vec<String> {
        let mut changes = Vec::new();
        if self.issuer != before.issuer {
            changes.push(format!(
                "it signed in at {} and now at {}",
                before.issuer, self.issuer
            ));
        }
        if self.account != before.account {
            changes.push(self.account.changed_from(&before.account));
        }
        if self.scopes != before.scopes {
            changes.push(format!(
                "its permissions were {} and are {}",
                before.permissions(),
                self.permissions()
            ));
        }
        changes
    }
}

impl fmt::Display for SignedIn {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} at {}, permissions {}",
            self.account,
            self.issuer,
            self.permissions()
        )
    }
}
