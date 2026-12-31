use std::fs::{DirBuilder, File, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

use grusmi_abi::control::STATE_LOCK;
use rustix::fs::{FlockOperation, fcntl_lock};
use rustix::io::Errno;
use rustix::process::{Flock, FlockType, fcntl_getlk};

pub struct StateLock {
    _file: File,
}

fn holder(file: &File) -> String {
    let wanted = Flock::from(FlockType::WriteLock);
    match fcntl_getlk(file, &wanted) {
        Ok(Some(Flock { pid: Some(pid), .. })) => format!(" (pid {})", pid.as_raw_pid()),
        _ => String::new(),
    }
}

impl StateLock {
    pub fn acquire(state_dir: &Path) -> Result<StateLock, String> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(state_dir)
            .map_err(|error| format!("cannot create `{}`: {error}", state_dir.display()))?;
        let path = state_dir.join(STATE_LOCK);
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|error| format!("cannot open `{}`: {error}", path.display()))?;
        match fcntl_lock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => Ok(StateLock { _file: file }),
            Err(Errno::AGAIN | Errno::ACCESS) => Err(format!(
                "`{}` is in use by another grusmid{}",
                state_dir.display(),
                holder(&file)
            )),
            Err(error) => Err(format!("cannot lock `{}`: {error}", path.display())),
        }
    }
}
