use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use grusmi_abi::{LogLine, from_jsonl};

pub struct Wal {
    file: File,
    path: PathBuf,
}

const LOCK_ATTEMPTS: u32 = 50;
const LOCK_PAUSE: Duration = Duration::from_millis(20);

fn lock(file: &File, path: &Path) -> Result<(), String> {
    for _ in 1..LOCK_ATTEMPTS {
        match file.try_lock() {
            Err(TryLockError::WouldBlock) => thread::sleep(LOCK_PAUSE),
            _ => break,
        }
    }
    file.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => format!("`{}` is in use by another grusmid", path.display()),
        TryLockError::Error(error) => format!("cannot lock `{}`: {error}", path.display()),
    })
}

impl Wal {
    pub fn create(path: &Path, header: &LogLine) -> Result<Wal, String> {
        let file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .append(true)
            .mode(0o600)
            .open(path)
            .map_err(|error| format!("cannot create `{}`: {error}", path.display()))?;
        lock(&file, path)?;
        let mut wal = Wal {
            file,
            path: path.to_path_buf(),
        };
        wal.append(header, true)?;
        Ok(wal)
    }

    pub fn open(path: &Path) -> Result<(Wal, Vec<LogLine>), String> {
        Wal::read(path)?.parse()
    }

    pub fn read(path: &Path) -> Result<OpenWal, String> {
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .open(path)
            .map_err(|error| format!("cannot open `{}`: {error}", path.display()))?;
        lock(&file, path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|error| format!("cannot read `{}`: {error}", path.display()))?;
        let complete = bytes
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |end| end + 1);
        if complete < bytes.len() {
            file.set_len(complete as u64)
                .and_then(|()| file.sync_data())
                .map_err(|error| format!("cannot truncate `{}`: {error}", path.display()))?;
        }
        bytes.truncate(complete);
        let text = String::from_utf8(bytes)
            .map_err(|error| format!("cannot read `{}`: {error}", path.display()))?;
        Ok(OpenWal {
            wal: Wal {
                file,
                path: path.to_path_buf(),
            },
            text,
        })
    }

    pub fn append(&mut self, line: &LogLine, durable: bool) -> Result<(), String> {
        let mut text = serde_json::to_string(line).map_err(|error| error.to_string())?;
        text.push('\n');
        self.file
            .write_all(text.as_bytes())
            .map_err(|error| format!("cannot write `{}`: {error}", self.path.display()))?;
        if durable {
            self.file
                .sync_data()
                .map_err(|error| format!("cannot sync `{}`: {error}", self.path.display()))?;
        }
        Ok(())
    }
}

pub struct OpenWal {
    wal: Wal,
    text: String,
}

impl OpenWal {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn parse(self) -> Result<(Wal, Vec<LogLine>), String> {
        let lines = from_jsonl(&self.text)
            .map_err(|error| format!("{}: {error}", self.wal.path.display()))?;
        Ok((self.wal, lines))
    }
}

pub struct Journal {
    lines: Vec<LogLine>,
    wal: Option<Wal>,
}

impl Journal {
    pub fn memory(header: LogLine) -> Journal {
        Journal {
            lines: vec![header],
            wal: None,
        }
    }

    pub fn durable(wal: Wal, lines: Vec<LogLine>) -> Journal {
        Journal {
            lines,
            wal: Some(wal),
        }
    }

    pub fn append(&mut self, line: LogLine, durable: bool) -> Result<(), String> {
        if let Some(wal) = &mut self.wal {
            wal.append(&line, durable)?;
        }
        self.lines.push(line);
        Ok(())
    }

    pub fn release(&mut self) {
        self.wal = None;
    }

    pub fn lines(&self) -> &[LogLine] {
        &self.lines
    }

    pub fn into_lines(self) -> Vec<LogLine> {
        self.lines
    }
}
