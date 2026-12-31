use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::ambient_authority;
use cap_std::fs::{
    Dir, DirEntry, File, Metadata, MetadataExt, OpenOptions, OpenOptionsExt, Permissions,
    PermissionsExt,
};
use grusmi_abi::copies::{COPY_NAME, COPY_NODE};
use grusmi_abi::device::{DriverClass, Manifest, OpClass, OpSpec};
use grusmi_abi::exe::{EMPTY_FOLDER, Scope};
use grusmi_abi::{
    Confidentiality, FILES_DRIVER, FILES_PREFIX, JobId, LARGEST_IMAGE, Schema, normalize_path,
};
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError, IMAGES_FLAG};
use rustix::fs::{AtFlags, CWD, Mode, OFlags, XattrFlags, fsetxattr, lgetxattr, linkat, openat};
use rustix::io::Errno;
use serde_json::{Value, json};

use crate::acl::{Acl, Ids};
use crate::copies::{CopyLimits, measure, open_folder};
use crate::job_copies::{Copies, JobCopies, Origin, Turn, no_copy};
use crate::paths::{PathError, resolve, resolve_in_a_copy};
use crate::table::{SCOPE_FLAG, SOURCE_LIMIT, whole_text};

pub const DEFAULT_PREFIX: &str = FILES_PREFIX;
const CHANGE_MODE: &str = "change";
const COPY: &str = "copy";
const COMPARE: &str = "compare";

const ACCESS_ACL: &str = "system.posix_acl_access";
const ACL_LIMIT: usize = 64 * 1024;
const NEW_FILE: u32 = 0o666;
const WHOLE_MODE: u32 = 0o7777;
const OWNER_BITS: u32 = 0o700;
const CLOSED_FILE: u32 = 0o600;
const TEMPORARY_ATTEMPTS: u32 = 16;

static TEMPORARY_SERIAL: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
pub struct FileDriver {
    root: PathBuf,
    confidential: bool,
    prefix: String,
    copies: Option<Arc<Copies>>,
    job: Option<JobId>,
    limits_of_a_copy: Option<CopyLimits>,
}

impl FileDriver {
    pub fn new(root: &Path, confidential: bool) -> Result<FileDriver, String> {
        let root = root
            .canonicalize()
            .map_err(|error| format!("cannot use `{}` as the root: {error}", root.display()))?;
        if !root.is_dir() {
            return Err(format!("`{}` is not a directory", root.display()));
        }
        Ok(FileDriver {
            root,
            confidential,
            prefix: DEFAULT_PREFIX.to_owned(),
            copies: None,
            job: None,
            limits_of_a_copy: None,
        })
    }

    fn of_copies(folder: &Path, limits: CopyLimits) -> Result<FileDriver, String> {
        Ok(FileDriver {
            limits_of_a_copy: Some(limits),
            ..FileDriver::new(folder, false)?.with_prefix(COPY_NODE)
        })
    }

    fn resolved(&self, relative: &str) -> Result<PathBuf, PathError> {
        if self.limits_of_a_copy.is_some() {
            resolve_in_a_copy(&self.root, relative)
        } else {
            resolve(&self.root, relative)
        }
    }

    pub fn with_copies(self, copies: Arc<Copies>) -> FileDriver {
        FileDriver {
            copies: Some(copies),
            ..self
        }
    }

    pub fn with_prefix(self, prefix: &str) -> FileDriver {
        FileDriver {
            prefix: prefix.to_owned(),
            ..self
        }
    }

    fn action<'a>(&self, op: &'a str) -> Option<&'a str> {
        op.split_once('.')
            .filter(|(prefix, _)| *prefix == self.prefix)
            .map(|(_, action)| action)
            .filter(|action| matches!(*action, "read" | "write" | "list" | COPY | COMPARE))
    }

    fn inside(&self, op: &str, arguments: &Value) -> Result<Option<String>, DriverError> {
        let path = arguments.get("path").and_then(Value::as_str);
        let Some(relative) = path.filter(|_| self.action(op).is_some()) else {
            return Ok(None);
        };
        let resolved = self
            .resolved(relative)
            .map_err(|error| permanent(error.to_string()))?;
        let inside = resolved
            .strip_prefix(&self.root)
            .ok()
            .and_then(Path::to_str)
            .ok_or_else(|| permanent(format!("path `{relative}` cannot be named")))?;
        Ok(Some(inside.to_owned()))
    }

    fn locate(&self, guard: &Guard, relative: &str) -> Result<Located, DriverError> {
        let refused = || guard.refused(normalize_path(relative).as_deref().unwrap_or(relative));
        let resolved = self.resolved(relative).map_err(|error| match error {
            PathError::Refused(_) => refused(),
            PathError::Unreadable(reason) => permanent(reason),
        })?;
        let inside = resolved
            .strip_prefix(&self.root)
            .map_err(|_| refused())?
            .to_path_buf();
        if let Some(decided) = guard.resolved
            && inside.to_str() != Some(decided)
        {
            return Err(permanent(format!(
                "path `{relative}` changed after the kernel checked `{decided}`"
            )));
        }
        let depth = guard.admit(&inside)?;
        let segments: Vec<OsString> = inside
            .components()
            .map(|component| component.as_os_str().to_owned())
            .collect();
        let root = Dir::open_ambient_dir(&self.root, ambient_authority())
            .map_err(|error| permanent(format!("cannot open the root: {error}")))?;
        Ok(Located {
            root,
            segments,
            depth,
        })
    }

    fn read(&self, guard: &Guard, relative: &str) -> Result<String, DriverError> {
        let bytes = self.bytes(guard, relative, SOURCE_LIMIT)?;
        whole_text(bytes).map_err(|problem| permanent(format!("`{relative}` {problem}")))
    }

    fn bytes(&self, guard: &Guard, relative: &str, limit: usize) -> Result<Vec<u8>, DriverError> {
        let located = self.locate(guard, relative)?;
        let not_a_file = || permanent(format!("`{relative}` is not a file"));
        let (parent, name) = located
            .parent(false)
            .ok_or_else(not_a_file)?
            .map_err(|_| not_a_file())?;
        if !parent
            .symlink_metadata(&name)
            .is_ok_and(|metadata| metadata.is_file())
        {
            return Err(not_a_file());
        }
        let file = parent
            .open_with(
                &name,
                OpenOptions::new().read(true).follow(FollowSymlinks::No),
            )
            .map_err(|error| permanent(format!("cannot read `{relative}`: {error}")))?;
        let metadata = file
            .metadata()
            .map_err(|error| permanent(format!("cannot read `{relative}`: {error}")))?;
        if !metadata.is_file() {
            return Err(not_a_file());
        }
        if guard.scoped() && metadata.nlink() > 1 {
            return Err(guard.refused(&located.inside()));
        }
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| permanent(format!("cannot read `{relative}`: {error}")))?;
        Ok(bytes)
    }

    fn write(&self, guard: &Guard, relative: &str, content: &str) -> Result<String, DriverError> {
        let located = self.locate(guard, relative)?;
        if let Some(limits) = self.limits_of_a_copy {
            located
                .check_room(content.len() as u64, limits)
                .map_err(|problem| permanent(format!("cannot write `{relative}`: {problem}")))?;
        }
        let is_a_directory = || permanent(format!("`{relative}` is a directory"));
        let (parent, name) = located
            .parent(true)
            .ok_or_else(is_a_directory)?
            .map_err(|error| {
                permanent(format!("cannot create the parent of `{relative}`: {error}"))
            })?;
        let existing = parent.symlink_metadata(&name).ok();
        if existing.as_ref().is_some_and(|metadata| metadata.is_dir()) {
            return Err(is_a_directory());
        }
        let replaced = existing.filter(|metadata| metadata.is_file());
        if guard.scoped()
            && replaced
                .as_ref()
                .is_some_and(|metadata| metadata.nlink() > 1)
        {
            return Err(guard.refused(&located.inside()));
        }
        replace(&parent, &name, content, replaced.as_ref())
            .map_err(|error| permanent(format!("cannot write `{relative}`: {error}")))?;
        Ok(format!("wrote {} bytes to {relative}", content.len()))
    }

    fn list(&self, guard: &Guard, relative: &str) -> Result<String, DriverError> {
        let located = self.locate(guard, relative)?;
        let at_root = located.segments.is_empty();
        let dir = located
            .folder()
            .map_err(|_| permanent(format!("`{relative}` is not a directory")))?;
        let entries = dir
            .entries()
            .map_err(|error| permanent(format!("cannot list `{relative}`: {error}")))?;
        let is_a_copy = self.limits_of_a_copy.is_some();
        let most = self
            .limits_of_a_copy
            .map_or(u64::MAX, |limits| limits.max_files);
        let entries: Vec<DirEntry> = entries
            .filter_map(Result::ok)
            .take(
                usize::try_from(most)
                    .unwrap_or(usize::MAX)
                    .saturating_add(1),
            )
            .collect();
        if entries.len() as u64 > most {
            return Err(permanent(format!(
                "cannot list `{relative}`: it holds more than {most} files, links and folders, the limit of a copy"
            )));
        }
        let mut names: Vec<String> = entries
            .into_iter()
            .filter(|entry| !(at_root || is_a_copy) || entry.file_name() != ".git")
            .map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                if is_dir(&dir, Path::new(&name)) {
                    format!("{name}/")
                } else {
                    name
                }
            })
            .collect();
        if let Some(name) = names.iter().find(|name| name.contains(LINE_BREAK)) {
            return Err(permanent(format!(
                "the name {name:?} has a line break and cannot be listed: rename the file"
            )));
        }
        names.sort();
        if names.is_empty() {
            return Ok(EMPTY_FOLDER.to_owned());
        }
        Ok(names.join(LINE_BREAK))
    }
}

struct Located {
    root: Dir,
    segments: Vec<OsString>,
    depth: usize,
}

impl Located {
    fn inside(&self) -> String {
        let inside: PathBuf = self.segments.iter().collect();
        inside.to_string_lossy().into_owned()
    }

    fn check_room(&self, bytes: u64, limits: CopyLimits) -> Result<(), String> {
        let Some((name, inner)) = self.segments.split_first() else {
            return Ok(());
        };
        let copy = open_folder(&self.root, name).map_err(|error| match error {
            Errno::NOENT => no_copy(&name.to_string_lossy()),
            error => error.to_string(),
        })?;
        let size = measure(&copy, limits).map_err(|error| error.to_string())?;
        let mut path = PathBuf::from(name);
        let mut added = 0;
        let mut replaced = 0;
        for segment in inner {
            path.push(segment);
            match self.root.symlink_metadata(&path) {
                Ok(found) if found.is_file() => replaced = found.len(),
                Ok(_) => {}
                Err(_) => added += 1,
            }
        }
        let would_hold =
            |limit: String| format!("the copy would hold more than {limit}, its limit");
        let left = size.bytes.saturating_sub(replaced);
        if left.saturating_add(bytes) > limits.max_bytes {
            return Err(would_hold(format!("{} bytes", limits.max_bytes)));
        }
        if size.files + added > limits.max_files {
            let limit = format!("{} files, links and folders", limits.max_files);
            return Err(would_hold(limit));
        }
        Ok(())
    }

    fn scope(&self, create: bool) -> io::Result<Dir> {
        descend(&self.root, &self.segments[..self.depth], create)
    }

    fn folder(&self) -> io::Result<Dir> {
        descend(&self.scope(false)?, &self.segments[self.depth..], false)
    }

    fn parent(&self, create: bool) -> Option<io::Result<(Dir, OsString)>> {
        let (name, folders) = self.segments[self.depth..].split_last()?;
        let parent = self
            .scope(create)
            .and_then(|scope| descend(&scope, folders, create));
        Some(parent.map(|parent| (parent, name.clone())))
    }
}

fn acl_of(parent: &Dir, name: &OsString, replaced: &Metadata) -> io::Result<Acl> {
    let path = PathBuf::from(format!("/proc/self/fd/{}", parent.as_fd().as_raw_fd())).join(name);
    let mut bytes = vec![0; ACL_LIMIT];
    match lgetxattr(&path, ACCESS_ACL, &mut bytes) {
        Ok(size) => Acl::from_bytes(&bytes[..size]),
        Err(Errno::NODATA | Errno::OPNOTSUPP) => Ok(Acl::from_mode(replaced.mode())),
        Err(error) => Err(error.into()),
    }
}

fn keep_access(file: &File, parent: &Dir, name: &OsString, replaced: &Metadata) -> io::Result<()> {
    let ids = |metadata: &Metadata| Ids {
        uid: metadata.uid(),
        gid: metadata.gid(),
    };
    let (from, to) = (ids(replaced), ids(&file.metadata()?));
    let kept = acl_of(parent, name, replaced)?.handed_over(from, to);
    let set_mode = |bits| file.set_permissions(Permissions::from_mode(replaced.mode() & bits));
    match fsetxattr(file, ACCESS_ACL, &kept.to_bytes(), XattrFlags::empty()) {
        Ok(()) | Err(Errno::OPNOTSUPP) if from == to => set_mode(WHOLE_MODE),
        Err(Errno::OPNOTSUPP) => set_mode(OWNER_BITS),
        set => Ok(set?),
    }
}

fn replace(
    parent: &Dir,
    name: &OsString,
    content: &str,
    replaced: Option<&Metadata>,
) -> io::Result<()> {
    let mode = replaced.map_or(NEW_FILE, |_| CLOSED_FILE);
    let fill = |mut file: &File| {
        if let Some(replaced) = replaced {
            keep_access(file, parent, name, replaced)?;
        }
        file.write_all(content.as_bytes())
    };
    let (temporary, filled) = match unnamed(parent, mode)? {
        Some(file) => {
            fill(&file)?;
            (give_a_name(parent, &file)?, Ok(()))
        }
        None => {
            let (temporary, file) = create_temporary(parent, mode)?;
            (temporary, fill(&file))
        }
    };
    let written = filled.and_then(|()| parent.rename(&temporary, parent, name));
    if written.is_err() {
        let _ = parent.remove_file(&temporary);
    }
    written
}

fn unnamed(parent: &Dir, mode: u32) -> io::Result<Option<File>> {
    let flags = OFlags::TMPFILE | OFlags::WRONLY | OFlags::CLOEXEC;
    match openat(parent, ".", flags, Mode::from_raw_mode(mode)) {
        Ok(file) => Ok(Some(File::from_std(file.into()))),
        Err(Errno::OPNOTSUPP | Errno::ISDIR | Errno::INVAL) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn give_a_name(parent: &Dir, file: &File) -> io::Result<String> {
    let unnamed = format!("/proc/self/fd/{}", file.as_fd().as_raw_fd());
    with_a_free_name(|name| {
        let follow = AtFlags::SYMLINK_FOLLOW;
        linkat(CWD, &unnamed, parent, name, follow).map_err(io::Error::from)
    })
    .map(|(name, ())| name)
}

fn create_temporary(parent: &Dir, mode: u32) -> io::Result<(String, File)> {
    let mut options = OpenOptions::new();
    options
        .write(true)
        .create_new(true)
        .mode(mode)
        .follow(FollowSymlinks::No);
    with_a_free_name(|name| parent.open_with(name, &options))
}

fn with_a_free_name<T>(take: impl Fn(&str) -> io::Result<T>) -> io::Result<(String, T)> {
    for _ in 0..TEMPORARY_ATTEMPTS {
        let serial = TEMPORARY_SERIAL.fetch_add(1, Ordering::Relaxed);
        let name = format!(".grusmi-write-{}-{serial}", std::process::id());
        match take(&name) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            taken => return taken.map(|taken| (name, taken)),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free name for a temporary file",
    ))
}

fn descend(from: &Dir, segments: &[OsString], create: bool) -> io::Result<Dir> {
    let mut dir = from.try_clone()?;
    for segment in segments {
        dir = match dir.open_dir_nofollow(segment) {
            Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
                match dir.create_dir(segment) {
                    Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
                        return Err(error);
                    }
                    _ => dir.open_dir_nofollow(segment)?,
                }
            }
            opened => opened?,
        };
    }
    Ok(dir)
}

impl FileDriver {
    fn run(&self, call: &DeviceCall) -> Option<Result<String, DriverError>> {
        let arguments = &call.arguments;
        let action = self.action(&call.op)?;
        let (kind, path) = match action {
            "read" | "write" => (Target::File, string_argument(arguments, "path")),
            _ => {
                let named = arguments.get("path").is_some() || arguments.get("_raw").is_some();
                let path = if named {
                    string_argument(arguments, "path")
                } else {
                    Ok(".")
                };
                (Target::Folder, path)
            }
        };
        let guard = Guard {
            op: &call.op,
            kind,
            scope: &call.scope,
            resolved: call.resolved.as_deref(),
        };
        let result = path.map_err(permanent).and_then(|path| match action {
            "read" => self.read(&guard, path),
            "write" => string_argument(arguments, "content")
                .map_err(permanent)
                .and_then(|content| self.write(&guard, path, content)),
            _ => self.list(&guard, path),
        });
        Some(result)
    }

    async fn copy(&self, call: &DeviceCall) -> Result<String, DriverError> {
        let path = string_argument(&call.arguments, "path").map_err(permanent)?;
        let name = string_argument(&call.arguments, COPY_NAME).map_err(permanent)?;
        let copies = self.copies_of_the_job()?;
        let (from, origin) = self.original(call, path)?;
        let copy = name.to_owned();
        let turn = copies.turn_to_change(name).await;
        blocking(move || {
            let _turn = turn;
            copies.make(&copy, &from, &origin)
        })
        .await
        .map(|()| name.to_owned())
        .map_err(|problem| permanent(format!("cannot copy `{path}`: {problem}")))
    }

    async fn compare(&self, call: &DeviceCall) -> Result<String, DriverError> {
        let path = string_argument(&call.arguments, "path").map_err(permanent)?;
        let name = string_argument(&call.arguments, COPY).map_err(permanent)?;
        let copies = self.copies_of_the_job()?;
        let (original, origin) = self.original(call, path)?;
        let copy = name.to_owned();
        let failed = |problem: String| {
            permanent(format!("cannot compare `{name}` with `{path}`: {problem}"))
        };
        let turn = copies.turn_to_use(name).await;
        let alone = copies.turn_to_compare().await.map_err(failed)?;
        blocking(move || {
            let _turns = (turn, alone);
            copies.compare(&copy, &original, &origin)
        })
        .await
        .map_err(failed)
    }

    fn copies_of_the_job(&self) -> Result<JobCopies, DriverError> {
        let copies = self.copies.clone().zip(self.job);
        copies
            .map(|(copies, job)| JobCopies::new(copies, job))
            .ok_or_else(|| permanent("only a job can have a copy of a folder".to_owned()))
    }

    fn original(&self, call: &DeviceCall, path: &str) -> Result<(Dir, Origin), DriverError> {
        let guard = Guard {
            op: &call.op,
            kind: Target::Folder,
            scope: &call.scope,
            resolved: call.resolved.as_deref(),
        };
        let located = self.locate(&guard, path)?;
        let folder = located
            .folder()
            .map_err(|_| permanent(format!("`{path}` is not a directory")))?;
        let origin = Origin::new(&self.prefix, &self.root, &located.inside());
        Ok((folder, origin))
    }

    fn see(&self, call: &DeviceCall) -> Option<Result<Vec<u8>, DriverError>> {
        self.action(&call.op).filter(|action| *action == "read")?;
        let guard = Guard {
            op: &call.op,
            kind: Target::File,
            scope: &call.scope,
            resolved: call.resolved.as_deref(),
        };
        let path = string_argument(&call.arguments, "path").map_err(permanent);
        Some(path.and_then(|path| self.bytes(&guard, path, LARGEST_IMAGE)))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    File,
    Folder,
}

struct Guard<'a> {
    op: &'a str,
    kind: Target,
    scope: &'a [Scope],
    resolved: Option<&'a str>,
}

impl Guard<'_> {
    fn scoped(&self) -> bool {
        !self.scope.is_empty()
    }

    fn refused(&self, target: &str) -> DriverError {
        DriverError::OutOfScope {
            op: self.op.to_owned(),
            target: target.to_owned(),
        }
    }

    fn admit(&self, inside: &Path) -> Result<usize, DriverError> {
        if self.scope.is_empty() {
            return Ok(0);
        }
        let target: Option<Vec<&str>> = inside
            .components()
            .filter(|component| *component != Component::CurDir)
            .map(|component| match component {
                Component::Normal(part) => part.to_str(),
                _ => None,
            })
            .collect();
        let folder = self.kind == Target::Folder;
        let covering = target
            .as_ref()
            .and_then(|target| self.scope.iter().find(|scope| scope.covers(target, folder)));
        match covering {
            Some(Scope::Path(path)) => Ok(scope_depth(path)),
            _ if inside.as_os_str().is_empty() => Err(self.refused(".")),
            _ => Err(self.refused(&inside.to_string_lossy())),
        }
    }
}

fn scope_depth(path: &str) -> usize {
    let segments = path.split('/').filter(|part| !part.is_empty()).count();
    if path.ends_with('/') {
        segments
    } else {
        segments.saturating_sub(1)
    }
}

fn permanent(reason: String) -> DriverError {
    DriverError::Permanent { reason }
}

pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(error.to_string()))
}

fn is_dir(dir: &Dir, path: &Path) -> bool {
    dir.metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

fn string_argument<'a>(arguments: &'a Value, name: &str) -> Result<&'a str, String> {
    if arguments.get("_raw").is_some() {
        return Err("the arguments are malformed JSON".to_owned());
    }
    arguments
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing argument `{name}`"))
}

const LINE_BREAK: &str = "\n";

fn op(
    name: &str,
    phrase: &str,
    description: &str,
    parameters: Value,
    confidential: bool,
    class: OpClass,
) -> OpSpec {
    OpSpec {
        name: name.to_owned(),
        description: description.to_owned(),
        parameters,
        confidentiality: if confidential {
            Confidentiality::Confidential
        } else {
            Confidentiality::Public
        },
        exports: false,
        effects: class != OpClass::Observe,
        class,
        mode: (class == OpClass::Change).then(|| CHANGE_MODE.to_owned()),
        destinations: vec!["path".to_owned()],
        phrases: vec![phrase.to_owned()],
        returns: None,
    }
}

pub fn files_manifest(confidential: bool) -> Manifest {
    prefixed_files_manifest(DEFAULT_PREFIX, confidential)
}

pub fn prefixed_files_manifest(prefix: &str, confidential: bool) -> Manifest {
    Manifest {
        driver: FILES_DRIVER.to_owned(),
        version: 1,
        class: DriverClass::Device,
        abi: vec![1],
        flags: vec![SCOPE_FLAG.to_owned(), IMAGES_FLAG.to_owned()],
        ops: file_ops(prefix, confidential)
            .into_iter()
            .chain([
                copy_op(prefix, confidential),
                compare_op(prefix, confidential),
            ])
            .collect(),
    }
}

fn copy_op(prefix: &str, confidential: bool) -> OpSpec {
    OpSpec {
        returns: Some(Schema::Resource),
        ..op(
            &format!("{prefix}.{COPY}"),
            "Copy {path}",
            "Copy a directory under the root for the job that asks",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Directory relative to the root" },
                    COPY_NAME: { "type": "string", "description": "Name of the copy" }
                },
                "required": ["path"]
            }),
            confidential,
            OpClass::Observe,
        )
    }
}

fn compare_op(prefix: &str, confidential: bool) -> OpSpec {
    OpSpec {
        returns: Some(Schema::Text),
        ..op(
            &format!("{prefix}.{COMPARE}"),
            "Compare {copy} with {path}",
            "Tell what changed in a copy of a directory under the root",
            json!({
                "type": "object",
                "properties": {
                    COPY: Value::from(Schema::Resource),
                    "path": { "type": "string", "description": "Directory relative to the root" }
                },
                "required": [COPY, "path"]
            }),
            confidential,
            OpClass::Observe,
        )
    }
}

fn file_ops(prefix: &str, confidential: bool) -> Vec<OpSpec> {
    vec![
        op(
            &format!("{prefix}.read"),
            "Read {path}",
            "Read a text file under the root",
            json!({
                "type": "object",
                "properties": { "path": { "type": "string", "description": "Path relative to the root" } },
                "required": ["path"]
            }),
            confidential,
            OpClass::Observe,
        ),
        op(
            &format!("{prefix}.write"),
            "Save {content} to {path}",
            "Write a text file under the root, creating parent directories",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path relative to the root" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"]
            }),
            false,
            OpClass::Change,
        ),
        op(
            &format!("{prefix}.list"),
            "List the files in {path}",
            "List a directory under the root",
            json!({
                "type": "object",
                "properties": { "path": { "type": "string", "description": "Directory relative to the root; defaults to the root" } },
                "required": []
            }),
            confidential,
            OpClass::Observe,
        ),
    ]
}

pub fn copies_manifest() -> Manifest {
    let path = json!({
        "type": "string",
        "description": "Path that starts with the name of the copy"
    });
    let ops = file_ops(COPY_NODE, false).into_iter().map(|op| {
        let mut parameters = op.parameters;
        parameters["properties"]["path"] = path.clone();
        OpSpec {
            description: op.description.replace("under the root", "of the copy"),
            parameters,
            phrases: Vec::new(),
            ..op
        }
    });
    Manifest {
        driver: "copies".to_owned(),
        version: 1,
        class: DriverClass::Device,
        abi: vec![1],
        flags: vec![SCOPE_FLAG.to_owned()],
        ops: ops.collect(),
    }
}

pub struct CopyDriver {
    copies: Option<Arc<Copies>>,
}

impl CopyDriver {
    pub fn new(copies: Option<Arc<Copies>>) -> CopyDriver {
        CopyDriver { copies }
    }
}

impl Driver for CopyDriver {
    fn describe(&self) -> Manifest {
        copies_manifest()
    }
}

impl DeviceDriver for CopyDriver {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async { Err(needs_a_copy(&call.op)) })
    }

    fn for_job(&self, job: JobId) -> Option<Arc<dyn DeviceDriver>> {
        let copies = JobCopies::new(self.copies.clone()?, job);
        Some(Arc::new(CopiesOfAJob { copies }))
    }
}

struct CopiesOfAJob {
    copies: JobCopies,
}

fn needs_a_copy(op: &str) -> DriverError {
    permanent(format!(
        "`{op}` needs a copy of a folder, and there is none"
    ))
}

fn copy_in(arguments: &Value) -> Option<&str> {
    let path = arguments.get("path").and_then(Value::as_str)?;
    path.split('/').find(|part| !matches!(*part, "" | "."))
}

impl CopiesOfAJob {
    async fn turn(&self, call: &DeviceCall) -> Option<Turn> {
        let name = copy_in(&call.arguments)?;
        Some(if call.op.ends_with(".write") {
            self.copies.turn_to_change(name).await
        } else {
            self.copies.turn_to_use(name).await
        })
    }

    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&JobCopies) -> Result<T, DriverError> + Send + 'static,
    ) -> Result<T, DriverError> {
        let copies = self.copies.clone();
        tokio::task::spawn_blocking(move || work(&copies))
            .await
            .unwrap_or_else(|error| Err(permanent(error.to_string())))
    }
}

fn files_of(copies: &JobCopies, op: &str) -> Result<FileDriver, DriverError> {
    FileDriver::of_copies(&copies.folder(), copies.limits()).map_err(|_| needs_a_copy(op))
}

impl Driver for CopiesOfAJob {
    fn describe(&self) -> Manifest {
        copies_manifest()
    }
}

impl DeviceDriver for CopiesOfAJob {
    fn resolve<'a>(
        &'a self,
        op: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<Option<String>, DriverError>> {
        let (op, arguments) = (op.to_owned(), arguments.clone());
        Box::pin(self.blocking(move |copies| files_of(copies, &op)?.inside(&op, &arguments)))
    }

    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move {
            let turn = self.turn(call).await;
            let call = call.clone();
            self.blocking(move |copies| {
                let _turn = turn;
                let _working = copies.work().map_err(permanent)?;
                let answered = files_of(copies, &call.op)?.run(&call);
                answered.unwrap_or(Err(DriverError::UnknownOperation { op: call.op }))
            })
            .await
        })
    }
}

impl Driver for FileDriver {
    fn describe(&self) -> Manifest {
        prefixed_files_manifest(&self.prefix, self.confidential)
    }
}

impl DeviceDriver for FileDriver {
    fn resolve<'a>(
        &'a self,
        op: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<Option<String>, DriverError>> {
        Box::pin(async move { self.inside(op, arguments) })
    }

    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move {
            match self.action(&call.op) {
                Some(COPY) => return self.copy(call).await,
                Some(COMPARE) => return self.compare(call).await,
                _ => {}
            }
            match self.run(call) {
                Some(result) => result,
                None => Err(DriverError::UnknownOperation {
                    op: call.op.clone(),
                }),
            }
        })
    }

    fn for_job(&self, job: JobId) -> Option<Arc<dyn DeviceDriver>> {
        self.copies.as_ref()?;
        Some(Arc::new(FileDriver {
            job: Some(job),
            ..self.clone()
        }))
    }

    fn look<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<Vec<u8>, DriverError>> {
        Box::pin(async move {
            self.see(call).unwrap_or_else(|| {
                Err(DriverError::UnknownOperation {
                    op: call.op.clone(),
                })
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    fn names(folder: &TempDir) -> Vec<OsString> {
        let entries = fs::read_dir(folder.path()).unwrap();
        entries.map(|entry| entry.unwrap().file_name()).collect()
    }

    #[test]
    fn a_write_cut_before_its_end_leaves_no_file() {
        let folder = TempDir::new().unwrap();
        let parent = Dir::open_ambient_dir(folder.path(), ambient_authority()).unwrap();
        let mut file = unnamed(&parent, NEW_FILE).unwrap().unwrap();
        file.write_all(b"half").unwrap();
        assert_eq!(names(&folder), Vec::<OsString>::new());
        let name = give_a_name(&parent, &file).unwrap();
        assert_eq!(names(&folder), [OsString::from(&name)]);
        assert_eq!(fs::read(folder.path().join(name)).unwrap(), b"half");
    }

    #[test]
    fn a_file_system_without_unnamed_files_still_writes_whole() {
        let folder = TempDir::new().unwrap();
        let parent = Dir::open_ambient_dir(folder.path(), ambient_authority()).unwrap();
        let (name, mut file) = create_temporary(&parent, NEW_FILE).unwrap();
        file.write_all(b"whole").unwrap();
        assert_eq!(fs::read(folder.path().join(name)).unwrap(), b"whole");
    }
}
