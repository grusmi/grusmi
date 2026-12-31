use std::io;

use grusmi_abi::{LaunchFailure, Layer};
use rustix::process::{Signal, getppid, getuid, set_parent_process_death_signal};
use rustix::thread::{
    CapabilitiesSecureBits, CapabilitySet, CapabilitySets, capabilities,
    clear_ambient_capability_set, set_capabilities, set_capabilities_secure_bits, set_no_new_privs,
};

use crate::failed;

pub fn forbid_new() -> Result<(), LaunchFailure> {
    set_no_new_privs(true).map_err(failed(Layer::NoNewPrivileges, "no_new_privs"))
}

fn empty() -> CapabilitySets {
    CapabilitySets {
        effective: CapabilitySet::empty(),
        permitted: CapabilitySet::empty(),
        inheritable: CapabilitySet::empty(),
    }
}

fn clear() -> io::Result<()> {
    let held = capabilities(None)?.effective;
    if getuid().is_root() && held.contains(CapabilitySet::SETPCAP) {
        set_capabilities_secure_bits(
            CapabilitiesSecureBits::NO_ROOT | CapabilitiesSecureBits::NO_ROOT_LOCKED,
        )?;
    }
    clear_ambient_capability_set()?;
    set_capabilities(None, empty())?;
    if capabilities(None)? != empty() {
        return Err(io::Error::other("some capability survived"));
    }
    Ok(())
}

pub fn drop() -> Result<(), LaunchFailure> {
    clear().map_err(failed(Layer::Capabilities, "cannot drop the capabilities"))
}

pub fn die_with(parent: u32) -> Result<(), LaunchFailure> {
    set_parent_process_death_signal(Some(Signal::KILL)).map_err(failed(
        Layer::Execution,
        "cannot tie the driver to its parent",
    ))?;
    let actual = getppid().map_or(0, |pid| pid.as_raw_nonzero().get().cast_unsigned());
    if actual == parent {
        Ok(())
    } else {
        Err(LaunchFailure {
            layer: Layer::Execution,
            reason: format!("the parent is process {actual} and the request came from {parent}"),
        })
    }
}
