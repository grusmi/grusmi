use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use grusmi_abi::command::RUN_NODE;
use grusmi_abi::control::NoteRow;
use grusmi_abi::copies::COPY_NODE;
use grusmi_abi::flows::Taint;
use grusmi_abi::{
    Confidentiality, DriverClass, FILES_DRIVER, JobId, LogLine, MAX_PROGRAM_NOTES, NodeManifest,
    Note, Pid, TraceEvent,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

const NAMED_BY_NODE: u32 = 36;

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
    origins TEXT NOT NULL,
    nodes TEXT NOT NULL
)";

const COLUMNS: &str = "id, job, pid, text, replaces, program, owner";

pub struct Store {
    connection: Connection,
}

pub type NameNow<'n> = &'n dyn Fn(&NodeManifest) -> Option<String>;

#[derive(Default, Deserialize)]
struct Recorded {
    #[serde(default)]
    semantics: u32,
    #[serde(default)]
    nodes: Vec<NodeManifest>,
}

impl Recorded {
    fn in_log(workload: &str) -> Recorded {
        toml::from_str(workload).unwrap_or_default()
    }

    fn behind(&self, prefix: &str) -> Option<&NodeManifest> {
        behind(&self.nodes, prefix, |node| {
            if self.semantics >= NAMED_BY_NODE || node.driver == FILES_DRIVER {
                node.prefix()
            } else {
                &node.driver
            }
        })
    }
}

fn behind<'n>(
    nodes: &'n [NodeManifest],
    prefix: &str,
    prefix_of: impl Fn(&NodeManifest) -> &str,
) -> Option<&'n NodeManifest> {
    let devices = nodes
        .iter()
        .filter(|node| node.class == DriverClass::Device);
    let mut found = devices.filter(|node| prefix_of(node) == prefix);
    let node = found.next()?;
    found.next().is_none().then_some(node)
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

    pub fn apply(&self, event: &TraceEvent, nodes: &[NodeManifest]) -> Result<(), String> {
        self.save(event, |prefix| behind(nodes, prefix, NodeManifest::prefix))
    }

    fn save<'n>(
        &self,
        event: &TraceEvent,
        behind: impl Fn(&str) -> Option<&'n NodeManifest>,
    ) -> Result<(), String> {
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
        let named = origins.nodes().into_iter();
        let nodes: BTreeMap<&str, &NodeManifest> = named
            .filter_map(|prefix| Some((prefix, behind(prefix)?)))
            .collect();
        self.connection
            .execute(
                "INSERT OR IGNORE INTO notes (id, job, seq, pid, text, replaces, confidentiality, program, owner, origins, nodes) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![note, to_i64(job.0), to_i64(seq), to_i64(pid.0), text, replaces, json_text(confidentiality)?, program, owner, json_text(origins)?, json_text(&nodes)?],
            )
            .map_err(failed)?;
        Ok(())
    }

    fn recall(&self, id: &str, name_now: NameNow<'_>) -> Result<Option<Note>, String> {
        let Some(row) = self.note(id)? else {
            return Ok(None);
        };
        let (level, origins, nodes): (String, String, String) = self
            .connection
            .query_row(
                "SELECT confidentiality, origins, nodes FROM notes WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(failed)?;
        let level: Confidentiality = serde_json::from_str(&level).unwrap_or_default();
        let origins: Taint = serde_json::from_str(&origins).unwrap_or_default();
        let nodes: BTreeMap<String, NodeManifest> =
            serde_json::from_str(&nodes).unwrap_or_default();
        let origins = origins.renamed(|prefix| {
            if [COPY_NODE, RUN_NODE].contains(&prefix) {
                return Some(prefix.to_owned());
            }
            name_now(nodes.get(prefix)?)
        });
        Ok(Some(Note {
            id: row.id,
            text: row.text,
            confidentiality: level.join(origins.confidentiality()),
            origins,
            replaces: row.replaces,
        }))
    }

    pub fn live(
        &self,
        program: &str,
        owner: u32,
        name_now: NameNow<'_>,
    ) -> Result<Vec<Note>, String> {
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
            .filter_map(|id| self.recall(id, name_now).transpose())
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
        let mut recorded = Recorded::default();
        for line in text.lines() {
            match serde_json::from_str::<LogLine>(line) {
                Ok(LogLine::Header { workload, .. }) => recorded = Recorded::in_log(&workload),
                Ok(LogLine::Trace { mut event, .. }) => {
                    if let TraceEvent::NoteSaved { job, owner, .. } = &mut event {
                        *owner = owner.or_else(|| owner_of(*job));
                    }
                    store.save(&event, |prefix| recorded.behind(prefix))?;
                }
                _ => {}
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
