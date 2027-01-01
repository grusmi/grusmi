use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use rustix::fs::{
    AtFlags, FileType, FlockOperation, Mode, OFlags, flock, fstat, mkdirat, open, openat, renameat,
    unlinkat,
};
use rustix::io::Errno;

use crate::error::Failure;
use crate::live::shown;

const LARGEST: u64 = 1024 * 1024;

pub(crate) struct Place {
    pub(crate) path: PathBuf,
    handle: OwnedFd,
}

fn failed(path: &Path, problem: impl std::fmt::Display) -> Failure {
    Failure::usage(format!("{}: {problem}", shown(path)))
}

fn temporary(name: &str) -> String {
    format!(".{name}.{}.partial", std::process::id())
}

const FOLDER: OFlags = OFlags::DIRECTORY.union(OFlags::CLOEXEC);

impl Place {
    pub(crate) fn open(path: &Path) -> Result<Place, Failure> {
        let handle = open(path, FOLDER, Mode::empty()).map_err(|error| failed(path, error))?;
        Ok(Place {
            path: path.to_owned(),
            handle,
        })
    }

    pub(crate) fn inside(&self, name: &str) -> Result<Option<Place>, Failure> {
        let path = self.path.join(name);
        let flags = FOLDER | OFlags::NOFOLLOW;
        match openat(&self.handle, name, flags, Mode::empty()) {
            Ok(handle) => Ok(Some(Place { path, handle })),
            Err(Errno::NOENT) => Ok(None),
            Err(Errno::LOOP | Errno::NOTDIR) => {
                Err(failed(&path, "it must be a folder, and not a link to one"))
            }
            Err(error) => Err(failed(&path, error)),
        }
    }

    pub(crate) fn make_inside(&self, name: &str) -> Result<(Place, bool), Failure> {
        let path = self.path.join(name);
        let made = match mkdirat(&self.handle, name, Mode::from_raw_mode(0o777)) {
            Ok(()) => true,
            Err(Errno::EXIST) => false,
            Err(error) => return Err(failed(&path, error)),
        };
        self.inside(name)?
            .map(|place| (place, made))
            .ok_or_else(|| failed(&path, "it disappeared"))
    }

    pub(crate) fn remove_folder(&self, name: &str) {
        let _ = unlinkat(&self.handle, name, AtFlags::REMOVEDIR);
    }

    pub(crate) fn lock(&self) -> Result<(), Failure> {
        flock(&self.handle, FlockOperation::LockExclusive)
            .map_err(|error| failed(&self.path, error))
    }

    pub(crate) fn read(&self, name: &str) -> Result<Option<Vec<u8>>, Failure> {
        let path = self.path.join(name);
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file = match openat(&self.handle, name, flags, Mode::empty()) {
            Ok(file) => file,
            Err(Errno::NOENT) => return Ok(None),
            Err(Errno::LOOP) => return Err(failed(&path, "it is a link")),
            Err(error) => return Err(failed(&path, error)),
        };
        let kind = fstat(&file).map_err(|error| failed(&path, error))?.st_mode;
        if FileType::from_raw_mode(kind) != FileType::RegularFile {
            return Err(failed(&path, "it is not a plain file"));
        }
        let mut bytes = Vec::new();
        File::from(file)
            .take(LARGEST + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| failed(&path, error))?;
        if bytes.len() as u64 > LARGEST {
            return Err(failed(&path, "it has more than 1 MiB"));
        }
        Ok(Some(bytes))
    }

    fn prepare(&self, name: &str, bytes: &[u8]) -> Result<(), Failure> {
        let temporary = temporary(name);
        let path = self.path.join(name);
        let _ = unlinkat(&self.handle, &temporary, AtFlags::empty());
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        let file = openat(&self.handle, &temporary, flags, Mode::from_raw_mode(0o666))
            .map_err(|error| failed(&path, error))?;
        let mut file = File::from(file);
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|error| {
                self.discard(name);
                failed(&path, error)
            })
    }

    fn discard(&self, name: &str) {
        let _ = unlinkat(&self.handle, temporary(name), AtFlags::empty());
    }

    fn put(&self, name: &str) -> Result<(), Failure> {
        renameat(&self.handle, temporary(name), &self.handle, name)
            .map_err(|error| failed(&self.path.join(name), error))
    }

    fn restore(&self, name: &str, before: Option<&[u8]>) {
        match before {
            Some(bytes) => {
                let _ = self.prepare(name, bytes).and_then(|()| self.put(name));
            }
            None => {
                let _ = unlinkat(&self.handle, name, AtFlags::empty());
            }
        }
    }

    pub(crate) fn write_all(&self, files: &[(&str, &[u8])]) -> Result<(), Failure> {
        let mut before = Vec::new();
        for (name, _) in files {
            before.push(self.read(name)?);
        }
        let prepared = files
            .iter()
            .try_for_each(|(name, bytes)| self.prepare(name, bytes));
        let mut done = 0;
        let written = prepared.and_then(|()| {
            files.iter().try_for_each(|(name, _)| {
                self.put(name)?;
                done += 1;
                Ok(())
            })
        });
        if written.is_err() {
            for ((name, _), before) in files.iter().zip(&before).take(done) {
                self.restore(name, before.as_deref());
            }
            for (name, _) in files {
                self.discard(name);
            }
        }
        written
    }

    pub(crate) fn write(&self, name: &str, bytes: &[u8]) -> Result<(), Failure> {
        self.write_all(&[(name, bytes)])
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn when_one_file_cannot_be_written_the_others_stay_as_they_were() {
        let root = TempDir::new().unwrap();
        fs::write(root.path().join("old"), "before").unwrap();
        fs::create_dir(root.path().join("folder")).unwrap();
        let place = Place::open(root.path()).unwrap();
        let files: [(&str, &[u8]); 2] = [("old", b"after"), ("new", b"after")];
        for (name, _) in files {
            place.prepare(name, b"").unwrap();
        }
        assert!(place.write_all(&[files[0], ("folder", b"x")]).is_err());
        assert!(place.write_all(&[files[1], ("a/b", b"x")]).is_err());
        place.discard("old");
        assert_eq!(names(root.path()), ["folder", "old"]);
        assert_eq!(fs::read(root.path().join("old")).unwrap(), b"before");
        place.write_all(&files).unwrap();
        assert_eq!(names(root.path()), ["folder", "new", "old"]);
        assert_eq!(fs::read(root.path().join("old")).unwrap(), b"after");
    }

    #[test]
    fn a_rename_that_fails_puts_back_what_was_already_replaced() {
        let root = TempDir::new().unwrap();
        fs::write(root.path().join("old"), "before").unwrap();
        let place = Place::open(root.path()).unwrap();
        place.write("old", b"after").unwrap();
        place.restore("old", Some(b"before"));
        assert_eq!(fs::read(root.path().join("old")).unwrap(), b"before");
        place.restore("old", None);
        assert!(names(root.path()).is_empty());
    }

    #[test]
    fn a_link_is_never_followed() {
        let root = TempDir::new().unwrap();
        let away = TempDir::new().unwrap();
        fs::write(away.path().join("file"), "theirs").unwrap();
        std::os::unix::fs::symlink(away.path(), root.path().join("ana")).unwrap();
        std::os::unix::fs::symlink(away.path().join("file"), root.path().join("x")).unwrap();
        let place = Place::open(root.path()).unwrap();
        assert!(place.inside("ana").is_err());
        assert!(place.make_inside("ana").is_err());
        assert!(place.read("x").is_err());
        assert!(place.write("x", b"mine").is_err());
        assert_eq!(fs::read(away.path().join("file")).unwrap(), b"theirs");
    }
}
