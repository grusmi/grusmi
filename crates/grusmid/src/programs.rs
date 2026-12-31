use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use grusmi_abi::control::{Access, Client, Installed, Permit, ProgramRow, ProgramState};
use grusmi_abi::destinations::{WrittenDestination, written_destinations};
use grusmi_abi::exe::Scope;
use grusmi_abi::flows::{OpFacts, refusal};
use grusmi_abi::{Executable, SYS_ACQUIRE, is_syscall, join_with};
use grusmi_lang::{Compiler, Phrases};
use grusmi_runtime::write_durably as write;

const EXECUTABLE_SUFFIX: &str = ".json";
const ALLOW_SUFFIX: &str = ".allow.json";
const PENDING_DIR: &str = "pending";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProgramError {
    Invalid(String),
    NoNode(String),
    NotFound(String),
}

impl fmt::Display for ProgramError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProgramError::Invalid(message)
            | ProgramError::NoNode(message)
            | ProgramError::NotFound(message) => formatter.write_str(message),
        }
    }
}

impl From<String> for ProgramError {
    fn from(message: String) -> ProgramError {
        ProgramError::Invalid(message)
    }
}

struct Entry {
    executable: Executable,
    permits: Vec<Permit>,
}

impl Entry {
    fn clients(&self, access: Access) -> Vec<Client> {
        self.permits
            .iter()
            .filter(|permit| permit.access == access)
            .map(|permit| permit.client.clone())
            .collect()
    }
}

struct Stale {
    problem: String,
    permits: Vec<Permit>,
}

pub struct ProgramStore {
    dir: PathBuf,
    entries: BTreeMap<String, Entry>,
    pending: BTreeMap<String, Executable>,
    stale: BTreeMap<String, Stale>,
}

fn executables(dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let listing =
        fs::read_dir(dir).map_err(|error| format!("cannot read `{}`: {error}", dir.display()))?;
    let mut found = Vec::new();
    for item in listing {
        let path = item
            .map_err(|error| format!("cannot read `{}`: {error}", dir.display()))?
            .path();
        let Some(file) = path.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        if !path.is_file() || !file.ends_with(EXECUTABLE_SUFFIX) || file.ends_with(ALLOW_SUFFIX) {
            continue;
        }
        found.push((file.trim_end_matches(EXECUTABLE_SUFFIX).to_owned(), path));
    }
    Ok(found)
}

fn read_text(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|error| format!("cannot read `{}`: {error}", path.display()))
}

impl ProgramStore {
    pub fn open(dir: &Path) -> Result<ProgramStore, String> {
        let pending_dir = dir.join(PENDING_DIR);
        fs::create_dir_all(&pending_dir)
            .map_err(|error| format!("cannot create `{}`: {error}", pending_dir.display()))?;
        let mut entries = BTreeMap::new();
        let mut stale = BTreeMap::new();
        for (name, path) in executables(dir)? {
            let executable = match Executable::from_json(&read_text(&path)?) {
                Ok(executable) => executable,
                Err(problem) => {
                    let permits = read_permits(&allow_path(dir, &name))?;
                    stale.insert(name, Stale { problem, permits });
                    continue;
                }
            };
            let permits = read_permits(&allow_path(dir, &executable.name))?;
            entries.insert(
                executable.name.clone(),
                Entry {
                    executable,
                    permits,
                },
            );
        }
        let mut pending = BTreeMap::new();
        for (name, path) in executables(&pending_dir)? {
            match Executable::from_json(&read_text(&path)?) {
                Ok(executable) if executable.name == name => {
                    pending.insert(name, executable);
                }
                _ => remove(&path)?,
            }
        }
        Ok(ProgramStore {
            dir: dir.to_path_buf(),
            entries,
            pending,
            stale,
        })
    }

    pub fn build(
        compiler: Compiler,
        source: &str,
        phrases: &Phrases,
        file_op: impl Fn(&str) -> bool,
        lock_class: impl Fn(&str) -> bool,
    ) -> Result<Executable, ProgramError> {
        let executable =
            compiler(source, phrases).map_err(|error| ProgramError::Invalid(error.to_string()))?;
        ProgramStore::check(&executable, |op| phrases.facts(op), file_op, lock_class)?;
        Ok(executable)
    }

    pub fn check(
        executable: &Executable,
        facts: impl Fn(&str) -> Option<OpFacts>,
        file_op: impl Fn(&str) -> bool,
        lock_class: impl Fn(&str) -> bool,
    ) -> Result<(), ProgramError> {
        if let Some(capability) = executable.can.iter().find(|capability| {
            matches!(capability.scope, Some(Scope::Path(_)))
                && capability.copy().is_none()
                && !file_op(&capability.op)
        }) {
            return Err(ProgramError::NoNode(format!(
                "`{capability}` needs a file node that provides `{}`",
                capability.op
            )));
        }
        if let Some(class) = executable
            .can
            .iter()
            .find_map(|capability| match &capability.scope {
                Some(Scope::Resource(class)) if !lock_class(class) => Some(class),
                _ => None,
            })
        {
            return Err(ProgramError::Invalid(format!(
                "`{SYS_ACQUIRE} on {class}` needs a lock in [resources.{class}]"
            )));
        }
        let unoffered = ProgramStore::unoffered(executable, |op| facts(op).is_some());
        let facts = |op: &str| facts(op).or_else(|| Some(OpFacts::unknown()));
        let Some(mut problem) = refusal(executable, &facts) else {
            return Ok(());
        };
        if !unoffered.is_empty() {
            problem.push_str(&format!(
                "\nno active node offers {}: until one does, it counts as able to send data out",
                join_with(&unoffered, "and")
            ));
        }
        Err(ProgramError::Invalid(problem))
    }

    pub fn unoffered(executable: &Executable, offered: impl Fn(&str) -> bool) -> Vec<String> {
        let missing: BTreeSet<&str> = executable
            .can
            .iter()
            .map(|capability| capability.op.as_str())
            .filter(|op| !is_syscall(op) && !offered(op))
            .collect();
        missing.into_iter().map(str::to_owned).collect()
    }

    pub fn check_commits(
        executable: &Executable,
        refusal: impl Fn(&str) -> Option<String>,
    ) -> Result<(), ProgramError> {
        let refused = executable
            .can
            .iter()
            .zip(executable.permissions())
            .find_map(|(capability, permission)| {
                let refused = refusal(&capability.op)?;
                Some(match permission.lines.first() {
                    Some(line) => format!("{}: {refused}", executable.label(*line)),
                    None => refused,
                })
            });
        refused.map_or(Ok(()), |problem| Err(ProgramError::Invalid(problem)))
    }

    pub fn check_destinations(
        executable: &Executable,
        facts: impl Fn(&str) -> Option<OpFacts>,
        refusal: impl Fn(&WrittenDestination) -> Option<String>,
    ) -> Result<(), ProgramError> {
        let refused = written_destinations(executable, &facts)
            .iter()
            .find_map(|written| {
                let refused = refusal(written)?;
                Some(format!("{}: {refused}", executable.label(written.line)))
            });
        refused.map_or(Ok(()), |problem| Err(ProgramError::Invalid(problem)))
    }

    pub fn preview(&self, executable: &Executable) -> Installed {
        let digest = executable.digest();
        let approved = self.get(&executable.name);
        let installed = approved.is_some_and(|approved| approved.digest() == digest);
        let (state, previous_can, pending_digest) = if installed {
            let pending = self.staged_digest(&executable.name);
            (ProgramState::Approved, None, pending)
        } else {
            let previous = approved.map(Executable::can_text);
            (ProgramState::Pending, previous, None)
        };
        Installed {
            name: executable.name.clone(),
            digest,
            can: executable.can_text(),
            permissions: executable.permissions(),
            state,
            request: None,
            previous_can,
            pending_digest,
            unoffered: Vec::new(),
            review: None,
            previous_review: None,
            pauses: Vec::new(),
        }
    }

    pub fn stage(&mut self, executable: Executable) -> Result<Installed, String> {
        let installed = self.preview(&executable);
        if installed.state == ProgramState::Pending {
            let path = pending_path(&self.dir, &executable.name);
            write(&path, &encode(&executable)?)?;
            self.pending.insert(executable.name.clone(), executable);
        }
        Ok(installed)
    }

    pub fn names(&self) -> Vec<String> {
        let names: BTreeSet<&String> = self.entries.keys().chain(self.pending.keys()).collect();
        names.into_iter().cloned().collect()
    }

    pub fn staged(&self, name: &str) -> Option<&Executable> {
        self.pending.get(name)
    }

    pub fn staged_digest(&self, name: &str) -> Option<String> {
        self.pending.get(name).map(Executable::digest)
    }

    pub fn approved_digest(&self, name: &str) -> Option<String> {
        self.get(name).map(Executable::digest)
    }

    pub fn activate(&mut self, name: &str, digest: &str) -> Result<Installed, String> {
        let executable = self
            .pending
            .get(name)
            .filter(|executable| executable.digest() == digest)
            .cloned()
            .ok_or_else(|| format!("program `{name}` has no staged version at this digest"))?;
        let allow = allow_path(&self.dir, name);
        if !self.entries.contains_key(name) && !self.stale.contains_key(name) {
            remove(&allow)?;
        }
        let mut permits = read_permits(&allow)?;
        if self.approved_digest(name).as_deref() != Some(digest) && !permits.is_empty() {
            for permit in &mut permits {
                permit.access = Access::Describe;
            }
            write(&allow, &encode(&permits)?)?;
        }
        write(&executable_path(&self.dir, name), &encode(&executable)?)?;
        remove(&pending_path(&self.dir, name))?;
        self.pending.remove(name);
        self.stale.remove(name);
        let installed = Installed {
            name: name.to_owned(),
            digest: digest.to_owned(),
            can: executable.can_text(),
            permissions: executable.permissions(),
            state: ProgramState::Approved,
            request: None,
            previous_can: None,
            pending_digest: None,
            unoffered: Vec::new(),
            review: None,
            previous_review: None,
            pauses: Vec::new(),
        };
        self.entries.insert(
            name.to_owned(),
            Entry {
                executable,
                permits,
            },
        );
        Ok(installed)
    }

    pub fn discard(&mut self, name: &str) -> Result<(), String> {
        remove(&pending_path(&self.dir, name))?;
        self.pending.remove(name);
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> Result<(), ProgramError> {
        let known = self.entries.contains_key(name)
            || self.pending.contains_key(name)
            || self.stale.contains_key(name);
        if !known {
            return Err(ProgramError::NotFound(format!(
                "program `{name}` is not installed"
            )));
        }
        remove(&allow_path(&self.dir, name))?;
        if let Some(entry) = self.entries.get_mut(name) {
            entry.permits.clear();
        }
        remove(&executable_path(&self.dir, name))?;
        self.discard(name)?;
        self.entries.remove(name);
        self.stale.remove(name);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<&Executable> {
        self.entries.get(name).map(|entry| &entry.executable)
    }

    pub fn problem(&self, name: &str) -> Option<&str> {
        self.stale.get(name).map(|stale| stale.problem.as_str())
    }

    pub fn problems(&self) -> impl Iterator<Item = &str> {
        self.stale.values().map(|stale| stale.problem.as_str())
    }

    pub fn allow(
        &mut self,
        program: &str,
        client: Client,
        access: Access,
    ) -> Result<(), ProgramError> {
        let entry = self.entries.get_mut(program).ok_or_else(|| {
            ProgramError::NotFound(format!("program `{program}` is not installed"))
        })?;
        let mut permits = entry.permits.clone();
        match permits.iter_mut().find(|permit| permit.client == client) {
            Some(permit) => permit.access = access,
            None => permits.push(Permit { client, access }),
        }
        write(&allow_path(&self.dir, program), &encode(&permits)?)?;
        entry.permits = permits;
        Ok(())
    }

    pub fn permits(&self, program: &str, client: &Client, access: Access) -> bool {
        let current = self.entries.get(program).map(|entry| &entry.permits);
        let permits = current.or_else(|| self.stale.get(program).map(|stale| &stale.permits));
        permits.is_some_and(|permits| {
            permits
                .iter()
                .any(|permit| permit.client.covers(client) && permit.access >= access)
        })
    }

    pub fn has_permit(&self, client: &Client) -> bool {
        self.entries
            .values()
            .flat_map(|entry| &entry.permits)
            .any(|permit| permit.client.covers(client))
    }

    pub fn rows(&self) -> Vec<ProgramRow> {
        let names: BTreeSet<&String> = self
            .entries
            .keys()
            .chain(self.pending.keys())
            .chain(self.stale.keys())
            .collect();
        let mut rows = Vec::new();
        for name in names {
            if let Some(problem) = self.problem(name) {
                rows.push(ProgramRow {
                    name: name.clone(),
                    goal: None,
                    inputs: Vec::new(),
                    digest: String::new(),
                    can: Vec::new(),
                    permissions: Vec::new(),
                    allowed: Vec::new(),
                    readers: Vec::new(),
                    state: ProgramState::Stale,
                    problem: Some(problem.to_owned()),
                    review: None,
                    pauses: Vec::new(),
                });
            }
            if let Some(entry) = self.entries.get(name) {
                rows.push(ProgramRow {
                    name: name.clone(),
                    goal: entry.executable.goal.clone(),
                    inputs: entry.executable.inputs.clone(),
                    digest: entry.executable.digest(),
                    can: entry.executable.can_text(),
                    permissions: entry.executable.permissions(),
                    allowed: entry.clients(Access::Launch),
                    readers: entry.clients(Access::Describe),
                    state: ProgramState::Approved,
                    problem: None,
                    review: None,
                    pauses: Vec::new(),
                });
            }
            if let Some(executable) = self.pending.get(name) {
                rows.push(ProgramRow {
                    name: name.clone(),
                    goal: executable.goal.clone(),
                    inputs: executable.inputs.clone(),
                    digest: executable.digest(),
                    can: executable.can_text(),
                    permissions: executable.permissions(),
                    allowed: Vec::new(),
                    readers: Vec::new(),
                    state: ProgramState::Pending,
                    problem: None,
                    review: None,
                    pauses: Vec::new(),
                });
            }
        }
        rows
    }
}

fn executable_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}{EXECUTABLE_SUFFIX}"))
}

fn pending_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(PENDING_DIR)
        .join(format!("{name}{EXECUTABLE_SUFFIX}"))
}

fn allow_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}{ALLOW_SUFFIX}"))
}

fn encode<T: serde::Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(|error| error.to_string())
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let text = read_text(path)?;
    serde_json::from_str(&text).map_err(|error| format!("`{}`: {error}", path.display()))
}

fn read_permits(path: &Path) -> Result<Vec<Permit>, String> {
    if path.exists() {
        read(path)
    } else {
        Ok(Vec::new())
    }
}

fn remove(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("cannot remove `{}`: {error}", path.display()))
        }
        _ => Ok(()),
    }
}
