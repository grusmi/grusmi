use std::fs;
use std::io::{IoSlice, IoSliceMut};
use std::os::unix::fs::MetadataExt;
use std::thread;

use nix::errno::Errno;
use nix::sys::uio::{RemoteIoVec, process_vm_readv};
use nix::unistd::Pid;
use rustix::process::geteuid;
use rustix::thread::{CapabilitySet, capabilities, set_capabilities};

const ANY_ADDRESS: usize = 0x1000;

fn peek(pid: u32, address: usize) -> Result<usize, Errno> {
    let mut byte = [0];
    process_vm_readv(
        Pid::from_raw(pid.cast_signed()),
        &mut [IoSliceMut::new(&mut byte)],
        &[RemoteIoVec {
            base: address,
            len: 1,
        }],
    )
}

fn give_up_tracing() -> Result<(), String> {
    let mut held = capabilities(None).map_err(|error| error.to_string())?;
    held.effective.remove(CapabilitySet::SYS_PTRACE);
    set_capabilities(None, held).map_err(|error| error.to_string())
}

fn is_owned_by_this_user(pid: u32) -> bool {
    let user = geteuid();
    !user.is_root()
        && fs::metadata(format!("/proc/{pid}/environ"))
            .is_ok_and(|status| status.uid() == user.as_raw())
}

fn look(pid: u32) -> Result<(), String> {
    give_up_tracing().map_err(|error| format!("cannot look like another process: {error}"))?;
    let sample = [1u8];
    let here = IoSlice::new(&sample).as_ptr() as usize;
    peek(std::process::id(), here)
        .map_err(|error| format!("this host does not let the daemon check it: {error}"))?;
    match peek(pid, ANY_ADDRESS) {
        Err(Errno::ESRCH) => Ok(()),
        Err(Errno::EPERM) if !is_owned_by_this_user(pid) => Ok(()),
        _ => Err("another process of the same user can read its memory".to_owned()),
    }
}

pub fn check_memory(pid: u32) -> Result<(), String> {
    thread::spawn(move || look(pid))
        .join()
        .unwrap_or_else(|_| Err("the check of its memory broke".to_owned()))
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    #[test]
    fn the_memory_of_an_ordinary_process_is_not_private() {
        let mut child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let checked = check_memory(child.id());
        child.kill().unwrap();
        child.wait().unwrap();
        let reason = checked.unwrap_err();
        assert!(reason.contains("can read its memory"), "{reason}");
    }

    #[test]
    fn a_process_that_already_ended_has_nothing_to_read() {
        let mut child = Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        assert_eq!(check_memory(child.id()), Ok(()));
    }
}
