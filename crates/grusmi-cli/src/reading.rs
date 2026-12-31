use std::fs::File;
use std::io::{Error, ErrorKind, Read};
use std::path::Path;

use grusmi_lang::LONGEST_SOURCE;

use crate::error::Failure;
use crate::live::shown;

const MEBIBYTE: usize = 1024 * 1024;
const LONGEST_DATA: usize = 64 * MEBIBYTE;

fn unreadable(path: &Path, problem: impl std::fmt::Display) -> Failure {
    Failure::usage(format!("{}: {problem}", shown(path)))
}

pub(crate) fn read_start(reader: impl Read, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut start = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut start)?;
    Ok(start)
}

fn read_text(reader: impl Read, limit: usize) -> std::io::Result<String> {
    let start = read_start(reader, limit)?;
    if start.len() > limit {
        let problem = format!("it has more than {} MiB", limit / MEBIBYTE);
        return Err(Error::new(ErrorKind::FileTooLarge, problem));
    }
    String::from_utf8(start).map_err(|error| Error::new(ErrorKind::InvalidData, error))
}

fn read_file(path: &Path, limit: usize) -> Result<String, Failure> {
    let read = File::open(path).and_then(|file| read_text(file, limit));
    read.map_err(|error| unreadable(path, error))
}

pub(crate) fn read_source(path: &Path) -> Result<String, Failure> {
    read_file(path, LONGEST_SOURCE)
}

pub(crate) fn read_data(path: &Path) -> Result<String, Failure> {
    read_file(path, LONGEST_DATA)
}

pub(crate) fn read_input(input: impl Read) -> std::io::Result<String> {
    read_text(input, LONGEST_DATA)
}

#[cfg(test)]
mod tests {
    use std::io::repeat;

    use super::*;
    use tempfile::TempDir;

    struct Counted<'c>(&'c mut usize);

    impl Read for Counted<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            assert!(*self.0 < 100 * MEBIBYTE, "it never stops reading");
            *self.0 += buffer.len();
            repeat(b'x').read(buffer)
        }
    }

    #[test]
    fn a_text_without_an_end_is_not_read_past_its_limit() {
        let mut read = 0;
        assert!(read_text(Counted(&mut read), 1000).is_err());
        assert_eq!(read, 1001);
        assert!(read_input(repeat(b'x')).is_err());
    }

    #[test]
    fn a_text_as_long_as_its_limit_is_read_whole() {
        assert_eq!(read_text(repeat(b'x').take(9), 9).unwrap(), "xxxxxxxxx");
        assert!(read_text(repeat(b'x').take(10), 9).is_err());
    }

    #[test]
    fn every_file_that_the_user_names_has_a_limit() {
        let root = TempDir::new().unwrap();
        let path = root.path().join("huge.grus");
        let file = File::create(&path).unwrap();
        file.set_len(LONGEST_SOURCE as u64 + 1).unwrap();
        let message = |read: Result<String, Failure>| read.unwrap_err().message;
        assert!(message(read_source(&path)).contains("huge.grus: it has more than 1 MiB"));
        assert!(read_data(&path).is_ok());
        file.set_len(LONGEST_DATA as u64 + 1).unwrap();
        assert!(message(read_data(&path)).contains("huge.grus: it has more than 64 MiB"));
    }
}
