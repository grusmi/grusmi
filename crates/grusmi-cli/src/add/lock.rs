use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::owner_and_name;
use serde::{Deserialize, Serialize};

use super::address::Source;
use super::files::Place;
use crate::error::Failure;
use crate::live::{printable, shown};

pub(crate) const LOCK: &str = "packages.lock";
const SCHEMA: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Locked {
    pub(crate) name: String,
    pub(crate) version: u32,
    pub(crate) release: String,
    pub(crate) from: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) files: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LockFile {
    schema: u32,
    #[serde(default, rename = "package")]
    pub(crate) packages: Vec<Locked>,
}

impl LockFile {
    fn check(&self) -> Result<(), String> {
        if self.schema != SCHEMA {
            return Err(format!("this grusmi reads format {SCHEMA}"));
        }
        let mut seen = BTreeSet::new();
        for package in &self.packages {
            if owner_and_name(&package.name).is_none() || !seen.insert(&package.name) {
                return Err("each package has a name with an owner, and appears once".to_owned());
            }
            let is_a_hash =
                |text: &str| text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit());
            if !is_a_hash(&package.release) {
                return Err(format!("the release of {} is not a hash", package.name));
            }
            Source::parse(&package.from)
                .map_err(|reason| format!("the address of {}: {reason}", package.name))?;
        }
        Ok(())
    }

    pub(crate) fn read(place: &Place) -> Result<LockFile, Failure> {
        let Some(bytes) = place.read(LOCK)? else {
            return Ok(LockFile {
                schema: SCHEMA,
                packages: Vec::new(),
            });
        };
        str::from_utf8(&bytes)
            .map_err(|error| error.to_string())
            .and_then(|text| toml::from_str(text).map_err(|error| error.to_string()))
            .and_then(|lock: LockFile| lock.check().map(|()| lock))
            .map_err(|reason| {
                let path = shown(&place.path.join(LOCK));
                Failure::usage(format!("{path}: {}", printable(&reason)))
            })
    }

    pub(crate) fn find(&self, name: &str) -> Option<&Locked> {
        self.packages.iter().find(|package| package.name == name)
    }

    pub(crate) fn record(place: &Place, locked: Locked) -> Result<(), Failure> {
        let own = Place::open(&place.path)?;
        own.lock()?;
        let mut lock = LockFile::read(&own)?;
        if lock.find(&locked.name) == Some(&locked) {
            return Ok(());
        }
        lock.packages.retain(|package| package.name != locked.name);
        lock.packages.push(locked);
        lock.packages.sort_by(|a, b| a.name.cmp(&b.name));
        let text = toml::to_string(&lock)
            .map_err(|error| Failure::usage(format!("cannot write {LOCK}: {error}")))?;
        own.write(LOCK, text.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    fn locked(name: &str, version: u32) -> Locked {
        Locked {
            name: name.to_owned(),
            version,
            release: "a".repeat(64),
            from: "./dist".to_owned(),
            files: BTreeMap::new(),
        }
    }

    #[test]
    fn each_package_is_written_once_and_in_order() {
        let root = TempDir::new().unwrap();
        let place = Place::open(root.path()).unwrap();
        assert!(LockFile::read(&place).unwrap().packages.is_empty());
        for package in [
            locked("leo/clock", 1),
            locked("ana/slack", 1),
            locked("leo/clock", 2),
        ] {
            LockFile::record(&place, package).unwrap();
        }
        let lock = LockFile::read(&place).unwrap();
        assert_eq!(
            lock.packages,
            [locked("ana/slack", 1), locked("leo/clock", 2)]
        );
        let text = fs::read_to_string(root.path().join(LOCK)).unwrap();
        assert!(
            text.starts_with("schema = 1\n\n[[package]]\nname = \"ana/slack\"\n"),
            "{text}"
        );
    }

    #[test]
    fn a_lock_that_does_not_make_sense_is_refused_and_kept() {
        let root = TempDir::new().unwrap();
        let place = Place::open(root.path()).unwrap();
        LockFile::record(&place, locked("ana/slack", 1)).unwrap();
        let path = root.path().join(LOCK);
        let right = fs::read_to_string(&path).unwrap();
        for (from, to) in [
            ("schema = 1", "schema = 2"),
            ("ana/slack", "slack"),
            ("ana/slack", "../slack"),
            ("./dist", "http://a.com/release.json"),
            ("aaaa", "zzzz"),
            ("version = 1", "version = 1\nextra = 1"),
        ] {
            let wrong = right.replacen(from, to, 1);
            assert_ne!(wrong, right);
            fs::write(&path, &wrong).unwrap();
            assert!(
                LockFile::record(&place, locked("leo/clock", 1)).is_err(),
                "{to}"
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), wrong);
        }
    }
}
