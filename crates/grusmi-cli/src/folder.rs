use std::fs::{self, File};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use grusmi_lang::{LONGEST_PART, MOST_PARTS, Parts, is_part, named_neighbours, named_parts};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat, open, openat, statat};
use rustix::io::Errno;

use crate::error::Failure;
use crate::live::shown;
use crate::reading::{read_source, read_start};
use crate::source::EXTENSIONS;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Sources {
    pub(crate) text: String,
    pub(crate) parts: Parts,
}

fn unreadable(path: &Path, problem: impl std::fmt::Display) -> Failure {
    Failure::usage(format!("{}: {problem}", shown(path)))
}

fn with_extensions(name: &str) -> [String; 2] {
    EXTENSIONS.map(|extension| format!("{name}.{extension}"))
}

struct Folder {
    path: PathBuf,
    handle: OwnedFd,
}

impl Folder {
    fn open(path: &Path) -> Result<Folder, Failure> {
        let handle = open(path, OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())
            .map_err(|error| unreadable(path, error))?;
        Ok(Folder {
            path: path.to_owned(),
            handle,
        })
    }

    fn is_there(&self, name: &str) -> Result<bool, Failure> {
        let path = self.path.join(name);
        match statat(&self.handle, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(found) if FileType::from_raw_mode(found.st_mode) == FileType::Symlink => {
                Err(unreadable(
                    &path,
                    "it is a link, and the parts of a program are never read through one",
                ))
            }
            Ok(_) => Ok(true),
            Err(Errno::NOENT) => Ok(false),
            Err(error) => Err(unreadable(&path, error)),
        }
    }

    fn open_inside(&self, name: &str, flags: OFlags) -> Result<OwnedFd, Failure> {
        let flags = flags | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        openat(&self.handle, name, flags, Mode::empty())
            .map_err(|error| unreadable(&self.path.join(name), error))
    }

    fn of_an_author(&self, author: &str) -> Result<Option<Folder>, Failure> {
        if !self.is_there(author)? {
            return Ok(None);
        }
        let found = statat(&self.handle, author, AtFlags::SYMLINK_NOFOLLOW);
        let is_a_folder =
            |found: Stat| FileType::from_raw_mode(found.st_mode) == FileType::Directory;
        if !found.is_ok_and(is_a_folder) {
            return Ok(None);
        }
        Ok(Some(Folder {
            path: self.path.join(author),
            handle: self.open_inside(author, OFlags::DIRECTORY)?,
        }))
    }

    fn only_one(&self, name: &str) -> Result<Option<String>, Failure> {
        let [long, short] = with_extensions(name);
        match (self.is_there(&long)?, self.is_there(&short)?) {
            (true, true) => Err(Failure::usage(format!(
                "`{}` and `{}` are the same part: keep one of them",
                shown(&self.path.join(long)),
                shown(&self.path.join(short))
            ))),
            (true, false) => Ok(Some(long)),
            (false, true) => Ok(Some(short)),
            (false, false) => Ok(None),
        }
    }

    fn read(&self, name: &str) -> Result<Option<String>, Failure> {
        let Some(name) = self.only_one(name)? else {
            return Ok(None);
        };
        let path = self.path.join(&name);
        let refuse = |problem: &dyn std::fmt::Display| unreadable(&path, problem);
        let file = File::from(self.open_inside(&name, OFlags::RDONLY)?);
        if !file.metadata().map_err(|error| refuse(&error))?.is_file() {
            return Err(refuse(&"it is not a plain file"));
        }
        let start = read_start(file, LONGEST_PART).map_err(|error| refuse(&error))?;
        if start.len() > LONGEST_PART {
            return Err(refuse(&format!("a part has at most {LONGEST_PART} bytes")));
        }
        let text = String::from_utf8(start).map_err(|error| refuse(&error))?;
        Ok(Some(text))
    }

    fn part(&self, name: &str) -> Result<Option<String>, Failure> {
        match name.split_once('/') {
            Some((author, part)) => match self.of_an_author(author)? {
                Some(folder) => folder.read(part),
                None => Ok(None),
            },
            None => self.read(name),
        }
    }
}

fn read_parts(folder: &Path, text: &str) -> Result<Parts, Failure> {
    let (named, neighbours) = (named_parts(text), named_neighbours(text));
    let mut parts = Parts::new();
    if named.is_empty() && neighbours.is_empty() {
        return Ok(parts);
    }
    let folder = Folder::open(folder)?;
    let too_many = || Failure::usage(format!("a program has at most {MOST_PARTS} parts"));
    for name in named {
        let Some(part) = folder.part(&name)? else {
            continue;
        };
        if parts.len() == MOST_PARTS {
            return Err(too_many());
        }
        parts.insert(name, part);
    }
    let used = parts.len();
    for name in neighbours {
        if parts.contains_key(&name) {
            continue;
        }
        let part = folder.part(&name).ok().flatten();
        if let Some(part) = part.filter(|part| is_part(part)) {
            if parts.len() == used + MOST_PARTS {
                return Err(too_many());
            }
            parts.insert(name, part);
        }
    }
    Ok(parts)
}

fn main_file(path: &Path) -> Result<PathBuf, Failure> {
    let is_a_folder = fs::metadata(path).is_ok_and(|metadata| metadata.is_dir());
    if !is_a_folder {
        return Ok(path.to_owned());
    }
    let whole = path
        .canonicalize()
        .map_err(|error| unreadable(path, error))?;
    let name = whole.file_name().unwrap_or_default().to_string_lossy();
    let found = Folder::open(path)?.only_one(&name)?;
    found.map(|name| path.join(name)).ok_or_else(|| {
        Failure::usage(format!(
            "`{}` has no {}.{}, the file of its program: give it that name, or name the file",
            shown(path),
            crate::live::printable(&name),
            EXTENSIONS[0]
        ))
    })
}

pub(crate) fn read_program(path: &Path) -> Result<Sources, Failure> {
    let file = main_file(path)?;
    let text = read_source(&file)?;
    let folder = file
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parts = read_parts(folder, &text)?;
    Ok(Sources { text, parts })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;
    use tempfile::TempDir;

    const MAIN: &str = "Program shop\nInput x: a text\n\nClassify {x}, using ./classify, into y\nPolish {y}, using ana/polish, into z\nWrite {z}, using emojis and jokes, into w\nReturn w\n";

    fn folder(files: &[(&str, &str)]) -> (TempDir, PathBuf) {
        let root = TempDir::new().unwrap();
        let shop = root.path().join("shop");
        for (name, text) in files {
            let path = shop.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        (root, shop)
    }

    fn message(path: &Path) -> String {
        read_program(path).unwrap_err().message
    }

    #[test]
    fn a_folder_and_its_main_file_are_the_same_program() {
        let (_root, shop) = folder(&[
            ("shop.grus", MAIN),
            ("classify.grus", "To classify"),
            ("ana/polish.g", "To polish"),
            ("unused.grus", "To do nothing"),
        ]);
        let read = read_program(&shop).unwrap();
        assert_eq!(read.text, MAIN);
        let names: Vec<&str> = read.parts.keys().map(String::as_str).collect();
        assert_eq!(names, ["ana/polish", "classify"]);
        assert_eq!(read_program(&shop.join("shop.grus")).unwrap(), read);
    }

    #[test]
    fn a_part_that_does_not_exist_is_left_to_the_compiler() {
        let (_root, shop) = folder(&[("shop.grus", MAIN)]);
        assert!(read_program(&shop).unwrap().parts.is_empty());
        let (_root, shop) = folder(&[("shop.grus", MAIN), ("ana", "a file")]);
        assert!(read_program(&shop).unwrap().parts.is_empty());
    }

    #[test]
    fn a_folder_without_its_main_file_says_which_one_is_missing() {
        let (_root, shop) = folder(&[("other.grus", MAIN)]);
        assert!(
            message(&shop).contains("has no shop.grus"),
            "{}",
            message(&shop)
        );
        let (_root, shop) = folder(&[("shop.grus", MAIN), ("shop.g", MAIN)]);
        assert!(message(&shop).contains("keep one of them"));
    }

    #[test]
    fn a_link_is_never_followed_to_read_a_part() {
        let (root, shop) = folder(&[("shop.grus", MAIN)]);
        let secret = root.path().join("secret");
        fs::write(&secret, "a key").unwrap();
        symlink(&secret, shop.join("classify.grus")).unwrap();
        assert!(message(&shop).contains("it is a link"));
        fs::remove_file(shop.join("classify.grus")).unwrap();
        let outside = root.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("polish.grus"), "To polish").unwrap();
        symlink(&outside, shop.join("ana")).unwrap();
        assert!(message(&shop).contains("it is a link"));
    }

    #[test]
    fn only_plain_files_of_a_reasonable_size_are_read() {
        let (_root, shop) = folder(&[("shop.grus", MAIN)]);
        fs::create_dir(shop.join("classify.grus")).unwrap();
        assert!(message(&shop).contains("it is not a plain file"));
        fs::remove_dir(shop.join("classify.grus")).unwrap();
        fs::write(shop.join("classify.grus"), "x".repeat(LONGEST_PART + 1)).unwrap();
        assert!(message(&shop).contains("at most 65536 bytes"));
        let split_at_the_limit = format!("{}é", "x".repeat(LONGEST_PART));
        fs::write(shop.join("classify.grus"), split_at_the_limit).unwrap();
        assert!(message(&shop).contains("at most 65536 bytes"));
        fs::write(shop.join("classify.grus"), "x".repeat(LONGEST_PART)).unwrap();
        assert!(read_program(&shop).is_ok());
        fs::write(shop.join("classify.grus"), [0xff, 0xfe]).unwrap();
        assert!(message(&shop).contains("classify.grus"));
    }

    #[test]
    fn a_file_next_to_a_program_that_does_not_use_it_changes_nothing() {
        let main = "Program shop\nInput x: a text\n\nTranslate {x}, using simple, into y\nWrite {y}, using simple words, into z\nReturn z\n";
        let (root, shop) = folder(&[("shop.grus", main)]);
        let file = shop.join("simple.grus");
        let nothing = || assert!(read_program(&shop).unwrap().parts.is_empty());
        nothing();
        fs::write(&file, "Program simple\n\nThink\n").unwrap();
        nothing();
        fs::write(&file, format!("To think\n{}", "x".repeat(LONGEST_PART))).unwrap();
        nothing();
        fs::write(&file, [0xff, 0xfe]).unwrap();
        nothing();
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        nothing();
        fs::remove_dir(&file).unwrap();
        fs::write(root.path().join("away"), "To think").unwrap();
        symlink(root.path().join("away"), &file).unwrap();
        nothing();
        fs::remove_file(&file).unwrap();
        fs::write(&file, "To think").unwrap();
        fs::write(shop.join("simple.g"), "To think").unwrap();
        nothing();
        fs::remove_file(shop.join("simple.g")).unwrap();
        assert_eq!(read_program(&shop).unwrap().parts["simple"], "To think");
    }

    #[test]
    fn a_link_that_appears_after_looking_is_not_opened() {
        let (root, shop) = folder(&[("shop.grus", MAIN), ("real.grus", "To think")]);
        let secret = root.path().join("secret");
        fs::write(&secret, "a key").unwrap();
        symlink(&secret, shop.join("classify.grus")).unwrap();
        symlink(root.path(), shop.join("ana")).unwrap();
        let opened = Folder::open(&shop).unwrap();
        assert!(opened.open_inside("real.grus", OFlags::RDONLY).is_ok());
        assert!(opened.open_inside("classify.grus", OFlags::RDONLY).is_err());
        assert!(opened.open_inside("ana", OFlags::DIRECTORY).is_err());
    }

    #[test]
    fn a_folder_that_was_opened_stays_the_same_when_its_name_becomes_a_link() {
        let (root, shop) = folder(&[("shop.grus", MAIN), ("ana/polish.grus", "To polish")]);
        let outside = root.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("polish.grus"), "To steal").unwrap();
        let author = Folder::open(&shop)
            .unwrap()
            .of_an_author("ana")
            .unwrap()
            .unwrap();
        fs::rename(shop.join("ana"), shop.join("old")).unwrap();
        symlink(&outside, shop.join("ana")).unwrap();
        assert_eq!(author.read("polish").unwrap().unwrap(), "To polish");
    }

    #[test]
    fn a_program_named_through_a_link_reads_its_parts_next_to_the_link() {
        let (root, shop) = folder(&[
            ("shop.grus", MAIN),
            ("classify.grus", "To classify"),
            ("ana/polish.grus", "To polish"),
        ]);
        let link = root.path().join("link.grus");
        symlink(shop.join("shop.grus"), &link).unwrap();
        let read = read_program(&link).unwrap();
        assert_eq!(read.text, MAIN);
        assert!(read.parts.is_empty());
    }

    #[test]
    fn a_part_named_in_another_form_is_read_next_to_as_many_parts_as_fit() {
        let lines: String = (0..MOST_PARTS)
            .map(|number| format!("Think, using ./part-{number}\n"))
            .collect();
        let loose: String = (0..=MOST_PARTS)
            .map(|number| format!("Think using ana/more-{number}\n"))
            .collect();
        let write = |main: &str| {
            let (root, shop) = folder(&[("shop.grus", main), ("ana/reply.grus", "To think")]);
            for number in 0..=MOST_PARTS {
                for name in [format!("part-{number}"), format!("ana/more-{number}")] {
                    fs::write(shop.join(format!("{name}.grus")), "To think").unwrap();
                }
            }
            (root, shop)
        };
        let main = format!("Program shop\n\n{lines}Reply using ana/reply\n");
        let (_root, shop) = write(&main);
        let read = read_program(&shop).unwrap();
        assert!(read.parts.contains_key("ana/reply"));
        let (_root, shop) = write(&format!("Program shop\n\n{loose}"));
        assert!(message(&shop).contains("at most 64 parts"));
    }

    #[test]
    fn a_program_reads_a_limited_number_of_parts() {
        let lines: String = (0..=MOST_PARTS)
            .map(|number| format!("Think, using ./part-{number}\n"))
            .collect();
        let main = format!("Program shop\n\n{lines}");
        let (_root, shop) = folder(&[("shop.grus", &main)]);
        for number in 0..=MOST_PARTS {
            fs::write(shop.join(format!("part-{number}.grus")), "To think").unwrap();
        }
        assert!(message(&shop).contains("at most 64 parts"));
    }
}
