use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::de::{Error, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use crate::misleads_a_terminal;
use crate::registry::FileEntry;

pub const PACKAGE_MANIFEST: &str = "driver.toml";
pub const PACKAGE_FILES: usize = 64;
pub const PACKAGE_BYTES: usize = 64 << 20;

pub fn content_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn tree_digest(files: &[FileEntry]) -> String {
    let mut sorted: Vec<&FileEntry> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let text: String = sorted
        .iter()
        .map(|file| format!("{}  {}\n", file.sha256, file.path))
        .collect();
    content_digest(text.as_bytes())
}

pub fn check_package_path(path: &str) -> Result<(), String> {
    let plain = path
        .split('/')
        .all(|segment| !matches!(segment, "" | "." | ".."));
    let printable = !path
        .chars()
        .any(|character| character == '\\' || misleads_a_terminal(character));
    if plain && printable {
        return Ok(());
    }
    Err(format!(
        "`{}` must be a relative path inside the package, written plainly",
        path.escape_debug()
    ))
}

pub fn package_paths<'p>(
    binary: &'p str,
    files: &'p [String],
) -> Result<BTreeSet<&'p str>, String> {
    let mut paths = BTreeSet::new();
    for path in files {
        check_package_path(path)?;
        if !paths.insert(path.as_str()) {
            return Err(format!("the package lists `{path}` twice"));
        }
    }
    check_package_path(binary)?;
    paths.extend([PACKAGE_MANIFEST, binary]);
    Ok(paths)
}

#[derive(Clone, PartialEq, Eq)]
struct Content(Vec<u8>);

impl fmt::Debug for Content {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} bytes", self.0.len())
    }
}

impl Serialize for Content {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Content {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Content, D::Error> {
        let text = String::deserialize(deserializer)?;
        STANDARD
            .decode(text)
            .map(Content)
            .map_err(|_| D::Error::custom("a file of a package is not valid base64"))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct PackageContents {
    files: BTreeMap<String, Content>,
}

impl PackageContents {
    pub fn room(&self) -> usize {
        let taken: usize = self.files.values().map(|content| content.0.len()).sum();
        PACKAGE_BYTES.saturating_sub(taken)
    }

    pub fn add(&mut self, path: impl Into<String>, bytes: Vec<u8>) -> Result<(), String> {
        let path = path.into();
        check_package_path(&path)?;
        if bytes.len() > self.room() {
            return Err(format!(
                "a driver package takes at most {} MiB and `{path}` does not fit",
                PACKAGE_BYTES >> 20
            ));
        }
        if self.files.len() == PACKAGE_FILES && !self.files.contains_key(&path) {
            return Err(format!(
                "a driver package has at most {PACKAGE_FILES} files"
            ));
        }
        self.files.insert(path, Content(bytes));
        Ok(())
    }

    pub fn get(&self, path: &str) -> Option<&[u8]> {
        self.files.get(path).map(|content| content.0.as_slice())
    }

    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }
}

struct Incoming;

impl<'de> Visitor<'de> for Incoming {
    type Value = PackageContents;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the files of a package, by path")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut files: A) -> Result<PackageContents, A::Error> {
        let mut package = PackageContents::default();
        while let Some((path, content)) = files.next_entry::<String, Content>()? {
            if package.get(&path).is_some() {
                return Err(A::Error::custom(format!(
                    "the package brings `{path}` twice"
                )));
            }
            package.add(path, content.0).map_err(A::Error::custom)?;
        }
        Ok(package)
    }
}

impl<'de> Deserialize<'de> for PackageContents {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<PackageContents, D::Error> {
        deserializer.deserialize_map(Incoming)
    }
}
