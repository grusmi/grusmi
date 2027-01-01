use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use grusmi_abi::registry::FileEntry;
use grusmi_abi::{
    PACKAGE_BYTES, PACKAGE_FILES, PACKAGE_MANIFEST, check_package_path, content_digest,
    owner_and_name, tree_digest,
};
use grusmi_lang::LONGEST_PART;
use serde::de::{Error, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::gzip::expand;
use crate::project::Project;

pub const RELEASE_FILE: &str = "release.json";
pub const PROJECT_FILE: &str = "package.toml";
pub const README: &str = "README.md";
pub const LICENSE: &str = "LICENSE";
pub const SUGGESTED_NODE: &str = "node.toml";
pub const CASES: &str = "test.toml";
pub const ANY: &str = "any";
pub const ARCHITECTURES: [&str; 2] = ["x86_64-linux", "aarch64-linux"];
pub const LARGEST_RELEASE: usize = 256 * KIB as usize;

const SCHEMA: u32 = 1;
const KIB: u64 = 1024;
const LARGEST_TEXT: u64 = 64 * KIB;
const LARGEST_NODE: u64 = 16 * KIB;
const LARGEST_MANIFEST: u64 = 256 * KIB;
const LARGEST_CASES: u64 = 256 * KIB;
const LARGEST_COMPRESSED_TREE: u64 = 16 * KIB * KIB;
const LONGEST_PATH: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Driver,
    Part,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Driver => "driver",
            Kind::Part => "part",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackedFile {
    pub path: String,
    pub sha256: String,
    pub size: u64,
    pub gz_sha256: String,
    pub gz_size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tree {
    pub digest: String,
    pub files: Vec<PackedFile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub schema: u32,
    pub name: String,
    pub version: u32,
    pub kind: Kind,
    pub summary: String,
    pub license: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    pub about: Vec<PackedFile>,
    #[serde(deserialize_with = "each_tree_once")]
    pub trees: BTreeMap<String, Tree>,
}

struct Trees;

impl<'de> Visitor<'de> for Trees {
    type Value = BTreeMap<String, Tree>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the files of a package, by architecture")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut written: A) -> Result<Self::Value, A::Error> {
        let mut trees = BTreeMap::new();
        while let Some((architecture, tree)) = written.next_entry::<String, Tree>()? {
            if trees.insert(architecture, tree).is_some() {
                return Err(A::Error::custom("an architecture is written twice"));
            }
        }
        Ok(trees)
    }
}

fn each_tree_once<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, Tree>, D::Error> {
    deserializer.deserialize_map(Trees)
}

#[derive(Deserialize)]
struct Versioned {
    schema: u32,
}

pub fn part_files(name: &str) -> [String; 2] {
    let stem = owner_and_name(name).map_or(name, |(_, stem)| stem);
    [format!("{stem}.grus"), format!("{stem}.{CASES}")]
}

fn is_digest(text: &str) -> bool {
    let is_hex = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
    text.len() == 64 && text.bytes().all(is_hex)
}

fn check_total(files: &[PackedFile], size: fn(&PackedFile) -> u64, most: u64) -> bool {
    let total = files
        .iter()
        .try_fold(0u64, |total, file| total.checked_add(size(file)));
    total.is_some_and(|total| total <= most)
}

fn check_files(files: &[PackedFile]) -> Result<(), String> {
    if files.len() > PACKAGE_FILES {
        return Err(format!("a package has at most {PACKAGE_FILES} files"));
    }
    let mut seen = BTreeSet::new();
    for file in files {
        check_package_path(&file.path)?;
        let path = &file.path;
        if path.len() > LONGEST_PATH {
            return Err(format!("a path has at most {LONGEST_PATH} bytes"));
        }
        if !seen.insert(path) {
            return Err(format!("`{path}` is listed twice"));
        }
        if !is_digest(&file.sha256) || !is_digest(&file.gz_sha256) {
            return Err(format!("`{path}` does not have valid hashes"));
        }
    }
    if !check_total(files, |file| file.size, PACKAGE_BYTES as u64) {
        return Err(format!(
            "the files take more than {} MiB",
            PACKAGE_BYTES >> 20
        ));
    }
    if !check_total(files, |file| file.gz_size, LARGEST_COMPRESSED_TREE) {
        return Err(format!(
            "the compressed files take more than {} MiB",
            LARGEST_COMPRESSED_TREE / KIB / KIB
        ));
    }
    Ok(())
}

fn check_size(file: &PackedFile, most: u64) -> Result<(), String> {
    if file.size <= most {
        return Ok(());
    }
    Err(format!(
        "`{}` has more than {} KiB",
        file.path.escape_debug(),
        most / KIB
    ))
}

impl PackedFile {
    pub fn blob(&self) -> String {
        format!("{}.gz", self.gz_sha256)
    }

    pub fn open(&self, compressed: &[u8]) -> Result<Vec<u8>, String> {
        let refused = |reason: String| format!("`{}`: {reason}", self.path);
        if compressed.len() as u64 != self.gz_size {
            return Err(refused(format!(
                "its compressed file has {} bytes and the release says {}",
                compressed.len(),
                self.gz_size
            )));
        }
        if content_digest(compressed) != self.gz_sha256 {
            return Err(refused(
                "its compressed file does not have the hash that the release says".to_owned(),
            ));
        }
        let bytes = expand(compressed, self.size).map_err(refused)?;
        if content_digest(&bytes) != self.sha256 {
            return Err(refused(
                "its content does not have the hash that the release says".to_owned(),
            ));
        }
        Ok(bytes)
    }
}

impl Tree {
    pub(crate) fn digest_of(files: &[PackedFile]) -> String {
        let entries: Vec<FileEntry> = files
            .iter()
            .map(|file| FileEntry {
                path: file.path.clone(),
                sha256: file.sha256.clone(),
            })
            .collect();
        tree_digest(&entries)
    }

    pub fn file(&self, path: &str) -> Option<&PackedFile> {
        self.files.iter().find(|file| file.path == path)
    }
}

impl Release {
    pub(crate) const SCHEMA: u32 = SCHEMA;

    pub fn read(bytes: &[u8]) -> Result<Release, String> {
        if bytes.len() > LARGEST_RELEASE {
            return Err(format!(
                "it has more than {} KiB",
                LARGEST_RELEASE as u64 / KIB
            ));
        }
        let versioned: Versioned =
            serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        if versioned.schema != SCHEMA {
            return Err(format!(
                "it uses format {} and this grusmi reads format {SCHEMA}",
                versioned.schema
            ));
        }
        let release: Release = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        release.check()?;
        Ok(release)
    }

    pub fn tree_for(&self, architecture: &str) -> Result<&Tree, String> {
        self.trees
            .get(match self.kind {
                Kind::Driver => architecture,
                Kind::Part => ANY,
            })
            .ok_or_else(|| {
                let offered: Vec<&str> = self.trees.keys().map(String::as_str).collect();
                format!(
                    "{} has nothing for {architecture}: it is only for {}",
                    self.name,
                    offered.join(" and ")
                )
            })
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        let project = Project {
            name: self.name.clone(),
            version: self.version,
            summary: self.summary.clone(),
            license: self.license.clone(),
            repository: self.repository.clone(),
        };
        project.check()?;
        self.check_about()?;
        for (architecture, tree) in &self.trees {
            let refused = |reason: String| format!("{}: {reason}", architecture.escape_debug());
            check_files(&tree.files).map_err(refused)?;
            if Tree::digest_of(&tree.files) != tree.digest {
                return Err(refused(
                    "its digest is not the one of the files it lists".to_owned(),
                ));
            }
        }
        match self.kind {
            Kind::Driver => self.check_driver(),
            Kind::Part => self.check_part(),
        }
    }

    fn check_about(&self) -> Result<(), String> {
        check_files(&self.about)?;
        for file in &self.about {
            let most = match (file.path.as_str(), self.kind) {
                (README | LICENSE, _) => LARGEST_TEXT,
                (SUGGESTED_NODE, Kind::Driver) => LARGEST_NODE,
                (path, _) => {
                    return Err(format!("a {} cannot bring `{path}`", self.kind.label()));
                }
            };
            check_size(file, most)?;
        }
        if self.about.iter().any(|file| file.path == LICENSE) {
            return Ok(());
        }
        Err(format!("it does not bring its `{LICENSE}`"))
    }

    fn check_driver(&self) -> Result<(), String> {
        let unknown = |name: &&String| !ARCHITECTURES.contains(&name.as_str());
        if let Some(name) = self.trees.keys().find(unknown) {
            return Err(format!(
                "`{}` is not an architecture: {} are",
                name.escape_debug(),
                ARCHITECTURES.join(" and ")
            ));
        }
        let mut manifests = BTreeSet::new();
        for (architecture, tree) in &self.trees {
            let manifest = tree
                .file(PACKAGE_MANIFEST)
                .ok_or_else(|| format!("{architecture} does not bring `{PACKAGE_MANIFEST}`"))?;
            check_size(manifest, LARGEST_MANIFEST)?;
            manifests.insert(&manifest.sha256);
        }
        match manifests.len() {
            1 => Ok(()),
            0 => Err("the driver has no files".to_owned()),
            _ => Err(format!(
                "`{PACKAGE_MANIFEST}` must be the same in every architecture"
            )),
        }
    }

    fn check_part(&self) -> Result<(), String> {
        let expected = part_files(&self.name);
        let tree = self
            .trees
            .get(ANY)
            .filter(|tree| self.trees.len() == 1 && tree.files.len() == expected.len());
        let [source, cases] = expected
            .each_ref()
            .map(|path| tree.and_then(|tree| tree.file(path)));
        let (Some(source), Some(cases)) = (source, cases) else {
            return Err(format!(
                "a part brings `{}` and `{}`, and nothing else",
                expected[0], expected[1]
            ));
        };
        check_size(source, LONGEST_PART as u64)?;
        check_size(cases, LARGEST_CASES)
    }
}
