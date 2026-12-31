use std::cell::RefCell;

use grusmi_abi::join_with;

pub(crate) struct Candidate {
    pub(crate) node: String,
    pub(crate) uses: Vec<String>,
}

#[derive(Default)]
pub(crate) struct Chooser {
    permissions: Vec<String>,
    preferred: Option<String>,
    undecided: RefCell<Vec<String>>,
}

impl Chooser {
    pub(crate) fn allowed(permissions: Vec<String>) -> Chooser {
        Chooser {
            permissions,
            ..Chooser::default()
        }
    }

    pub(crate) fn preferring(node: &str) -> Chooser {
        Chooser {
            preferred: Some(node.to_owned()),
            ..Chooser::default()
        }
    }

    pub(crate) fn undecided(&self) -> Vec<String> {
        self.undecided.borrow().clone()
    }

    pub(crate) fn choose<'c>(&self, candidates: &'c [Candidate]) -> Result<&'c str, String> {
        let nodes: Vec<String> = candidates.iter().map(|one| one.node.clone()).collect();
        let offered = join_with(&nodes, "and");
        if let Some(preferred) = &self.preferred {
            let is_preferred = |one: &&Candidate| one.node == *preferred;
            let found = candidates.iter().find(is_preferred).or(candidates.first());
            return found.map_or_else(|| Err(offered), |one| Ok(one.node.as_str()));
        }
        let allowed: Vec<&Candidate> = candidates.iter().filter(|one| self.allows(one)).collect();
        match allowed.as_slice() {
            [only] => Ok(&only.node),
            [] => {
                *self.undecided.borrow_mut() = nodes;
                Err(format!(
                    "{offered} offer this action, and no Allow of the program chooses one"
                ))
            }
            [_, ..] => Err(format!(
                "{offered} offer this action, and the program allows more than one: leave the Allow of only one"
            )),
        }
    }

    fn allows(&self, candidate: &Candidate) -> bool {
        let mut permissions = self.permissions.iter();
        permissions.any(|permission| candidate.uses.iter().any(|used| names(permission, used)))
    }
}

fn names(permission: &str, used: &str) -> bool {
    permission.match_indices(used).any(|(start, _)| {
        let before = permission[..start].chars().next_back();
        let after = permission[start + used.len()..].chars().next();
        before.is_none_or(|c| c == ' ') && after.is_none_or(|c| matches!(c, ' ' | ','))
    })
}
