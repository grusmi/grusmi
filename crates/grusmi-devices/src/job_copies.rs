use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, DirBuilder, File};
use std::io::ErrorKind;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use grusmi_abi::JobId;
use tokio::sync::{
    OwnedRwLockReadGuard, OwnedRwLockWriteGuard, OwnedSemaphorePermit, RwLock, Semaphore,
};
use tokio::time::timeout;

use crate::chores::Chores;
use crate::compare::compare_folders;
use crate::copies::{
    CopyError, CopyLimits, CopyState, copy_folder, copy_state, open_folder, remove_copy,
};
use crate::ended::Ended;
use crate::workplace::{Found, Staging, find};

const PRIVATE: u32 = 0o700;
const ENDED: &str = "the job ended";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Origin {
    node: String,
    root: PathBuf,
    folder: String,
}

impl Origin {
    pub(crate) fn new(node: &str, root: &Path, folder: &str) -> Origin {
        Origin {
            node: node.to_owned(),
            root: root.to_path_buf(),
            folder: folder.to_owned(),
        }
    }

    fn encoded(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(&(&self.node, &self.root, &self.folder))
            .map_err(|error| error.to_string())
    }

    fn decoded(bytes: &[u8]) -> Result<Origin, String> {
        let (node, root, folder) =
            serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        Ok(Origin { node, root, folder })
    }

    pub(crate) fn open(&self) -> Result<OwnedFd, String> {
        let gone = |problem: String| format!("the original {self} cannot be opened: {problem}");
        let root = File::open(&self.root).map_err(|error| gone(error.to_string()))?;
        match find(&OwnedFd::from(root), &format!("{}/", self.folder)).map_err(gone)? {
            Some(Found::Folder(folder)) => Ok(folder),
            _ => Err(gone("it is not there".to_owned())),
        }
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let folder = if self.folder.is_empty() {
            "."
        } else {
            &self.folder
        };
        write!(formatter, "`{folder}/` of `{}`", self.node)
    }
}

#[derive(Default)]
struct Jobs {
    working: BTreeMap<JobId, usize>,
    ended: Ended,
    turns: BTreeMap<(JobId, String), Arc<RwLock<()>>>,
}

pub(crate) enum Turn {
    Using { _guard: OwnedRwLockReadGuard<()> },
    Changing { _guard: OwnedRwLockWriteGuard<()> },
}

pub struct Copies {
    root: PathBuf,
    limits: CopyLimits,
    jobs: Mutex<Jobs>,
    left: Condvar,
    chores: Chores,
    staging: Arc<Staging>,
    comparing: Arc<Semaphore>,
}

impl Copies {
    pub fn new(root: &Path, limits: CopyLimits) -> Copies {
        let chores = Chores::default();
        Copies {
            root: root.to_path_buf(),
            limits,
            jobs: Mutex::default(),
            left: Condvar::new(),
            staging: Arc::new(Staging::new(root, chores.clone())),
            chores,
            comparing: Arc::new(Semaphore::new(1)),
        }
    }

    fn jobs(&self) -> MutexGuard<'_, Jobs> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn end(&self, job: JobId) -> bool {
        let mut jobs = self.jobs();
        jobs.ended.add(job);
        jobs.turns.retain(|(owner, _), _| *owner != job);
        jobs.working.contains_key(&job) || self.folder(job).exists()
    }

    fn folder(&self, job: JobId) -> PathBuf {
        self.root.join(job.0.to_string())
    }

    pub fn remove(&self, job: JobId) -> Result<(), String> {
        self.end(job);
        let mut jobs = self.jobs();
        while jobs.working.contains_key(&job) {
            jobs = self.left.wait(jobs).unwrap_or_else(PoisonError::into_inner);
        }
        drop(jobs);
        self.discard(&job.0.to_string())
    }

    pub fn remove_later(self: &Arc<Self>, job: JobId, tell: impl FnOnce(String) + Send + 'static) {
        let copies = Arc::clone(self);
        self.chores.start(move || {
            if let Err(problem) = copies.remove(job) {
                tell(problem);
            }
        });
    }

    pub async fn settled(&self, limit: Duration) -> bool {
        timeout(limit, self.chores.done()).await.is_ok()
    }

    fn discard(&self, name: &str) -> Result<(), String> {
        match File::open(&self.root) {
            Ok(root) => remove_copy(root, name).map_err(|error| error.to_string()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("cannot open `{}`: {error}", self.root.display())),
        }
    }

    pub fn abandoned(&self, live: &BTreeSet<JobId>) -> Vec<String> {
        let entries = fs::read_dir(&self.root).into_iter().flatten().flatten();
        entries
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name != self.staging.session())
            .filter(|name| !name.parse().is_ok_and(|job| live.contains(&JobId(job))))
            .collect()
    }

    pub fn remove_abandoned(&self, names: &[String]) -> Result<(), String> {
        let mut problem = Ok(());
        for name in names {
            let set_aside = name.strip_prefix('.');
            let whole = set_aside.and_then(|name| name.strip_suffix(".unfinished"));
            problem = problem.and(self.discard(whole.unwrap_or(name)));
        }
        problem
    }
}

pub(crate) struct Working {
    copies: Arc<Copies>,
    job: JobId,
}

impl Drop for Working {
    fn drop(&mut self) {
        let mut jobs = self.copies.jobs();
        if let Some(count) = jobs.working.get_mut(&self.job) {
            *count -= 1;
            if *count == 0 {
                jobs.working.remove(&self.job);
            }
        }
        self.copies.left.notify_all();
    }
}

#[derive(Clone)]
pub(crate) struct JobCopies {
    copies: Arc<Copies>,
    job: JobId,
}

impl JobCopies {
    pub(crate) fn new(copies: Arc<Copies>, job: JobId) -> JobCopies {
        JobCopies { copies, job }
    }

    pub(crate) fn folder(&self) -> PathBuf {
        self.copies.folder(self.job)
    }

    pub(crate) fn limits(&self) -> CopyLimits {
        self.copies.limits
    }

    pub(crate) fn staging(&self) -> &Arc<Staging> {
        &self.copies.staging
    }

    fn turns(&self, name: &str) -> Arc<RwLock<()>> {
        let mut jobs = self.copies.jobs();
        if jobs.ended.holds(self.job) {
            return Arc::default();
        }
        let turns = jobs.turns.entry((self.job, name.to_owned())).or_default();
        Arc::clone(turns)
    }

    pub(crate) async fn turn_to_use(&self, name: &str) -> Turn {
        let turns = self.turns(name);
        Turn::Using {
            _guard: turns.read_owned().await,
        }
    }

    pub(crate) async fn turn_to_change(&self, name: &str) -> Turn {
        let turns = self.turns(name);
        Turn::Changing {
            _guard: turns.write_owned().await,
        }
    }

    pub(crate) async fn turn_to_compare(&self) -> Result<OwnedSemaphorePermit, String> {
        let comparing = Arc::clone(&self.copies.comparing);
        let turn = comparing.acquire_owned().await;
        turn.map_err(|error| error.to_string())
    }

    pub(crate) fn work(&self) -> Result<Working, String> {
        let mut jobs = self.copies.jobs();
        if jobs.ended.holds(self.job) {
            return Err(ENDED.to_owned());
        }
        *jobs.working.entry(self.job).or_default() += 1;
        Ok(Working {
            copies: Arc::clone(&self.copies),
            job: self.job,
        })
    }

    pub(crate) fn make(&self, name: &str, from: impl AsFd, origin: &Origin) -> Result<(), String> {
        let _working = self.work()?;
        let told = |error: CopyError| error.to_string();
        let folder = self.folder();
        DirBuilder::new()
            .recursive(true)
            .mode(PRIVATE)
            .create(&folder)
            .map_err(|error| format!("cannot create `{}`: {error}", folder.display()))?;
        let copies = File::open(&folder)
            .map_err(|error| format!("cannot open `{}`: {error}", folder.display()))?;
        remove_copy(&copies, name).map_err(told)?;
        let note = folder.join(origin_file(name));
        let written = origin
            .encoded()
            .and_then(|bytes| fs::write(&note, bytes).map_err(|error| error.to_string()))
            .map_err(|error| format!("cannot write where `{name}` comes from: {error}"))
            .and_then(|()| copy_folder(from, &copies, name, self.copies.limits).map_err(told));
        if written.is_err() {
            let _ = fs::remove_file(&note);
        }
        written.map(drop)
    }

    pub(crate) fn compare(
        &self,
        name: &str,
        original: impl AsFd,
        origin: &Origin,
    ) -> Result<String, String> {
        let _working = self.work()?;
        let (copy, known) = self.finished(name)?;
        if known != *origin {
            return Err(format!("`{name}` is a copy of {known}, not of {origin}"));
        }
        compare_folders(original, copy, self.copies.limits.max_files)
            .map_err(|error| error.to_string())
    }

    pub(crate) fn finished(&self, name: &str) -> Result<(OwnedFd, Origin), String> {
        let folder = self.folder();
        let copies = match File::open(&folder) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Err(no_copy(name)),
            opened => {
                opened.map_err(|error| format!("cannot open `{}`: {error}", folder.display()))?
            }
        };
        if copy_state(&copies, name).map_err(|error| error.to_string())? != CopyState::Finished {
            return Err(no_copy(name));
        }
        let copy = open_folder(&copies, name)
            .map_err(|error| format!("cannot open the copy `{name}`: {error}"))?;
        let origin = fs::read(folder.join(origin_file(name)))
            .map_err(|error| error.to_string())
            .and_then(|bytes| Origin::decoded(&bytes))
            .map_err(|error| format!("cannot tell where `{name}` comes from: {error}"))?;
        Ok((copy, origin))
    }
}

pub(crate) fn no_copy(name: &str) -> String {
    format!("the job has no copy called `{name}`")
}

fn origin_file(name: &str) -> String {
    format!(".{name}.origin")
}
