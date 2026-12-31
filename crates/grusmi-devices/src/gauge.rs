use std::collections::HashSet;
use std::ffi::OsStr;
use std::future;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::time::Duration;

use rustix::fs::{AtFlags, FileType, Stat, statat};
use tokio::task::spawn_blocking;
use tokio::time::{Instant, sleep};

use crate::copies::{CopyLimits, CopySize, DEEPEST_FOLDER, names, open_folder};

const PAUSE: Duration = Duration::from_secs(2);
const REST_PER_MEASURE: u32 = 10;
const BLOCK: u64 = 512;

pub(crate) struct Gauge {
    what: String,
    folders: Vec<OwnedFd>,
    limits: CopyLimits,
}

impl Gauge {
    pub(crate) fn new(what: String, folders: Vec<OwnedFd>, limits: CopyLimits) -> Gauge {
        Gauge {
            what,
            folders,
            limits,
        }
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        let mut measure = Measure {
            limits: self.limits,
            size: CopySize::default(),
            linked: HashSet::new(),
        };
        let measured = self
            .folders
            .iter()
            .try_for_each(|folder| measure.add(folder, 0));
        measured.map_err(|excess| format!("{} {excess}", self.what))
    }

    pub(crate) async fn overflow(self) -> String {
        let gauge = Arc::new(self);
        let mut pause = PAUSE;
        loop {
            sleep(pause).await;
            let started = Instant::now();
            let measuring = Arc::clone(&gauge);
            match spawn_blocking(move || measuring.check()).await {
                Ok(Ok(())) => pause = PAUSE.max(started.elapsed() * REST_PER_MEASURE),
                Ok(Err(problem)) => return problem,
                Err(_) => return future::pending().await,
            }
        }
    }
}

struct Measure {
    limits: CopyLimits,
    size: CopySize,
    linked: HashSet<(u64, u64)>,
}

impl Measure {
    fn add(&mut self, folder: &OwnedFd, depth: usize) -> Result<(), String> {
        if depth > DEEPEST_FOLDER {
            return Err(format!("is more than {DEEPEST_FOLDER} folders deep"));
        }
        let left = self.limits.max_files - self.size.files;
        let Ok(names) = names(folder, left) else {
            return Ok(());
        };
        self.size.files += names.len() as u64;
        if self.size.files > self.limits.max_files {
            return Err(format!(
                "holds more than {} files, links and folders, the limit of a copy",
                self.limits.max_files
            ));
        }
        for name in names {
            self.add_entry(folder, &name, depth)?;
        }
        Ok(())
    }

    fn add_entry(&mut self, folder: &OwnedFd, name: &OsStr, depth: usize) -> Result<(), String> {
        let Ok(found) = statat(folder, name, AtFlags::SYMLINK_NOFOLLOW) else {
            return Ok(());
        };
        match FileType::from_raw_mode(found.st_mode) {
            FileType::Directory => match open_folder(folder, name) {
                Ok(inner) => self.add(&inner, depth + 1),
                Err(_) => Ok(()),
            },
            FileType::RegularFile => self.add_file(&found),
            _ => Ok(()),
        }
    }

    fn add_file(&mut self, found: &Stat) -> Result<(), String> {
        if found.st_nlink > 1 && !self.linked.insert((found.st_dev, found.st_ino)) {
            return Ok(());
        }
        self.size.bytes = self.size.bytes.saturating_add(taken_by(found));
        if self.size.bytes > self.limits.max_bytes {
            return Err(format!(
                "takes more than {} bytes, the limit of a copy",
                self.limits.max_bytes
            ));
        }
        Ok(())
    }
}

fn taken_by(file: &Stat) -> u64 {
    let size = file.st_size as u64;
    let written = (file.st_blocks as u64).saturating_mul(BLOCK);
    let rounded = size.next_multiple_of((file.st_blksize as u64).max(1));
    if written > rounded {
        written
    } else {
        written.min(size)
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};

    use rustix::fs::{FallocateFlags, fallocate};
    use tempfile::TempDir;

    use super::*;

    fn problem(folder: &TempDir, max_bytes: u64, max_files: u64) -> Option<String> {
        let limits = CopyLimits {
            max_bytes,
            max_files,
        };
        let opened = File::open(folder.path()).unwrap().into();
        let gauge = Gauge::new("it".to_owned(), vec![opened], limits);
        gauge.check().err()
    }

    const TOO_BIG: &str = "it takes more than 9999 bytes, the limit of a copy";

    #[test]
    fn what_a_folder_holds_is_counted_with_what_is_inside() {
        let folder = TempDir::new().unwrap();
        fs::create_dir(folder.path().join("inner")).unwrap();
        fs::write(folder.path().join("one"), vec![b'x'; 5_000]).unwrap();
        fs::write(folder.path().join("inner/two"), vec![b'x'; 5_000]).unwrap();
        assert_eq!(problem(&folder, 10_000, 3), None);
        assert_eq!(problem(&folder, 9_999, 3).as_deref(), Some(TOO_BIG));
        assert_eq!(
            problem(&folder, 10_000, 2).as_deref(),
            Some("it holds more than 2 files, links and folders, the limit of a copy")
        );
    }

    #[test]
    fn a_file_counts_what_it_takes_and_not_what_it_says() {
        let folder = TempDir::new().unwrap();
        let hollow = File::create(folder.path().join("hollow")).unwrap();
        hollow.set_len(1 << 40).unwrap();
        assert_eq!(problem(&folder, 9_999, 9), None);
        let reserved = File::create(folder.path().join("reserved")).unwrap();
        fallocate(&reserved, FallocateFlags::KEEP_SIZE, 0, 1 << 20).unwrap();
        assert_eq!(problem(&folder, 9_999, 9).as_deref(), Some(TOO_BIG));
    }

    #[test]
    fn a_file_with_two_names_is_counted_once() {
        let folder = TempDir::new().unwrap();
        fs::write(folder.path().join("one"), vec![b'x'; 9_000]).unwrap();
        fs::hard_link(folder.path().join("one"), folder.path().join("two")).unwrap();
        assert_eq!(problem(&folder, 9_999, 9), None);
    }

    #[test]
    fn a_link_is_never_followed() {
        let elsewhere = TempDir::new().unwrap();
        fs::write(elsewhere.path().join("big"), vec![b'x'; 20_000]).unwrap();
        let folder = TempDir::new().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), folder.path().join("away")).unwrap();
        assert_eq!(problem(&folder, 9_999, 1), None);
    }

    #[test]
    fn a_folder_that_never_ends_is_too_deep() {
        let folder = TempDir::new().unwrap();
        let inner = "a/".repeat(DEEPEST_FOLDER);
        fs::create_dir_all(folder.path().join(&inner)).unwrap();
        assert_eq!(problem(&folder, 9_999, 999), None);
        fs::create_dir(folder.path().join(&inner).join("a")).unwrap();
        assert_eq!(
            problem(&folder, 9_999, 999).as_deref(),
            Some("it is more than 128 folders deep")
        );
    }
}
