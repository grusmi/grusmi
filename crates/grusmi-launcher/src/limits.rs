use grusmi_abi::{LaunchFailure, Layer};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

use crate::failed;

const OPEN_FILES: u64 = 256;

fn ceiling(hard: Option<u64>, wanted: u64) -> u64 {
    hard.map_or(wanted, |hard| hard.min(wanted))
}

fn fix(what: &str, resource: Resource, limit: u64) -> Result<(), LaunchFailure> {
    let limit = Some(limit);
    setrlimit(
        resource,
        Rlimit {
            current: limit,
            maximum: limit,
        },
    )
    .map_err(failed(Layer::Limits, what))
}

fn lower(what: &str, resource: Resource, wanted: u64) -> Result<(), LaunchFailure> {
    fix(what, resource, ceiling(getrlimit(resource).maximum, wanted))
}

pub fn forbid_dumps() -> Result<(), LaunchFailure> {
    fix("core size", Resource::Core, 0)
}

pub fn apply(memory_bytes: u64) -> Result<(), LaunchFailure> {
    lower("open files", Resource::Nofile, OPEN_FILES)?;
    fix("file size", Resource::Fsize, 0)?;
    lower("address space", Resource::As, memory_bytes)
}

#[cfg(test)]
mod tests {
    use super::ceiling;

    #[test]
    fn a_limit_of_the_host_is_never_raised() {
        assert_eq!(ceiling(Some(128), 256), 128);
        assert_eq!(ceiling(Some(1024), 256), 256);
        assert_eq!(ceiling(None, 256), 256);
    }
}
