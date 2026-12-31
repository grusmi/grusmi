use landlock::{
    ABI, Access, AccessFs, BitFlags, CompatLevel, Compatible, PathBeneath, Ruleset, RulesetAttr,
    RulesetCreatedAttr, RulesetError, RulesetStatus,
};

use super::Opened;
use crate::raw;

pub fn abi() -> Result<u32, String> {
    raw::landlock_abi().map_err(|error| error.to_string())
}

fn readable(opened: &Opened) -> BitFlags<AccessFs> {
    if opened.directory {
        AccessFs::ReadFile | AccessFs::ReadDir
    } else {
        AccessFs::ReadFile.into()
    }
}

pub struct Refusal {
    pub reason: String,
    pub of_a_path: bool,
}

fn host(error: RulesetError) -> Refusal {
    Refusal {
        reason: error.to_string(),
        of_a_path: false,
    }
}

pub fn restrict(opened: &[Opened]) -> Result<(), Refusal> {
    let mut ruleset = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(ABI::V3))
        .and_then(Ruleset::create)
        .map_err(host)?;
    for path in opened {
        ruleset = ruleset
            .add_rule(PathBeneath::new(&path.descriptor, readable(path)))
            .map_err(|error| Refusal {
                reason: format!("cannot attach {}: {error}", path.path.display()),
                of_a_path: true,
            })?;
    }
    match ruleset.restrict_self().map_err(host)?.ruleset {
        RulesetStatus::FullyEnforced => Ok(()),
        status => Err(Refusal {
            reason: format!("the rules were not fully enforced: {status:?}"),
            of_a_path: false,
        }),
    }
}
