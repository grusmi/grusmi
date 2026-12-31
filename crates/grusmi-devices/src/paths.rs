use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};

use grusmi_abi::normalize_path;
use rustix::fs::{FileType, readlinkat};
use rustix::io::Errno;

use crate::copies::{kind_of, open_folder, open_path};

const REPOSITORY: &str = ".git";
const MOST_LINKS_FOLLOWED: usize = 40;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathError {
    Refused(String),
    Unreadable(String),
}

impl fmt::Display for PathError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathError::Refused(reason) | PathError::Unreadable(reason) => {
                formatter.write_str(reason)
            }
        }
    }
}

impl From<PathError> for String {
    fn from(error: PathError) -> String {
        error.to_string()
    }
}

fn leaves(relative: &str) -> PathError {
    PathError::Refused(format!("path `{relative}` leaves the root"))
}

fn unresolved(relative: &str) -> PathError {
    PathError::Unreadable(format!("path `{relative}` cannot be resolved"))
}

fn unreadable(relative: &str, problem: impl fmt::Display) -> PathError {
    PathError::Unreadable(format!("path `{relative}`: {problem}"))
}

fn inside_a_repository(relative: &str) -> PathError {
    PathError::Refused(format!("path `{relative}` is inside .git"))
}

pub fn resolve(root: &Path, relative: &str) -> Result<PathBuf, PathError> {
    let leaves = || leaves(relative);
    let unresolved = || unresolved(relative);
    let requested = Path::new(relative);
    if requested.is_absolute() {
        return Err(PathError::Refused(format!(
            "path `{relative}` must be relative to the root"
        )));
    }
    if normalize_path(relative).is_none() {
        return Err(leaves());
    }
    let candidate = root.join(requested);
    let existing = candidate
        .ancestors()
        .find(|ancestor| fs::symlink_metadata(ancestor).is_ok())
        .ok_or_else(unresolved)?;
    let rest = candidate.strip_prefix(existing).map_err(|_| unresolved())?;
    let mut resolved = existing
        .canonicalize()
        .map_err(|error| unreadable(relative, error))?;
    if !resolved.starts_with(root) {
        return Err(leaves());
    }
    if rest
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(unresolved());
    }
    if !rest.as_os_str().is_empty() {
        resolved.push(rest);
    }
    let inside = resolved.strip_prefix(root).map_err(|_| leaves())?;
    if inside.components().next() == Some(Component::Normal(REPOSITORY.as_ref())) {
        return Err(inside_a_repository(relative));
    }
    Ok(resolved)
}

struct Step {
    name: OsString,
    from_a_link: bool,
}

fn steps(path: &Path, from_a_link: bool) -> impl Iterator<Item = Step> {
    path.components()
        .rev()
        .filter(|component| *component != Component::CurDir)
        .map(move |component| Step {
            name: component.as_os_str().to_owned(),
            from_a_link,
        })
}

pub fn resolve_in_a_copy(copies: &Path, relative: &str) -> Result<PathBuf, PathError> {
    let requested = Path::new(relative);
    if requested.is_absolute() {
        return Err(PathError::Refused(format!(
            "path `{relative}` must be relative to the root"
        )));
    }
    let mut components = requested
        .components()
        .filter(|component| *component != Component::CurDir);
    let name = match components.next() {
        None => return Ok(copies.to_path_buf()),
        Some(Component::Normal(name)) => name,
        Some(_) => return Err(leaves(relative)),
    };
    let rest: PathBuf = components.collect();
    let plain = rest.to_str().and_then(normalize_path);
    let plain = plain.ok_or_else(|| leaves(relative))?;
    let folder = File::open(copies).map_err(|error| unreadable(relative, error))?;
    let inside = match open_folder(&folder, name) {
        Ok(copy) => follow(&copy, &rest, relative)?,
        Err(Errno::NOENT) => PathBuf::from(plain),
        Err(error) => return Err(unreadable(relative, error)),
    };
    if inside.iter().any(|name| name == REPOSITORY) {
        return Err(inside_a_repository(relative));
    }
    let copy = copies.join(name);
    Ok(if inside.as_os_str().is_empty() {
        copy
    } else {
        copy.join(inside)
    })
}

fn follow(copy: &OwnedFd, path: &Path, relative: &str) -> Result<PathBuf, PathError> {
    let failed = |error: Errno| unreadable(relative, error);
    let mut at = PathBuf::new();
    let mut folder = open_folder(copy, ".").map_err(failed)?;
    let mut pending: Vec<Step> = steps(path, false).collect();
    let mut followed = 0;
    while let Some(step) = pending.pop() {
        if step.name == ".." {
            if !at.pop() {
                return Err(leaves(relative));
            }
            folder = open_path(copy, &at).map_err(failed)?;
            continue;
        }
        let is_last = pending.is_empty();
        match kind_of(&folder, &step.name) {
            Ok(FileType::Directory) => {
                folder = open_folder(&folder, &step.name).map_err(failed)?;
                at.push(step.name);
            }
            Ok(FileType::Symlink) => {
                followed += 1;
                if followed > MOST_LINKS_FOLLOWED {
                    return Err(failed(Errno::LOOP));
                }
                let target = readlinkat(&folder, &step.name, Vec::new()).map_err(failed)?;
                let target = PathBuf::from(OsString::from_vec(target.into_bytes()));
                if target.is_absolute() {
                    return Err(leaves(relative));
                }
                pending.extend(steps(&target, true));
            }
            Ok(_) if is_last => at.push(step.name),
            Ok(_) | Err(Errno::NOENT) => {
                pending.push(step);
                return add_what_is_missing(at, pending, relative);
            }
            Err(error) => return Err(failed(error)),
        }
    }
    Ok(at)
}

fn add_what_is_missing(
    mut at: PathBuf,
    mut pending: Vec<Step>,
    relative: &str,
) -> Result<PathBuf, PathError> {
    if pending.iter().any(|step| step.from_a_link) {
        return Err(unreadable(relative, Errno::NOENT));
    }
    while let Some(step) = pending.pop() {
        if step.name == ".." {
            return Err(unresolved(relative));
        }
        at.push(step.name);
    }
    Ok(at)
}
