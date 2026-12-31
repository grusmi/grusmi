use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt::{self, Write};
use std::fs::File;
use std::io::{self, Read, Seek};
use std::ops::Range;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use imara_diff::{Algorithm, Diff, Hunk, InternedInput};
use rustix::fs::{FileType, fstat, readlinkat};

use crate::copies::{
    DEEPEST_FOLDER, copied_permissions, kind_name, kind_of, names, open_file, open_folder,
    open_path, shown,
};

const LONGEST_DIFFERENCE: usize = 1 << 20;
const BIGGEST_TEXT: usize = 2 << 20;
const MOST_LINES: usize = 200_000;
const CHUNK: u64 = 64 << 10;
const CONTEXT: u32 = 3;
const PERMISSIONS: u32 = 0o7777;
const OWNER_RUNS: u32 = 0o100;
const PLAIN_PERMISSIONS: u32 = 0o644;
const PROGRAM_PERMISSIONS: u32 = 0o755;
const PLAIN_FILE: u32 = 0o100_644;
const PROGRAM_FILE: u32 = 0o100_755;
const LINK: u32 = 0o120_000;
const REPOSITORY: &str = ".git";
const LINK_REFUSED_BY_GIT: &str = ".gitmodules";
const SHORT_NAMES_REFUSED_BY_GIT: [&str; 3] = ["git", "gitmod", LONGEST_SHORT_NAME];
const LONGEST_SHORT_NAME: &str = "gi7eba";
const LENGTH_OF_A_SHORT_NAME: usize = 8;
const NOT_ALWAYS_APPLIED: &str = ", which git cannot always apply";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompareError {
    TooLong { limit: usize },
    TooManyFiles { limit: u64 },
    TooDeep { path: String },
    HardLink { path: String },
    Failed { path: String, reason: String },
}

impl fmt::Display for CompareError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompareError::TooLong { limit } => write!(
                formatter,
                "the difference is over {limit} bytes, the limit of a comparison"
            ),
            CompareError::TooManyFiles { limit } => write!(
                formatter,
                "one of the folders holds more than {limit} files, links and folders, the limit of a copy"
            ),
            CompareError::TooDeep { path } => {
                write!(formatter, "`{path}` is too many folders deep to compare")
            }
            CompareError::HardLink { path } => write!(
                formatter,
                "`{path}` is a hard link, whose other names may be outside the folder, so it cannot be compared"
            ),
            CompareError::Failed { path, reason } => {
                write!(formatter, "cannot compare `{path}`: {reason}")
            }
        }
    }
}

impl std::error::Error for CompareError {}

pub fn compare_folders(
    original: impl AsFd,
    copy: impl AsFd,
    max_files: u64,
) -> Result<String, CompareError> {
    let root = Path::new("");
    let open = |folder| open_folder(folder, ".").map_err(|error| failure(root, error));
    let (original, copy) = (open(original.as_fd())?, open(copy.as_fd())?);
    let mut comparison = Comparison {
        original: Root::new(&original, max_files),
        copy: Root::new(&copy, max_files),
        text: String::new(),
        notes: 0,
    };
    comparison.folders(true, true, root, 0)?;
    Ok(comparison.text)
}

struct Root<'r> {
    folder: &'r OwnedFd,
    max_files: u64,
    files: u64,
}

impl<'r> Root<'r> {
    fn new(folder: &'r OwnedFd, max_files: u64) -> Root<'r> {
        Root {
            folder,
            max_files,
            files: 0,
        }
    }

    fn at(&self, path: &Path) -> Place<'r> {
        Place {
            root: self.folder,
            path: path.to_path_buf(),
            open: None,
        }
    }

    fn list(&mut self, place: &mut Place<'_>) -> Result<Listing, CompareError> {
        let left = self.max_files - self.files;
        let at = place.path.clone();
        let folder = place.folder()?;
        let names = names(folder, left).map_err(|error| failure(&at, error))?;
        self.files += names.len() as u64;
        if self.files > self.max_files {
            return Err(CompareError::TooManyFiles {
                limit: self.max_files,
            });
        }
        names
            .into_iter()
            .map(|name| match kind_of(folder, &name) {
                Ok(kind) => Ok((name, kind)),
                Err(error) => Err(failure(&at.join(name), error)),
            })
            .collect()
    }
}

struct Place<'r> {
    root: &'r OwnedFd,
    path: PathBuf,
    open: Option<OwnedFd>,
}

impl Place<'_> {
    fn folder(&mut self) -> Result<&OwnedFd, CompareError> {
        let folder = match self.open.take() {
            Some(folder) => folder,
            None => open_path(self.root, &self.path).map_err(|error| failure(&self.path, error))?,
        };
        Ok(self.open.insert(folder))
    }

    fn permissions(&mut self) -> Result<u32, CompareError> {
        let found = fstat(self.folder()?).map_err(|error| failure(&self.path, error))?;
        Ok(found.st_mode)
    }

    fn thing(&mut self, name: &OsStr, kind: FileType) -> Result<Thing, CompareError> {
        if kind == FileType::Directory {
            self.open = None;
            return Ok(Thing::Folder);
        }
        let path = self.path.join(name);
        Thing::open(self.folder()?, name, kind).map_err(|error| failure(&path, error))
    }
}

struct Comparison<'r> {
    original: Root<'r>,
    copy: Root<'r>,
    text: String,
    notes: usize,
}

enum Thing {
    Folder,
    File(File, u32),
    Link(Vec<u8>),
    Other(FileType),
}

enum Content {
    Text(String),
    Binary,
    TooBig,
}

struct Side {
    mode: u32,
    content: Content,
}

type Listing = BTreeMap<OsString, FileType>;

impl Comparison<'_> {
    fn folders(
        &mut self,
        was_there: bool,
        is_there: bool,
        at: &Path,
        depth: usize,
    ) -> Result<(), CompareError> {
        if depth > DEEPEST_FOLDER {
            return Err(CompareError::TooDeep { path: shown(at) });
        }
        let mut old = was_there.then(|| self.original.at(at));
        let mut new = is_there.then(|| self.copy.at(at));
        let list = |root: &mut Root<'_>, place: &mut Option<Place<'_>>| {
            place.as_mut().map(|place| root.list(place)).transpose()
        };
        let before = list(&mut self.original, &mut old)?;
        let after = list(&mut self.copy, &mut new)?;
        match (&mut old, &mut new) {
            (Some(old), Some(new)) => {
                self.note_permissions(at, old.permissions()?, new.permissions()?)?;
            }
            (None, Some(new)) => self.note_added(at, new.permissions()?, PROGRAM_PERMISSIONS)?,
            _ => {}
        }
        if depth > 0 {
            self.note_emptiness(at, before.as_ref(), after.as_ref())?;
        }
        for name in in_path_order(before.as_ref(), after.as_ref()) {
            let path = at.join(&name);
            let open = |place: &mut Option<Place<'_>>, listing: Option<&Listing>| {
                place
                    .as_mut()
                    .zip(listing.and_then(|listing| listing.get(&name)))
                    .map(|(place, kind)| place.thing(&name, *kind))
                    .transpose()
            };
            let was = open(&mut old, before.as_ref())?;
            let is = open(&mut new, after.as_ref())?;
            refuse_hard_link(was.as_ref(), &path)?;
            if matches!(was, Some(Thing::Folder)) || matches!(is, Some(Thing::Folder)) {
                close(&mut old);
                close(&mut new);
            }
            if name == REPOSITORY {
                self.repositories(was, is, &path, depth + 1)?;
            } else {
                self.things(was, is, &path, depth + 1)?;
            }
        }
        Ok(())
    }

    fn repositories(
        &mut self,
        old: Option<Thing>,
        new: Option<Thing>,
        path: &Path,
        depth: usize,
    ) -> Result<(), CompareError> {
        let (old, new) = match (old, new) {
            (None, None) => return Ok(()),
            (None, Some(_)) => return self.note_change("repository", path, "added"),
            (Some(_), None) => return self.note_change("repository", path, "removed"),
            (Some(old), Some(new)) => (old, new),
        };
        if old.kind() != new.kind() {
            return self.note_kind(&old, &new, path, "");
        }
        if self.is_same(old, new, path, depth)? {
            return Ok(());
        }
        self.note_change("repository", path, "changed")
    }

    fn is_same(
        &mut self,
        old: Thing,
        new: Thing,
        path: &Path,
        depth: usize,
    ) -> Result<bool, CompareError> {
        match (old, new) {
            (Thing::Folder, Thing::Folder) => self.is_same_folder(path, depth),
            (Thing::File(old, was), Thing::File(new, is)) => {
                let same = same_content(&old, &new).map_err(|error| failure(path, error))?;
                Ok(same && is_kept(was, is))
            }
            (Thing::Link(old), Thing::Link(new)) => Ok(old == new),
            (Thing::Other(old), Thing::Other(new)) => Ok(old == new),
            _ => Ok(false),
        }
    }

    fn is_same_folder(&mut self, at: &Path, depth: usize) -> Result<bool, CompareError> {
        if depth > DEEPEST_FOLDER {
            return Err(CompareError::TooDeep { path: shown(at) });
        }
        let (mut old, mut new) = (self.original.at(at), self.copy.at(at));
        let listed = self.original.list(&mut old)?;
        if listed != self.copy.list(&mut new)? || !is_kept(old.permissions()?, new.permissions()?) {
            return Ok(false);
        }
        for (name, kind) in listed {
            let (was, is) = (old.thing(&name, kind)?, new.thing(&name, kind)?);
            if !self.is_same(was, is, &at.join(name), depth + 1)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn things(
        &mut self,
        old: Option<Thing>,
        new: Option<Thing>,
        path: &Path,
        depth: usize,
    ) -> Result<(), CompareError> {
        match (old, new) {
            (Some(Thing::Folder), Some(Thing::Folder)) => self.folders(true, true, path, depth),
            (Some(Thing::File(old, was)), Some(Thing::File(new, is))) => {
                self.files((&old, was), (&new, is), path)
            }
            (Some(Thing::Link(old)), Some(Thing::Link(new))) if old != new => {
                self.leaf(path, Some(Side::link(old)), Some(Side::link(new)))
            }
            (Some(Thing::Link(_)), Some(Thing::Link(_))) => Ok(()),
            (Some(Thing::Other(old)), Some(Thing::Other(new))) if old == new => Ok(()),
            (Some(old), Some(new)) => self.replaced(old, new, path, depth),
            (Some(old), None) => self.removed(old, path, depth),
            (None, Some(new)) => self.added(new, path, depth),
            (None, None) => Ok(()),
        }
    }

    fn replaced(
        &mut self,
        old: Thing,
        new: Thing,
        path: &Path,
        depth: usize,
    ) -> Result<(), CompareError> {
        if matches!((&old, &new), (Thing::Link(_), Thing::Folder)) {
            return self.note_kind(&old, &new, path, NOT_ALWAYS_APPLIED);
        }
        let (length, notes) = (self.text.len(), self.notes);
        let (was, is) = (old.kind(), new.kind());
        self.removed(old, path, depth)?;
        if self.notes == notes {
            return self.added(new, path, depth);
        }
        self.text.truncate(length);
        self.notes = notes;
        self.note_kinds(was, is, path, "")
    }

    fn note_kind(
        &mut self,
        old: &Thing,
        new: &Thing,
        path: &Path,
        why: &str,
    ) -> Result<(), CompareError> {
        self.note_kinds(old.kind(), new.kind(), path, why)
    }

    fn note_kinds(
        &mut self,
        was: FileType,
        is: FileType,
        path: &Path,
        why: &str,
    ) -> Result<(), CompareError> {
        self.note(format_args!(
            "{} changed from a {} to a {}{why}",
            quoted("", path),
            kind_name(was),
            kind_name(is)
        ))
    }

    fn removed(&mut self, old: Thing, path: &Path, depth: usize) -> Result<(), CompareError> {
        match old {
            Thing::Folder => self.folders(true, false, path, depth),
            Thing::File(file, permissions) => {
                self.leaf(path, Some(Side::file(&file, permissions, path)?), None)
            }
            Thing::Link(target) => self.leaf(path, Some(Side::link(target)), None),
            Thing::Other(kind) => self.note_change(kind_name(kind), path, "removed"),
        }
    }

    fn added(&mut self, new: Thing, path: &Path, depth: usize) -> Result<(), CompareError> {
        match new {
            Thing::Folder => self.folders(false, true, path, depth),
            Thing::File(file, permissions) => {
                self.leaf(path, None, Some(Side::file(&file, permissions, path)?))?;
                self.note_added(path, permissions, plain_like(permissions))
            }
            Thing::Link(target) => self.leaf(path, None, Some(Side::link(target))),
            Thing::Other(kind) => self.note_change(kind_name(kind), path, "added"),
        }
    }

    fn files(
        &mut self,
        (old, was): (&File, u32),
        (new, is): (&File, u32),
        path: &Path,
    ) -> Result<(), CompareError> {
        let notes = self.notes;
        let same_mode = file_mode(was) == file_mode(is);
        if !same_content(old, new).map_err(|error| failure(path, error))? {
            let (old, new) = (Side::file(old, was, path)?, Side::file(new, is, path)?);
            self.leaf(path, Some(old), Some(new))?;
        } else if !same_mode {
            self.leaf(path, Some(Side::unread(was)), Some(Side::unread(is)))?;
        }
        let is_told = !same_mode && self.notes == notes && fits_a_diff(was) && fits_a_diff(is);
        if is_told {
            return Ok(());
        }
        self.note_permissions(path, was, is)
    }

    fn leaf(
        &mut self,
        path: &Path,
        old: Option<Side>,
        new: Option<Side>,
    ) -> Result<(), CompareError> {
        let mode = |side: &Option<Side>| side.as_ref().map(|side| side.mode);
        let content = |side: Option<Side>| {
            side.map_or_else(|| Content::Text(String::new()), |side| side.content)
        };
        let (was, is) = (mode(&old), mode(&new));
        let is_link = is.or(was) == Some(LINK);
        let change = match (was, is) {
            (None, _) => "added",
            (_, None) => "removed",
            _ => "changed",
        };
        let label = if is_link { "link" } else { "file" };
        match (content(old), content(new)) {
            (Content::Text(old), Content::Text(new)) if !refused_by_git(path, is_link) => {
                self.header(path, was, is, old != new)?;
                self.hunks(&old, &new)
            }
            (Content::Binary, _) | (_, Content::Binary) if !is_link => {
                self.note_change("binary file", path, change)
            }
            (Content::TooBig, _) | (_, Content::TooBig) => self.note(format_args!(
                "the {label} {} was {change} and is too big to show",
                quoted("", path)
            )),
            _ => self.note_change(label, path, change),
        }
    }

    fn header(
        &mut self,
        path: &Path,
        old: Option<u32>,
        new: Option<u32>,
        has_hunks: bool,
    ) -> Result<(), CompareError> {
        let (from, to) = (quoted("a/", path), quoted("b/", path));
        self.push(format_args!("diff --git {from} {to}\n"))?;
        match (old, new) {
            (None, Some(mode)) => self.push(format_args!("new file mode {mode:o}\n"))?,
            (Some(mode), None) => self.push(format_args!("deleted file mode {mode:o}\n"))?,
            (Some(was), Some(is)) if was != is || is == LINK => {
                self.push(format_args!("old mode {was:o}\nnew mode {is:o}\n"))?;
            }
            _ => {}
        }
        if !has_hunks {
            return Ok(());
        }
        let side = |mode: Option<u32>, name| mode.map_or("/dev/null".to_owned(), |_| name);
        self.push(format_args!(
            "--- {}\n+++ {}\n",
            side(old, from),
            side(new, to)
        ))
    }

    fn hunks(&mut self, old: &str, new: &str) -> Result<(), CompareError> {
        let old_lines: Vec<&str> = old.split_inclusive('\n').collect();
        let new_lines: Vec<&str> = new.split_inclusive('\n').collect();
        for group in close_together(changes(&old_lines, &new_lines)) {
            let (Some(first), Some(last)) = (group.first(), group.last()) else {
                continue;
            };
            let lead = first.before.start.min(CONTEXT);
            let tail = (old_lines.len() as u32 - last.before.end).min(CONTEXT);
            let before = first.before.start - lead..last.before.end + tail;
            let after = first.after.start - lead..last.after.end + tail;
            self.push(format_args!("@@ -{} +{} @@\n", span(&before), span(&after)))?;
            let mut reached = before.start;
            for hunk in &group {
                self.lines(' ', &old_lines, reached..hunk.before.start)?;
                self.lines('-', &old_lines, hunk.before.clone())?;
                self.lines('+', &new_lines, hunk.after.clone())?;
                reached = hunk.before.end;
            }
            self.lines(' ', &old_lines, reached..before.end)?;
        }
        Ok(())
    }

    fn lines(&mut self, mark: char, lines: &[&str], range: Range<u32>) -> Result<(), CompareError> {
        for line in &lines[range.start as usize..range.end as usize] {
            let ending = if line.ends_with('\n') {
                ""
            } else {
                "\n\\ No newline at end of file\n"
            };
            self.push(format_args!("{mark}{line}{ending}"))?;
        }
        Ok(())
    }

    fn note_permissions(&mut self, path: &Path, was: u32, is: u32) -> Result<(), CompareError> {
        if is_kept(was, is) {
            return Ok(());
        }
        let (was, is) = (was & PERMISSIONS, is & PERMISSIONS);
        let name = if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        };
        self.note(format_args!(
            "the permissions of {} changed from {was:o} to {is:o}",
            quoted("", name)
        ))
    }

    fn note_added(&mut self, path: &Path, is: u32, told: u32) -> Result<(), CompareError> {
        let is = is & PERMISSIONS;
        if is == told {
            return Ok(());
        }
        self.note(format_args!(
            "the permissions of {} are {is:o}",
            quoted("", path)
        ))
    }

    fn note_emptiness(
        &mut self,
        path: &Path,
        before: Option<&Listing>,
        after: Option<&Listing>,
    ) -> Result<(), CompareError> {
        let was_empty = before.is_some_and(BTreeMap::is_empty);
        let is_empty = after.is_some_and(BTreeMap::is_empty);
        if is_empty && !was_empty {
            self.note_change("empty folder", path, "added")
        } else if was_empty && after.is_none() {
            self.note_change("empty folder", path, "removed")
        } else {
            Ok(())
        }
    }

    fn note_change(&mut self, label: &str, path: &Path, change: &str) -> Result<(), CompareError> {
        self.note(format_args!(
            "the {label} {} was {change}",
            quoted("", path)
        ))
    }

    fn note(&mut self, what: fmt::Arguments<'_>) -> Result<(), CompareError> {
        self.notes += 1;
        self.push(format_args!("Not included: {what}\n"))
    }

    fn push(&mut self, text: fmt::Arguments<'_>) -> Result<(), CompareError> {
        let written = self.text.write_fmt(text);
        if written.is_err() || self.text.len() > LONGEST_DIFFERENCE {
            return Err(CompareError::TooLong {
                limit: LONGEST_DIFFERENCE,
            });
        }
        Ok(())
    }
}

impl Thing {
    fn open(folder: &OwnedFd, name: &OsStr, kind: FileType) -> io::Result<Thing> {
        Ok(match kind {
            FileType::Directory => Thing::Folder,
            FileType::Symlink => Thing::Link(readlinkat(folder, name, Vec::new())?.into_bytes()),
            FileType::RegularFile => {
                let file = open_file(folder, name)?;
                let found = fstat(&file)?;
                match FileType::from_raw_mode(found.st_mode) {
                    FileType::RegularFile => Thing::File(file, found.st_mode),
                    other => Thing::Other(other),
                }
            }
            other => Thing::Other(other),
        })
    }

    fn kind(&self) -> FileType {
        match self {
            Thing::Folder => FileType::Directory,
            Thing::File(..) => FileType::RegularFile,
            Thing::Link(_) => FileType::Symlink,
            Thing::Other(kind) => *kind,
        }
    }
}

impl Side {
    fn file(file: &File, permissions: u32, path: &Path) -> Result<Side, CompareError> {
        Ok(Side {
            mode: file_mode(permissions),
            content: content_of(file, path)?,
        })
    }

    fn unread(permissions: u32) -> Side {
        Side {
            mode: file_mode(permissions),
            content: Content::Text(String::new()),
        }
    }

    fn link(target: Vec<u8>) -> Side {
        Side {
            mode: LINK,
            content: String::from_utf8(target).map_or(Content::Binary, Content::Text),
        }
    }
}

fn refuse_hard_link(original: Option<&Thing>, path: &Path) -> Result<(), CompareError> {
    let Some(Thing::File(file, _)) = original else {
        return Ok(());
    };
    let found = fstat(file).map_err(|error| failure(path, error))?;
    if found.st_nlink > 1 {
        return Err(CompareError::HardLink { path: shown(path) });
    }
    Ok(())
}

fn close(place: &mut Option<Place<'_>>) {
    if let Some(place) = place {
        place.open = None;
    }
}

fn in_path_order(before: Option<&Listing>, after: Option<&Listing>) -> Vec<OsString> {
    let folders: BTreeSet<&OsString> = [before, after]
        .into_iter()
        .flatten()
        .flatten()
        .filter(|(_, kind)| **kind == FileType::Directory)
        .map(|(name, _)| name)
        .collect();
    let mut names: Vec<&OsString> = [before, after]
        .into_iter()
        .flatten()
        .flat_map(BTreeMap::keys)
        .collect();
    names.sort_by_cached_key(|name| {
        let mut key = name.as_bytes().to_vec();
        if folders.contains(name) {
            key.push(b'/');
        }
        key
    });
    names.dedup();
    names.into_iter().cloned().collect()
}

fn is_kept(was: u32, is: u32) -> bool {
    let is = is & PERMISSIONS;
    is == was & PERMISSIONS || is == copied_permissions(was)
}

fn fits_a_diff(mode: u32) -> bool {
    mode & PERMISSIONS == plain_like(mode)
}

fn plain_like(mode: u32) -> u32 {
    if mode & OWNER_RUNS == 0 {
        PLAIN_PERMISSIONS
    } else {
        PROGRAM_PERMISSIONS
    }
}

fn file_mode(mode: u32) -> u32 {
    if mode & OWNER_RUNS == 0 {
        PLAIN_FILE
    } else {
        PROGRAM_FILE
    }
}

fn same_content(mut old: &File, mut new: &File) -> io::Result<bool> {
    if old.metadata()?.len() != new.metadata()?.len() {
        return Ok(false);
    }
    let (mut left, mut right) = (Vec::new(), Vec::new());
    loop {
        left.clear();
        right.clear();
        old.take(CHUNK).read_to_end(&mut left)?;
        new.take(CHUNK).read_to_end(&mut right)?;
        if left != right || left.is_empty() {
            old.rewind()?;
            new.rewind()?;
            return Ok(left == right);
        }
    }
}

fn content_of(file: &File, path: &Path) -> Result<Content, CompareError> {
    let mut bytes = Vec::new();
    file.take(BIGGEST_TEXT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| failure(path, error))?;
    let whole = bytes.len() <= BIGGEST_TEXT;
    let is_text = !bytes.contains(&0)
        && std::str::from_utf8(&bytes)
            .map_or_else(|error| !whole && error.error_len().is_none(), |_| true);
    if !is_text {
        return Ok(Content::Binary);
    }
    let lines = bytes.iter().filter(|byte| **byte == b'\n').count();
    if !whole || lines > MOST_LINES {
        return Ok(Content::TooBig);
    }
    Ok(String::from_utf8(bytes).map_or(Content::Binary, Content::Text))
}

fn changes(old: &[&str], new: &[&str]) -> Vec<Hunk> {
    let mut input: InternedInput<&str> = InternedInput::default();
    input.update_before(old.iter().copied());
    input.update_after(new.iter().copied());
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    diff.hunks().collect()
}

fn close_together(hunks: Vec<Hunk>) -> Vec<Vec<Hunk>> {
    let mut groups: Vec<Vec<Hunk>> = Vec::new();
    for hunk in hunks {
        match groups.last_mut() {
            Some(group)
                if group
                    .last()
                    .is_some_and(|last| hunk.before.start - last.before.end <= 2 * CONTEXT) =>
            {
                group.push(hunk);
            }
            _ => groups.push(vec![hunk]),
        }
    }
    groups
}

fn span(lines: &Range<u32>) -> String {
    let start = lines.start + u32::from(!lines.is_empty());
    format!("{start},{}", lines.len())
}

fn quoted(side: &str, path: &Path) -> String {
    let bytes = path.as_os_str().as_bytes();
    let mut escaped = String::new();
    for chunk in bytes.utf8_chunks() {
        for character in chunk.valid().chars() {
            match character {
                '"' | '\\' => escaped.extend(['\\', character]),
                '\n' => escaped.push_str("\\n"),
                '\t' => escaped.push_str("\\t"),
                ' ' => escaped.push(' '),
                _ if is_plain(character) => escaped.push(character),
                _ => escaped.push_str(&octal(character.encode_utf8(&mut [0; 4]).as_bytes())),
            }
        }
        escaped.push_str(&octal(chunk.invalid()));
    }
    if escaped.as_bytes() == bytes && !escaped.contains(' ') {
        format!("{side}{escaped}")
    } else {
        format!("\"{side}{escaped}\"")
    }
}

fn is_plain(character: char) -> bool {
    character == '\'' || character.escape_debug().eq([character])
}

fn octal(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("\\{byte:03o}")).collect()
}

fn refused_by_git(path: &Path, is_link: bool) -> bool {
    path.as_os_str()
        .as_bytes()
        .split(|byte| matches!(byte, b'/' | b'\\'))
        .map(as_windows_reads_it)
        .any(|name| {
            name.eq_ignore_ascii_case(REPOSITORY.as_bytes())
                || is_link && name.eq_ignore_ascii_case(LINK_REFUSED_BY_GIT.as_bytes())
                || is_refused_short_name(name)
        })
}

fn as_windows_reads_it(name: &[u8]) -> &[u8] {
    let name = name.split(|byte| *byte == b':').next().unwrap_or(name);
    let end = name
        .iter()
        .rposition(|byte| !matches!(byte, b' ' | b'.'))
        .map_or(0, |last| last + 1);
    &name[..end]
}

fn is_refused_short_name(name: &[u8]) -> bool {
    let Some(tilde) = name.iter().position(|byte| *byte == b'~') else {
        return false;
    };
    let (stem, number) = (&name[..tilde], &name[tilde + 1..]);
    let is_known = |known: &&str| stem.eq_ignore_ascii_case(known.as_bytes());
    let is_cut = name.len() == LENGTH_OF_A_SHORT_NAME
        && !stem.is_empty()
        && LONGEST_SHORT_NAME
            .as_bytes()
            .get(..stem.len())
            .is_some_and(|start| stem.eq_ignore_ascii_case(start));
    !number.is_empty()
        && number.iter().all(u8::is_ascii_digit)
        && (is_cut || SHORT_NAMES_REFUSED_BY_GIT.iter().any(is_known))
}

fn failure(path: &Path, reason: impl fmt::Display) -> CompareError {
    CompareError::Failed {
        path: shown(path),
        reason: reason.to_string(),
    }
}
