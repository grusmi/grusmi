use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use rustix::fs::{
    AtFlags, CWD, Dir, FileType, Mode, OFlags, Stat, chmodat, fchmod, fstat, fsync, mkdirat,
    openat, readlinkat, renameat, statat, symlinkat, syncfs, unlinkat,
};
use rustix::io::Errno;

pub(crate) const DEEPEST_FOLDER: usize = 128;
const PERMISSIONS: u32 = 0o777;
const READ_A_FILE: u32 = 0o400;
const READ_A_FOLDER: u32 = 0o500;
const NAMES_AT_ONCE: u64 = 10_000;
const NOT_A_FOLDER: &str = "it is not a folder";
const FOLDER: OFlags = OFlags::DIRECTORY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const SOURCE_FILE: OFlags = OFlags::NOFOLLOW
    .union(OFlags::NONBLOCK)
    .union(OFlags::NOCTTY)
    .union(OFlags::CLOEXEC);
const NEW_FILE: OFlags = OFlags::WRONLY
    .union(OFlags::CREATE)
    .union(OFlags::EXCL)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopyLimits {
    pub max_bytes: u64,
    pub max_files: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CopySize {
    pub bytes: u64,
    pub files: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyState {
    Missing,
    Unfinished,
    Finished,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyError {
    BadName { name: String },
    AlreadyCopied { name: String },
    TooManyBytes { limit: u64 },
    TooManyFiles { limit: u64 },
    TooDeep { path: String },
    Special { path: String, kind: &'static str },
    HardLink { path: String },
    HoldsTheCopy { path: String },
    NotRemoved { name: String, reason: String },
    Failed { path: String, reason: String },
}

impl fmt::Display for CopyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CopyError::BadName { name } => write!(formatter, "a copy cannot be called `{name}`"),
            CopyError::AlreadyCopied { name } => write!(formatter, "`{name}` is already a copy"),
            CopyError::TooManyBytes { limit } => write!(
                formatter,
                "the folder holds more than {limit} bytes, the limit of a copy"
            ),
            CopyError::TooManyFiles { limit } => write!(
                formatter,
                "the folder holds more than {limit} files, links and folders, the limit of a copy"
            ),
            CopyError::TooDeep { path } => {
                write!(formatter, "`{path}` is too many folders deep to copy")
            }
            CopyError::Special { path, kind } => {
                write!(formatter, "`{path}` is a {kind}, which cannot be copied")
            }
            CopyError::HardLink { path } => write!(
                formatter,
                "`{path}` is a hard link, whose other names may be outside the folder, so it cannot be copied"
            ),
            CopyError::NotRemoved { name, reason } => {
                write!(formatter, "cannot remove the copy `{name}`: {reason}")
            }
            CopyError::HoldsTheCopy { path } => {
                write!(formatter, "`{path}` holds the copy itself")
            }
            CopyError::Failed { path, reason } => {
                write!(formatter, "cannot copy `{path}`: {reason}")
            }
        }
    }
}

impl std::error::Error for CopyError {}

pub fn copy_state(copies: impl AsFd, name: &str) -> Result<CopyState, CopyError> {
    let unfinished = unfinished_name(name)?;
    if is_folder(&copies, name)? {
        Ok(CopyState::Finished)
    } else if is_folder(&copies, &unfinished)? {
        Ok(CopyState::Unfinished)
    } else {
        Ok(CopyState::Missing)
    }
}

pub fn copy_folder(
    from: impl AsFd,
    copies: impl AsFd,
    name: &str,
    limits: CopyLimits,
) -> Result<CopySize, CopyError> {
    let failed = |error: Errno| failure(Path::new(name), error);
    let unfinished = unfinished_name(name)?;
    let from = open_folder(from, ".").map_err(failed)?;
    let copies = open_folder(copies, ".").map_err(failed)?;
    if copy_state(&copies, name)? == CopyState::Finished {
        return Err(CopyError::AlreadyCopied {
            name: name.to_owned(),
        });
    }
    discard(&copies, &unfinished).map_err(failed)?;
    let mut copier = Copier::new(limits);
    let copied = copier
        .copy_folder(&from, &copies, &unfinished)
        .and_then(|_| {
            finish(&copies, &unfinished, name).map_err(failed)?;
            Ok(copier.size)
        });
    if copied.is_err() {
        let _ = discard(&copies, &unfinished);
    }
    copied
}

pub(crate) fn measure(copy: &OwnedFd, limits: CopyLimits) -> Result<CopySize, CopyError> {
    let mut size = CopySize::default();
    let mut pending = vec![PathBuf::new()];
    while let Some(at) = pending.pop() {
        let failed = |error: Errno| failure(&at, error);
        if at.iter().count() > DEEPEST_FOLDER {
            return Err(CopyError::TooDeep { path: shown(&at) });
        }
        let folder = open_path(copy, &at).map_err(failed)?;
        let names = names(&folder, limits.max_files - size.files).map_err(failed)?;
        size.files += names.len() as u64;
        if size.files > limits.max_files {
            return Err(CopyError::TooManyFiles {
                limit: limits.max_files,
            });
        }
        for name in names {
            let found = statat(&folder, &name, AtFlags::SYMLINK_NOFOLLOW).map_err(failed)?;
            match FileType::from_raw_mode(found.st_mode) {
                FileType::Directory => pending.push(at.join(name)),
                FileType::RegularFile => {
                    size.bytes = size.bytes.saturating_add(found.st_size as u64);
                }
                _ => {}
            }
        }
    }
    Ok(size)
}

pub fn remove_copy(copies: impl AsFd, name: &str) -> Result<(), CopyError> {
    let unfinished = unfinished_name(name)?;
    set_aside_and_discard(copies, name, &unfinished).map_err(|reason| CopyError::NotRemoved {
        name: name.to_owned(),
        reason,
    })
}

fn set_aside_and_discard(copies: impl AsFd, name: &str, unfinished: &str) -> Result<(), String> {
    let reason = |error: Errno| error.to_string();
    let copies = open_folder(copies, ".").map_err(reason)?;
    discard(&copies, unfinished).map_err(reason)?;
    match kind_of(&copies, name.as_ref()) {
        Err(Errno::NOENT) => return Ok(()),
        Ok(FileType::Directory) => {}
        Ok(_) => return Err(NOT_A_FOLDER.to_owned()),
        Err(error) => return Err(reason(error)),
    }
    renameat(&copies, name, &copies, unfinished).map_err(reason)?;
    discard(&copies, unfinished).map_err(reason)
}

pub(crate) struct Copier {
    limits: CopyLimits,
    size: CopySize,
    destination: (u64, u64),
    links: Vec<(PathBuf, OsString)>,
}

impl Copier {
    pub(crate) fn new(limits: CopyLimits) -> Copier {
        Copier {
            limits,
            size: CopySize::default(),
            destination: (0, 0),
            links: Vec::new(),
        }
    }

    pub(crate) fn copy_folder(
        &mut self,
        from: &OwnedFd,
        copies: &OwnedFd,
        name: &str,
    ) -> Result<Vec<(PathBuf, OsString)>, CopyError> {
        let failed = |error: Errno| failure(Path::new(name), error);
        let to = make_folder(copies, name.as_ref()).map_err(failed)?;
        self.destination = identity(&fstat(&to).map_err(failed)?);
        self.fill(from, &to, Path::new(""), 0)?;
        Ok(std::mem::take(&mut self.links))
    }

    pub(crate) fn copy_one_file(
        &mut self,
        from: &OwnedFd,
        to: &OwnedFd,
        name: &OsStr,
    ) -> Result<(), CopyError> {
        self.count(1)?;
        self.copy_file(from, to, Path::new(name), name)
    }

    fn count(&mut self, files: u64) -> Result<(), CopyError> {
        self.size.files += files;
        if self.size.files > self.limits.max_files {
            return Err(CopyError::TooManyFiles {
                limit: self.limits.max_files,
            });
        }
        Ok(())
    }

    fn fill(
        &mut self,
        from: &OwnedFd,
        to: &OwnedFd,
        at: &Path,
        depth: usize,
    ) -> Result<(), CopyError> {
        let left = self.limits.max_files - self.size.files;
        let names = names(from, left).map_err(|error| failure(at, error))?;
        self.count(names.len() as u64)?;
        for name in names {
            let path = at.join(&name);
            let failed = |error: Errno| failure(&path, error);
            match kind_of(from, &name).map_err(failed)? {
                FileType::Directory => self.copy_inner(from, to, &path, &name, depth + 1)?,
                FileType::RegularFile => self.copy_file(from, to, &path, &name)?,
                FileType::Symlink => {
                    let target = readlinkat(from, &name, Vec::new()).map_err(failed)?;
                    symlinkat(&target, to, &name).map_err(failed)?;
                    self.links
                        .push((path, OsString::from_vec(target.into_bytes())));
                }
                other => return Err(special(&path, other)),
            }
        }
        let access = fstat(from).and_then(|origin| fchmod(to, permissions(&origin)));
        access.map_err(|error| failure(at, error))
    }

    fn copy_inner(
        &mut self,
        from: &OwnedFd,
        to: &OwnedFd,
        path: &Path,
        name: &OsStr,
        depth: usize,
    ) -> Result<(), CopyError> {
        let failed = |error: Errno| failure(path, error);
        if depth > DEEPEST_FOLDER {
            return Err(CopyError::TooDeep { path: shown(path) });
        }
        let from = open_folder(from, name).map_err(failed)?;
        if identity(&fstat(&from).map_err(failed)?) == self.destination {
            return Err(CopyError::HoldsTheCopy { path: shown(path) });
        }
        let to = make_folder(to, name).map_err(failed)?;
        self.fill(&from, &to, path, depth)
    }

    fn copy_file(
        &mut self,
        from: &OwnedFd,
        to: &OwnedFd,
        path: &Path,
        name: &OsStr,
    ) -> Result<(), CopyError> {
        let failed = |error: Errno| failure(path, error);
        let source = open_file(from, name).map_err(failed)?;
        let origin = fstat(&source).map_err(failed)?;
        let kind = FileType::from_raw_mode(origin.st_mode);
        if kind != FileType::RegularFile {
            return Err(special(path, kind));
        }
        if origin.st_nlink > 1 {
            return Err(CopyError::HardLink { path: shown(path) });
        }
        self.admit(origin.st_size as u64)?;
        let target = openat(to, name, NEW_FILE, Mode::RUSR | Mode::WUSR).map_err(failed)?;
        let mut target = File::from(target);
        let left = self.limits.max_bytes - self.size.bytes;
        let bytes = io::copy(&mut source.take(left.saturating_add(1)), &mut target)
            .map_err(|error| failure(path, error))?;
        self.size.bytes = self.admit(bytes)?;
        fchmod(&target, permissions(&origin)).map_err(failed)
    }

    fn admit(&self, bytes: u64) -> Result<u64, CopyError> {
        self.size
            .bytes
            .checked_add(bytes)
            .filter(|total| *total <= self.limits.max_bytes)
            .ok_or(CopyError::TooManyBytes {
                limit: self.limits.max_bytes,
            })
    }
}

fn finish(copies: &OwnedFd, unfinished: &str, name: &str) -> rustix::io::Result<()> {
    syncfs(copies)?;
    renameat(copies, unfinished, copies, name)?;
    fsync(copies)
}

fn discard(parent: &OwnedFd, name: &str) -> rustix::io::Result<()> {
    let name = name.as_ref();
    match kind_of(parent, name) {
        Err(Errno::NOENT) => return Ok(()),
        kind if kind? != FileType::Directory => {
            return unlinkat(parent, name, AtFlags::empty());
        }
        _ => {}
    }
    let top = unseal(parent, name)?;
    let mut moved = 0;
    loop {
        let inner = names(&top, NAMES_AT_ONCE)?;
        if inner.is_empty() {
            return unlinkat(parent, name, AtFlags::REMOVEDIR);
        }
        for name in inner {
            flatten(&top, &name, &mut moved)?;
        }
    }
}

fn flatten(top: &OwnedFd, name: &OsStr, moved: &mut u64) -> rustix::io::Result<()> {
    if kind_of(top, name)? != FileType::Directory {
        return unlinkat(top, name, AtFlags::empty());
    }
    let folder = unseal(top, name)?;
    loop {
        let found = names(&folder, NAMES_AT_ONCE)?;
        if found.is_empty() {
            return unlinkat(top, name, AtFlags::REMOVEDIR);
        }
        for inner in found {
            if kind_of(&folder, &inner)? == FileType::Directory {
                unseal(&folder, &inner)?;
                renameat(&folder, &inner, top, free_name(top, moved)?)?;
            } else {
                unlinkat(&folder, &inner, AtFlags::empty())?;
            }
        }
    }
}

fn free_name(folder: &OwnedFd, serial: &mut u64) -> rustix::io::Result<String> {
    loop {
        *serial += 1;
        let name = format!("moved-{serial}");
        match kind_of(folder, name.as_ref()) {
            Err(Errno::NOENT) => return Ok(name),
            taken => taken?,
        };
    }
}

fn unseal(parent: &OwnedFd, name: &OsStr) -> rustix::io::Result<OwnedFd> {
    let closed = openat(parent, name, FOLDER | OFlags::PATH, Mode::empty())?;
    let itself = format!("/proc/self/fd/{}", closed.as_raw_fd());
    chmodat(CWD, itself, Mode::RWXU, AtFlags::empty())?;
    open_folder(&closed, ".")
}

fn unfinished_name(name: &str) -> Result<String, CopyError> {
    if name.is_empty() || name.starts_with('.') || name.contains(['/', '\0']) {
        return Err(CopyError::BadName {
            name: shown(Path::new(name)),
        });
    }
    Ok(format!(".{name}.unfinished"))
}

fn is_folder(parent: impl AsFd, name: &str) -> Result<bool, CopyError> {
    match kind_of(parent, name.as_ref()) {
        Ok(FileType::Directory) => Ok(true),
        Ok(_) => Err(failure(Path::new(name), NOT_A_FOLDER)),
        Err(Errno::NOENT) => Ok(false),
        Err(error) => Err(failure(Path::new(name), error)),
    }
}

pub(crate) fn make_folder(parent: &OwnedFd, name: &OsStr) -> rustix::io::Result<OwnedFd> {
    mkdirat(parent, name, Mode::RWXU)?;
    open_folder(parent, name)
}

pub(crate) fn open_folder(
    parent: impl AsFd,
    name: impl AsRef<OsStr>,
) -> rustix::io::Result<OwnedFd> {
    openat(parent, name.as_ref(), FOLDER, Mode::empty())
}

pub(crate) fn open_path(root: &OwnedFd, path: &Path) -> rustix::io::Result<OwnedFd> {
    path.iter()
        .try_fold(open_folder(root, ".")?, |folder, name| {
            open_folder(&folder, name)
        })
}

pub(crate) fn open_file(parent: &OwnedFd, name: &OsStr) -> rustix::io::Result<File> {
    openat(parent, name, SOURCE_FILE, Mode::empty()).map(File::from)
}

pub(crate) fn kind_of(parent: impl AsFd, name: &OsStr) -> rustix::io::Result<FileType> {
    let found = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    Ok(FileType::from_raw_mode(found.st_mode))
}

pub(crate) fn names(folder: &OwnedFd, most: u64) -> rustix::io::Result<Vec<OsString>> {
    let most = usize::try_from(most).unwrap_or(usize::MAX);
    let mut names = Dir::read_from(folder)?
        .map(|entry| entry.map(|entry| entry.file_name().to_bytes().to_vec()))
        .filter(|name| !matches!(name.as_deref(), Ok(b"." | b"..")))
        .take(most.saturating_add(1))
        .map(|name| name.map(OsString::from_vec))
        .collect::<rustix::io::Result<Vec<OsString>>>()?;
    names.sort();
    Ok(names)
}

pub(crate) fn kind_name(kind: FileType) -> &'static str {
    match kind {
        FileType::Socket => "socket",
        FileType::Fifo => "pipe",
        FileType::CharacterDevice | FileType::BlockDevice => "device",
        FileType::Directory => "folder",
        FileType::RegularFile => "file",
        FileType::Symlink => "link",
        FileType::Unknown => "thing of an unknown kind",
    }
}

pub(crate) fn shown(path: &Path) -> String {
    let mut shown = String::new();
    for character in path.to_string_lossy().chars() {
        if character.is_control() {
            shown.extend(character.escape_debug());
        } else {
            shown.push(character);
        }
    }
    shown
}

fn special(path: &Path, kind: FileType) -> CopyError {
    CopyError::Special {
        path: shown(path),
        kind: kind_name(kind),
    }
}

fn failure(path: &Path, reason: impl fmt::Display) -> CopyError {
    CopyError::Failed {
        path: shown(path),
        reason: reason.to_string(),
    }
}

fn identity(stat: &Stat) -> (u64, u64) {
    (stat.st_dev, stat.st_ino)
}

pub(crate) fn copied_permissions(mode: u32) -> u32 {
    let needed = if FileType::from_raw_mode(mode) == FileType::Directory {
        READ_A_FOLDER
    } else {
        READ_A_FILE
    };
    mode & PERMISSIONS | needed
}

fn permissions(stat: &Stat) -> Mode {
    Mode::from_raw_mode(copied_permissions(stat.st_mode))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use rustix::fs::mknodat;
    use tempfile::TempDir;

    use super::*;

    fn opened(dir: &TempDir) -> OwnedFd {
        File::open(dir.path()).unwrap().into()
    }

    #[test]
    fn a_link_put_in_the_place_of_a_folder_or_a_file_is_not_opened() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("folder")).unwrap();
        std::fs::write(dir.path().join("file"), "x").unwrap();
        symlink("folder", dir.path().join("to-folder")).unwrap();
        symlink("file", dir.path().join("to-file")).unwrap();
        let parent = opened(&dir);
        assert!(open_folder(&parent, "folder").is_ok());
        assert!(open_folder(&parent, "to-folder").is_err());
        assert!(open_file(&parent, "file".as_ref()).is_ok());
        assert!(open_file(&parent, "to-file".as_ref()).is_err());
    }

    #[test]
    fn who_owns_a_copy_can_always_read_it() {
        let (file, folder) = (0o100_000, 0o040_000);
        for (mode, copied) in [
            (file | 0o040, 0o440),
            (file | 0o050, 0o450),
            (file | 0o4755, 0o755),
            (file | 0o644, 0o644),
            (folder | 0o050, 0o550),
            (folder | 0o2775, 0o775),
        ] {
            assert_eq!(copied_permissions(mode), copied, "{mode:o}");
        }
    }

    #[test]
    fn a_pipe_put_in_the_place_of_a_file_does_not_hang() {
        let dir = TempDir::new().unwrap();
        let parent = opened(&dir);
        mknodat(&parent, "pipe", FileType::Fifo, Mode::RUSR, 0).unwrap();
        let to = TempDir::new().unwrap();
        let mut copier = Copier::new(CopyLimits {
            max_bytes: 1,
            max_files: 1,
        });
        let copied = copier.copy_file(&parent, &opened(&to), Path::new("pipe"), "pipe".as_ref());
        assert_eq!(copied, Err(special(Path::new("pipe"), FileType::Fifo)));
    }
}
