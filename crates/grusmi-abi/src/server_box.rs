use std::fmt;
use std::num::NonZeroU64;
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

use crate::command::{check_image, short_image, shown_words};
use crate::join_with;

pub const BOX_HOST: &str = "box";
pub const BOX_PORT: u16 = 1;
pub const BOX_SETTING: &str = "box";
pub const LOCAL_SERVER: &str = "the local server";

const MEMORY_MB: NonZeroU64 = NonZeroU64::new(256).unwrap();
const MOST_FOLDERS: usize = 16;
const PLACES_OF_THE_MACHINE: [&str; 5] = ["/dev", "/proc", "/run", "/sys", "/var/run"];
const SOCKETS_OF_OTHERS: &str = "/tmp";
const PLACES_OF_THE_BOX: [&str; 4] = ["/dev", "/proc", "/sys", "/tmp"];

pub fn started_again(node: &str) -> String {
    format!("`{node}` started again: what it kept only in memory is gone")
}

fn memory_mb() -> NonZeroU64 {
    MEMORY_MB
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Folder {
    pub path: String,
    pub at: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub change: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerBox {
    pub image: String,
    pub run: Vec<String>,
    #[serde(default = "memory_mb")]
    pub memory_mb: NonZeroU64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<Folder>,
}

fn is_whole(path: &str) -> bool {
    let is_normal = |part| matches!(part, Component::RootDir | Component::Normal(_));
    let rebuilt: std::path::PathBuf = Path::new(path).components().collect();
    path.starts_with('/')
        && path.len() > 1
        && !path.contains([':', '\0', '\n'])
        && Path::new(path).components().all(is_normal)
        && rebuilt.to_str() == Some(path)
}

pub fn overlap(one: &Path, other: &Path) -> bool {
    one.starts_with(other) || other.starts_with(one)
}

fn overlaps_any<'p>(path: &str, places: &[&'p str]) -> Option<&'p str> {
    let mut places = places.iter().copied();
    places.find(|place| overlap(Path::new(path), Path::new(place)))
}

impl Folder {
    fn check(&self) -> Result<(), String> {
        for (name, path) in [("path", &self.path), ("at", &self.at)] {
            if !is_whole(path) {
                return Err(format!(
                    "the {name} of a folder is {path:?}, and it must be whole, as in /home/you/papers, without `:`, `.` or `..` and without a slash at its end"
                ));
            }
        }
        let whole_tmp = (self.path == SOCKETS_OF_OTHERS).then_some(SOCKETS_OF_OTHERS);
        if let Some(place) = overlaps_any(&self.path, &PLACES_OF_THE_MACHINE).or(whole_tmp) {
            return Err(format!(
                "the folder {} reaches {place}, which belongs to the machine",
                self.path
            ));
        }
        if let Some(place) = overlaps_any(&self.at, &PLACES_OF_THE_BOX) {
            return Err(format!(
                "a folder cannot be at {}: {place} belongs to the box",
                self.at
            ));
        }
        Ok(())
    }
}

impl fmt::Display for Folder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let verb = if self.change { "changes" } else { "reads" };
        write!(formatter, "{verb} {}", self.path)
    }
}

impl ServerBox {
    pub fn new(image: String, run: Vec<String>, folders: Vec<Folder>) -> ServerBox {
        ServerBox {
            image,
            run,
            memory_mb: MEMORY_MB,
            folders,
        }
    }

    pub fn check(&self) -> Result<(), String> {
        check_image(&self.image)?;
        if self.run.first().is_none_or(String::is_empty) {
            return Err("run needs the program to run".to_owned());
        }
        if self.run.iter().any(|word| word.contains('\0')) {
            return Err("run cannot have null characters".to_owned());
        }
        if self.folders.len() > MOST_FOLDERS {
            return Err(format!("it has more than {MOST_FOLDERS} folders"));
        }
        for (index, folder) in self.folders.iter().enumerate() {
            folder.check()?;
            let mut earlier = self.folders[..index].iter();
            let clash = earlier.find(|other| overlap(Path::new(&other.at), Path::new(&folder.at)));
            if let Some(other) = clash {
                return Err(format!(
                    "two folders are at the same place of the box: {} and {}",
                    other.at, folder.at
                ));
            }
        }
        Ok(())
    }

    pub fn short_image(&self) -> &str {
        short_image(&self.image)
    }

    pub fn run_told(&self) -> String {
        shown_words(&self.run)
    }

    pub fn folders_told(&self) -> Option<String> {
        let told: Vec<String> = self.folders.iter().map(Folder::to_string).collect();
        (!told.is_empty()).then(|| join_with(&told, "and"))
    }

    pub fn changes_since(&self, before: &ServerBox) -> Vec<String> {
        let fields = [
            ("image", self.image != before.image),
            ("program", self.run != before.run),
            ("memory", self.memory_mb != before.memory_mb),
            ("folders", self.folders != before.folders),
        ];
        let changed = fields.into_iter().filter(|(_, changed)| *changed);
        changed.map(|(name, _)| name.to_owned()).collect()
    }
}

impl fmt::Display for ServerBox {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "a box of {} runs {}",
            self.short_image(),
            self.run_told()
        )?;
        match self.folders_told() {
            Some(told) => write!(formatter, " and {told}"),
            None => Ok(()),
        }
    }
}
