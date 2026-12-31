use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File};
use std::os::fd::OwnedFd;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::UNIX_EPOCH;

use grusmi_sandbox::{Access, Layer, Mount};
use rustix::fs::FileType;
use rustix::io::Errno;

use crate::chores::Chores;
use crate::copies::{Copier, kind_name, kind_of, make_folder, open_folder, remove_copy, shown};
use crate::gauge::Gauge;
use crate::job_copies::{JobCopies, Working};
use crate::protected::{Leads, Protected};

pub(crate) const WORK: &str = "/work";
const PRIVATE: u32 = 0o700;
const CHANGES: &str = "changes";
const SCRATCH: &str = "scratch";

pub(crate) struct Workplace {
    pub(crate) mounts: Vec<Mount>,
    pub(crate) gauge: Option<Gauge>,
    _staged: Option<Staged>,
    _working: Working,
}

impl JobCopies {
    pub(crate) fn to_change(&self, name: &str) -> Result<Workplace, String> {
        let working = self.work()?;
        let (copy, _) = self.finished(name)?;
        let gauge = Gauge::new(format!("the copy `{name}`"), vec![copy], self.limits());
        gauge.check()?;
        Ok(Workplace {
            mounts: vec![self.mount(name, Access::Kept, None)?],
            gauge: Some(gauge),
            _staged: None,
            _working: working,
        })
    }

    pub(crate) fn to_check(&self, name: &str, places: &[String]) -> Result<Workplace, String> {
        let working = self.work()?;
        let (copy, origin) = self.finished(name)?;
        let staged = self.staging().new_place()?;
        let (layer, changes) = staged.layer()?;
        let what = format!("what it writes over the copy `{name}`");
        let gauge = Gauge::new(what, vec![changes], self.limits());
        let mut mounts = vec![self.mount(name, Access::Discarded, Some(layer))?];
        if places.is_empty() {
            return Ok(Workplace {
                mounts,
                gauge: Some(gauge),
                _staged: Some(staged),
                _working: working,
            });
        }
        let original = origin.open()?;
        let mut copier = Copier::new(self.limits());
        let mut protected = Protected::new(places);
        for (index, path) in places.iter().enumerate() {
            find(&copy, path).map_err(|problem| format!("in the copy `{name}`, {problem}"))?;
            let found = find(&original, path)
                .and_then(|found| found.ok_or_else(|| format!("there is no `{path}`")))
                .map_err(|problem| format!("in {origin}, {problem}"))?;
            let (source, links) = staged.keep(index, &found, &mut copier)?;
            for (link, target) in links {
                protected.add(Path::new(path).join(link), target);
            }
            mounts.push(Mount {
                source,
                target: format!("{WORK}/{}", path.trim_end_matches('/')),
                access: Access::ReadOnly,
                layer: None,
            });
        }
        if let Some((link, target, leads)) = protected.first_link_out() {
            let problem = link_out(&original, link, target, &leads);
            return Err(format!("in {origin}, {problem}"));
        }
        Ok(Workplace {
            mounts,
            gauge: Some(gauge),
            _staged: Some(staged),
            _working: working,
        })
    }

    fn mount(&self, name: &str, access: Access, layer: Option<Layer>) -> Result<Mount, String> {
        let folder = fs::canonicalize(self.folder())
            .map_err(|error| format!("cannot find the copy `{name}`: {error}"))?;
        Ok(Mount {
            source: folder.join(name),
            target: WORK.to_owned(),
            access,
            layer,
        })
    }
}

fn link_out(original: &OwnedFd, link: &Path, target: &Path, leads: &Leads) -> String {
    let link = shown(link);
    let Leads::To(place) = leads else {
        return format!(
            "the link `{link}` leads to `{}`, which cannot be protected: put what it needs inside a protected place",
            shown(target)
        );
    };
    let folder = format!("{}/", place.display());
    let place = match find(original, &folder) {
        Ok(Some(_)) => shown(Path::new(&folder)),
        _ => shown(place),
    };
    format!(
        "the link `{link}` leads to `{place}`, which is not protected: add `{place}` to `protected`"
    )
}

pub(crate) enum Found {
    Folder(OwnedFd),
    File { parent: OwnedFd, name: String },
}

pub(crate) fn find(root: &OwnedFd, path: &str) -> Result<Option<Found>, String> {
    let is_folder = path.is_empty() || path.ends_with('/');
    let mut segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let file = if is_folder { None } else { segments.pop() };
    let mut folder = open_folder(root, ".").map_err(|error| error.to_string())?;
    let mut reached = PathBuf::new();
    for segment in segments {
        reached.push(segment);
        if !is_there(&folder, segment, &reached, FileType::Directory)? {
            return Ok(None);
        }
        folder = open_folder(&folder, segment)
            .map_err(|error| format!("`{}` cannot be opened: {error}", reached.display()))?;
    }
    let Some(name) = file else {
        return Ok(Some(Found::Folder(folder)));
    };
    reached.push(name);
    let found = is_there(&folder, name, &reached, FileType::RegularFile)?;
    Ok(found.then(|| Found::File {
        parent: folder,
        name: name.to_owned(),
    }))
}

fn is_there(folder: &OwnedFd, name: &str, path: &Path, expected: FileType) -> Result<bool, String> {
    match kind_of(folder, OsStr::new(name)) {
        Ok(kind) if kind == expected => Ok(true),
        Ok(kind) => Err(format!(
            "`{}` is a {}, not a {}",
            path.display(),
            kind_name(kind),
            kind_name(expected)
        )),
        Err(Errno::NOENT) => Ok(false),
        Err(error) => Err(format!("`{}` cannot be read: {error}", path.display())),
    }
}

pub(crate) struct Staging {
    root: PathBuf,
    session: String,
    next: AtomicU64,
    making: Mutex<()>,
    chores: Chores,
}

impl Staging {
    pub(crate) fn new(copies: &Path, chores: Chores) -> Staging {
        let session = format!(
            "boxes-{:x}",
            UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos()
        );
        Staging {
            root: copies.join(&session),
            session,
            next: AtomicU64::new(0),
            making: Mutex::default(),
            chores,
        }
    }

    pub(crate) fn session(&self) -> &str {
        &self.session
    }

    fn making(&self) -> MutexGuard<'_, ()> {
        self.making.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn new_place(self: &Arc<Self>) -> Result<Staged, String> {
        let name = self.next.fetch_add(1, Ordering::Relaxed).to_string();
        let path = self.root.join(&name);
        let staged = Staged {
            staging: Arc::clone(self),
            name,
        };
        let _making = self.making();
        DirBuilder::new()
            .recursive(true)
            .mode(PRIVATE)
            .create(&path)
            .map_err(|error| format!("cannot create `{}`: {error}", path.display()))?;
        Ok(staged)
    }

    fn remove(&self, name: &str) {
        if let Ok(root) = File::open(&self.root) {
            let _ = remove_copy(root, name);
        }
        let _making = self.making();
        let _ = fs::remove_dir(&self.root);
    }
}

struct Staged {
    staging: Arc<Staging>,
    name: String,
}

type Links = Vec<(PathBuf, OsString)>;

impl Staged {
    fn open(&self) -> Result<(OwnedFd, PathBuf), String> {
        let place = fs::canonicalize(self.staging.root.join(&self.name));
        place
            .and_then(|place| Ok((OwnedFd::from(File::open(&place)?), place)))
            .map_err(|error| format!("cannot open the folder of a box: {error}"))
    }

    fn layer(&self) -> Result<(Layer, OwnedFd), String> {
        let (folder, place) = self.open()?;
        let made = |name: &str| {
            make_folder(&folder, OsStr::new(name))
                .map_err(|error| format!("cannot create the folder of a box: {error}"))
        };
        let changes = made(CHANGES)?;
        made(SCRATCH)?;
        let layer = Layer {
            changes: place.join(CHANGES),
            scratch: place.join(SCRATCH),
        };
        Ok((layer, changes))
    }

    fn keep(
        &self,
        index: usize,
        found: &Found,
        copier: &mut Copier,
    ) -> Result<(PathBuf, Links), String> {
        let (folder, place) = self.open()?;
        let slot = index.to_string();
        match found {
            Found::Folder(original) => copier
                .copy_folder(original, &folder, &slot)
                .map(|links| (place.join(slot), links))
                .map_err(|error| error.to_string()),
            Found::File { parent, name } => {
                let folder = make_folder(&folder, OsStr::new(&slot))
                    .map_err(|error| format!("cannot create the folder of a box: {error}"))?;
                copier
                    .copy_one_file(parent, &folder, OsStr::new(name))
                    .map(|()| (place.join(slot).join(name), Links::new()))
                    .map_err(|error| error.to_string())
            }
        }
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let staging = Arc::clone(&self.staging);
        let name = std::mem::take(&mut self.name);
        self.staging.chores.start(move || staging.remove(&name));
    }
}
