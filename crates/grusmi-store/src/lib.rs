use std::fs;
use std::path::{Path, PathBuf};

use grusmi_abi::control::NoteRow;
use grusmi_abi::{JobId, LogLine, MAX_PROGRAM_NOTES, Note, Pid, TraceEvent};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS notes (
    id TEXT PRIMARY KEY,
    job INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    pid INTEGER NOT NULL,
    program TEXT NOT NULL,
    owner INTEGER,
    text TEXT NOT NULL,
    replaces TEXT,
    confidentiality TEXT NOT NULL,
    origins TEXT NOT NULL
)";

const COLUMNS: &str = "id, job, pid, text, replaces, program, owner";

pub struct Store {
    connection: Connection,
}

fn failed(error: rusqlite::Error) -> String {
    format!("notes index: {error}")
}

fn to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn json_text(value: &impl Serialize) -> Result<String, String> {
    serde_json::to_string(value).map_err(|error| format!("notes index: {error}"))
}

fn note_row(row: &Row<'_>) -> rusqlite::Result<NoteRow> {
    Ok(NoteRow {
        id: row.get(0)?,
        job: JobId(row.get::<_, i64>(1)?.unsigned_abs()),
        pid: Pid(row.get::<_, i64>(2)?.unsigned_abs()),
        text: row.get(3)?,
        program: row.get(5)?,
        owner: row.get(6)?,
        replaces: row.get(4)?,
    })
}

impl Store {
    pub fn open(path: &Path) -> Result<Store, String> {
        let connection = Connection::open(path).map_err(failed)?;
        connection.execute_batch(SCHEMA).map_err(failed)?;
        Ok(Store { connection })
    }

    fn reset(&self) -> Result<(), String> {
        self.connection
            .execute_batch(&format!("DROP TABLE IF EXISTS notes; {SCHEMA}"))
            .map_err(failed)
    }

    pub fn apply(&self, event: &TraceEvent) -> Result<(), String> {
        let TraceEvent::NoteSaved {
            job,
            pid,
            program,
            owner,
            note,
            text,
            confidentiality,
            origins,
            replaces,
        } = event
        else {
            return Ok(());
        };
        let seq: u64 = note
            .rsplit('-')
            .next()
            .and_then(|seq| seq.parse().ok())
            .unwrap_or(0);
        self.connection
            .execute(
                "INSERT OR IGNORE INTO notes (id, job, seq, pid, text, replaces, confidentiality, program, owner, origins) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![note, to_i64(job.0), to_i64(seq), to_i64(pid.0), text, replaces, json_text(confidentiality)?, program, owner, json_text(origins)?],
            )
            .map_err(failed)?;
        Ok(())
    }

    fn recall(&self, id: &str) -> Result<Option<Note>, String> {
        let Some(row) = self.note(id)? else {
            return Ok(None);
        };
        let (level, origins): (String, String) = self
            .connection
            .query_row(
                "SELECT confidentiality, origins FROM notes WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(failed)?;
        Ok(Some(Note {
            id: row.id,
            text: row.text,
            confidentiality: serde_json::from_str(&level).unwrap_or_default(),
            origins: serde_json::from_str(&origins).unwrap_or_default(),
            replaces: row.replaces,
        }))
    }

    pub fn live(&self, program: &str, owner: u32) -> Result<Vec<Note>, String> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT id FROM notes WHERE program = ?1 AND owner = ?2 AND id NOT IN (SELECT replaces FROM notes WHERE program = ?1 AND owner = ?2 AND replaces IS NOT NULL) ORDER BY job DESC, seq DESC LIMIT ?3",
            )
            .map_err(failed)?;
        let limit = to_i64(MAX_PROGRAM_NOTES as u64);
        let ids = statement
            .query_map(params![program, owner, limit], |row| {
                row.get::<_, String>(0)
            })
            .and_then(Iterator::collect::<Result<Vec<_>, _>>)
            .map_err(failed)?;
        ids.iter()
            .rev()
            .filter_map(|id| self.recall(id).transpose())
            .collect()
    }

    pub fn ownerless(&self) -> Result<usize, String> {
        self.connection
            .query_row(
                "SELECT COUNT(*) FROM notes WHERE owner IS NULL",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| usize::try_from(count).unwrap_or(0))
            .map_err(failed)
    }

    pub fn note(&self, id: &str) -> Result<Option<NoteRow>, String> {
        self.connection
            .query_row(
                &format!("SELECT {COLUMNS} FROM notes WHERE id = ?1"),
                params![id],
                note_row,
            )
            .optional()
            .map_err(failed)
    }

    pub fn notes(&self) -> Result<Vec<NoteRow>, String> {
        let mut statement = self
            .connection
            .prepare(&format!("SELECT {COLUMNS} FROM notes ORDER BY job, seq"))
            .map_err(failed)?;
        let rows = statement.query_map([], note_row).map_err(failed)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(failed)
    }
}

fn archive_order(name: &str) -> Option<(u64, u64)> {
    let name = name.strip_prefix("wal-")?.strip_suffix(".jsonl")?;
    let (epoch, copy) = name.split_once('-').unwrap_or((name, "0"));
    Some((epoch.parse().ok()?, copy.parse().ok()?))
}

pub fn wal_files(state_dir: &Path) -> Vec<PathBuf> {
    let mut archived: Vec<((u64, u64), PathBuf)> = fs::read_dir(state_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let order = archive_order(entry.file_name().to_str()?)?;
            Some((order, entry.path()))
        })
        .collect();
    archived.sort();
    let mut files: Vec<PathBuf> = archived.into_iter().map(|(_, path)| path).collect();
    let current = state_dir.join("wal.jsonl");
    if current.exists() {
        files.push(current);
    }
    files
}

fn rebuild(
    store: &Store,
    files: &[PathBuf],
    owner_of: &dyn Fn(JobId) -> Option<u32>,
) -> Result<(), String> {
    for file in files {
        let text = fs::read_to_string(file)
            .map_err(|error| format!("cannot read `{}`: {error}", file.display()))?;
        for line in text.lines() {
            if let Ok(LogLine::Trace { mut event, .. }) = serde_json::from_str::<LogLine>(line) {
                if let TraceEvent::NoteSaved { job, owner, .. } = &mut event {
                    *owner = owner.or_else(|| owner_of(*job));
                }
                store.apply(&event)?;
            }
        }
    }
    Ok(())
}

pub fn open_or_rebuild(
    path: &Path,
    state_dir: &Path,
    owner_of: &dyn Fn(JobId) -> Option<u32>,
) -> Result<(Store, Option<String>), String> {
    let existed = path.exists();
    let opened = if existed {
        Store::open(path).ok()
    } else {
        None
    };
    let damaged = existed && opened.is_none();
    let store = match opened {
        Some(store) => store,
        None => {
            if damaged {
                fs::remove_file(path)
                    .map_err(|error| format!("cannot remove `{}`: {error}", path.display()))?;
            }
            Store::open(path)?
        }
    };
    store.reset()?;
    let files = wal_files(state_dir);
    rebuild(&store, &files, owner_of)?;
    let recovered = !existed && !store.notes()?.is_empty();
    let warning = (damaged || recovered)
        .then(|| format!("the notes index was rebuilt from {} logs", files.len()));
    Ok((store, warning))
}
