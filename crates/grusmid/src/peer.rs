use std::fs;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};

use grusmi_abi::control::{Client, is_unmapped};
use nix::errno::Errno;
use nix::sys::socket::{getsockopt, sockopt::PeerPidfd};
use tokio::net::UnixStream;

const HAS_ENDED: &str = "the process that opened this connection has ended";

fn pid_of(pidfd: &OwnedFd) -> Result<i32, String> {
    let path = format!("/proc/self/fdinfo/{}", pidfd.as_raw_fd());
    let facts =
        fs::read_to_string(&path).map_err(|error| format!("cannot read `{path}`: {error}"))?;
    facts
        .lines()
        .find_map(|line| line.strip_prefix("Pid:")?.trim().parse().ok())
        .filter(|pid| *pid > 0)
        .ok_or_else(|| HAS_ENDED.to_owned())
}

fn peer_pidfd(stream: &UnixStream) -> Result<Option<OwnedFd>, String> {
    match getsockopt(stream, PeerPidfd) {
        Ok(pidfd) => Ok(Some(pidfd)),
        Err(Errno::ENOPROTOOPT) => Ok(None),
        Err(_) => Err(HAS_ENDED.to_owned()),
    }
}

pub fn peer_client(stream: &UnixStream) -> Result<Client, String> {
    let credentials = stream
        .peer_cred()
        .map_err(|error| format!("cannot read the peer credentials: {error}"))?;
    let own = rustix::process::geteuid().as_raw();
    let identified = |pid| identify(credentials.uid(), own, pid, |path| fs::read_link(path));
    let Some(pidfd) = peer_pidfd(stream)? else {
        let pid = credentials
            .pid()
            .ok_or_else(|| "the peer has no process id".to_owned())?;
        return identified(pid);
    };
    let client = identified(pid_of(&pidfd)?);
    pid_of(&pidfd)?;
    client
}

pub fn identify(
    uid: u32,
    own: u32,
    pid: i32,
    read_link: impl FnOnce(&Path) -> io::Result<PathBuf>,
) -> Result<Client, String> {
    if is_unmapped(uid) {
        return Err(format!(
            "uid {uid} stands for every uid this system cannot translate"
        ));
    }
    let exe = match read_link(Path::new(&format!("/proc/{pid}/exe"))) {
        Ok(exe) => Some(exe.display().to_string()),
        Err(error) if uid == own => {
            return Err(format!(
                "cannot read the executable of process {pid}, which runs as the same user as grusmid (uid {uid}): {error}; a process that hides itself cannot be told apart from another program"
            ));
        }
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
            ) =>
        {
            None
        }
        Err(error) => {
            return Err(format!(
                "cannot read the executable of process {pid}: {error}"
            ));
        }
    };
    Ok(Client { uid, exe })
}
