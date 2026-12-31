mod landlock;
mod namespace;

use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use grusmi_abi::{
    FenceKind, FileFence, Isolation, LaunchFailure, LaunchSpec, Layer, check_declared_path,
};
use rustix::fs::{CWD, FileType, Mode, OFlags, fstat, openat};
use rustix::io;

pub use namespace::{TRIAL, trial};

const ROOT: &str = "/";
const NOT_REQUESTED: &str = "not requested";
pub const OLDEST_LANDLOCK: u32 = 3;

struct Opened {
    path: PathBuf,
    descriptor: OwnedFd,
    directory: bool,
    identity: (u64, u64),
}

impl Opened {
    fn new(path: &Path) -> Result<Opened, String> {
        let open = || -> io::Result<Opened> {
            let descriptor = openat(CWD, path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty())?;
            let status = fstat(&descriptor)?;
            Ok(Opened {
                path: path.to_path_buf(),
                descriptor,
                directory: FileType::from_raw_mode(status.st_mode) == FileType::Directory,
                identity: (status.st_dev, status.st_ino),
            })
        };
        open().map_err(|error| format!("cannot open the declared path {}: {error}", path.display()))
    }
}

fn open_all(paths: &[PathBuf]) -> Result<Vec<Opened>, String> {
    for path in paths {
        check_declared_path(path)?;
    }
    let root = Opened::new(Path::new(ROOT))?.identity;
    let opened = paths
        .iter()
        .map(|path| Opened::new(path))
        .collect::<Result<Vec<_>, _>>()?;
    match opened.iter().find(|opened| opened.identity == root) {
        Some(opened) => Err(format!(
            "the declared path {} leads to the root",
            opened.path.display()
        )),
        None => Ok(opened),
    }
}

pub fn choose(
    landlock: Result<u32, String>,
    namespace: impl FnOnce() -> Result<(), String>,
    isolation: Isolation,
) -> Result<FileFence, String> {
    let without_landlock = match landlock {
        Ok(abi) if abi >= OLDEST_LANDLOCK => return Ok(FileFence::Landlock { abi }),
        Ok(abi) => format!("abi {abi} is older than {OLDEST_LANDLOCK}"),
        Err(reason) => reason,
    };
    let without_namespace = match namespace() {
        Ok(()) => return Ok(FileFence::MountNamespace),
        Err(reason) => reason,
    };
    match isolation {
        Isolation::Full => Err([
            ("landlock", without_landlock),
            ("mount namespace", without_namespace),
        ]
        .into_iter()
        .filter(|(_, reason)| reason != NOT_REQUESTED)
        .map(|(fence, reason)| format!("{fence}: {reason}"))
        .collect::<Vec<_>>()
        .join("; ")),
        Isolation::WithoutFilesystem => Ok(FileFence::Open),
    }
}

pub fn raise(spec: &LaunchSpec) -> Result<FileFence, LaunchFailure> {
    let failure = |reason| LaunchFailure {
        layer: Layer::Filesystem,
        reason,
    };
    let opened = open_all(&spec.paths).map_err(failure)?;
    let excluded = |kind| spec.only.is_some_and(|only| only != kind);
    let mut path_refused = false;
    let landlock = if excluded(FenceKind::Landlock) {
        Err(NOT_REQUESTED.to_owned())
    } else {
        landlock::abi().and_then(|abi| {
            if abi >= OLDEST_LANDLOCK {
                landlock::restrict(&opened).map_err(|refusal| {
                    path_refused = refusal.of_a_path;
                    refusal.reason
                })?;
            }
            Ok(abi)
        })
    };
    let namespace = || {
        if excluded(FenceKind::MountNamespace) {
            Err(NOT_REQUESTED.to_owned())
        } else {
            namespace::rehearse()
        }
    };
    let isolation = if spec.only.is_some() || path_refused {
        Isolation::Full
    } else {
        spec.isolation
    };
    let fence = choose(landlock, namespace, isolation).map_err(failure)?;
    if fence == FileFence::MountNamespace {
        namespace::enter(&opened, spec.parent)
            .map_err(|reason| failure(format!("mount namespace: {reason}")))?;
    }
    Ok(fence)
}
