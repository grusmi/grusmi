use std::collections::BTreeMap;
use std::fs::File;
use std::os::fd::OwnedFd;
use std::path::Path;

use grusmi_abi::{NodeManifest, content_digest, owner_and_name};
use grusmi_package::{
    Body, LARGEST_RELEASE, PackedFile, RELEASE_FILE, Release, SUGGESTED_NODE, read_body,
    read_suggestion,
};
use serde_json::{Value, json};

use super::address::{Address, Source};
use super::changes::Changes;
use super::fetch::{Fetcher, Size};
use crate::context::Downloads;
use crate::error::Failure;
use crate::fitting::ScreenLine;
use crate::live::{printable, shown};
use crate::package::read_file;

pub(crate) struct Incoming {
    pub(crate) release: Release,
    pub(crate) digest: String,
    pub(crate) tree: String,
    pub(crate) from: String,
    pub(crate) is_proved: bool,
    pub(crate) body: Body,
    pub(crate) suggestion: Option<NodeManifest>,
}

enum Origin<'d> {
    Web(Fetcher<'d>, Address),
    Folder(OwnedFd, String),
}

struct Begun {
    bytes: Vec<u8>,
    hops: Vec<Address>,
}

fn invalid(from: &str, reason: &str) -> Failure {
    Failure::package(format!(
        "{} is not a valid package: {}",
        printable(from),
        printable(reason)
    ))
}

fn open_folder(path: &Path) -> Result<OwnedFd, Failure> {
    let folder = File::open(path).map_err(|error| {
        let failure = Failure::usage(format!("{}: {error}", shown(path)));
        match owner_and_name(&path.to_string_lossy()) {
            Some(_) => failure.with_hint(format!(
                "to add a package from the web, write the address of its {RELEASE_FILE}"
            )),
            None => failure,
        }
    })?;
    if folder.metadata().is_ok_and(|found| found.is_dir()) {
        return Ok(OwnedFd::from(folder));
    }
    Err(Failure::usage(format!(
        "{}: it is not a folder",
        shown(path)
    )))
}

impl Origin<'_> {
    async fn begin(&self) -> Result<Begun, Failure> {
        match self {
            Origin::Web(fetcher, address) => {
                let size = Size::AtMost(LARGEST_RELEASE as u64);
                let fetched = fetcher.get(address, size).await?;
                Ok(Begun {
                    bytes: fetched.bytes,
                    hops: fetched.hops,
                })
            }
            Origin::Folder(folder, name) => read_file(folder, RELEASE_FILE, LARGEST_RELEASE)
                .map(|bytes| Begun {
                    bytes,
                    hops: Vec::new(),
                })
                .map_err(|reason| {
                    Failure::usage(format!("{}: {reason}", printable(name)))
                        .with_hint("make the package first with: grusmi pack <folder> --out <dir>")
                }),
        }
    }

    async fn file(&self, file: &PackedFile) -> Result<Vec<u8>, Failure> {
        let (from, compressed) = match self {
            Origin::Web(fetcher, address) => {
                let address = address.beside(&file.blob());
                let fetched = fetcher.get(&address, Size::Exactly(file.gz_size)).await?;
                (address.to_string(), fetched.bytes)
            }
            Origin::Folder(folder, name) => {
                let room = usize::try_from(file.gz_size).unwrap_or(usize::MAX - 1);
                let bytes = read_file(folder, &file.blob(), room)
                    .map_err(|reason| invalid(name, &reason))?;
                (name.clone(), bytes)
            }
        };
        file.open(&compressed)
            .map_err(|reason| invalid(&from, &reason))
    }
}

pub(crate) async fn bring(
    from: &str,
    downloads: &Downloads,
    pinned: Option<&str>,
) -> Result<Incoming, Failure> {
    let source = Source::parse(from).map_err(|reason| wrong_source(from, &reason))?;
    let origin = match source {
        Source::Web(address) => Origin::Web(Fetcher::new(downloads)?, address),
        Source::Folder(path) => Origin::Folder(open_folder(&path)?, from.to_owned()),
    };
    let Begun { bytes, hops } = origin.begin().await?;
    let digest = content_digest(&bytes);
    if let Some(pinned) = pinned.filter(|pinned| *pinned != digest) {
        return Err(Failure::package(format!(
            "{} is not the release that packages.lock says: it has the hash {digest} and not {pinned}",
            printable(from)
        )));
    }
    let refused = |reason: String| invalid(from, &reason);
    let release = Release::read(&bytes).map_err(refused)?;
    let architecture = format!("{}-linux", std::env::consts::ARCH);
    let tree = release.tree_for(&architecture).map_err(refused)?;
    let mut files = BTreeMap::new();
    for file in &tree.files {
        files.insert(file.path.clone(), origin.file(file).await?);
    }
    let body = read_body(&release, &architecture, files).map_err(refused)?;
    let suggested = release
        .about
        .iter()
        .find(|file| file.path == SUGGESTED_NODE);
    let suggestion = match (&body, suggested) {
        (Body::Driver(driver), Some(file)) => {
            let written = origin.file(file).await?;
            Some(read_suggestion(&written, &driver.manifest).map_err(refused)?)
        }
        _ => None,
    };
    let owner = owner_and_name(&release.name).map_or("", |(owner, _)| owner);
    let is_proved = match &origin {
        Origin::Web(_, address) => address.proves(owner, &hops),
        Origin::Folder(..) => false,
    };
    Ok(Incoming {
        tree: tree.digest.clone(),
        digest,
        from: from.to_owned(),
        is_proved,
        body,
        suggestion,
        release,
    })
}

pub(crate) fn wrong_source(from: &str, reason: &str) -> Failure {
    Failure::usage(format!("{}: {reason}", printable(from))).with_hint(format!(
        "write the https address of the {RELEASE_FILE} of one version, or a folder made by `grusmi pack`"
    ))
}

impl Incoming {
    fn owner(&self) -> &str {
        owner_and_name(&self.release.name).map_or("", |(owner, _)| owner)
    }

    pub(crate) fn header(&self, changes: &Changes) -> Vec<ScreenLine> {
        let release = &self.release;
        let name = if self.is_proved {
            format!("checked: the address belongs to {} on GitHub", self.owner())
        } else {
            format!(
                "not checked: nothing proves that this comes from {}",
                self.owner()
            )
        };
        let mut lines = vec![
            ScreenLine::own(format!(
                "{} {} · {} · {}",
                release.name,
                release.version,
                release.kind.label(),
                release.license
            )),
            ScreenLine::quoted("summary", &release.summary),
            ScreenLine::own(format!("  from:      {}", self.from)),
            ScreenLine::own(format!("  name:      {name}")),
        ];
        lines.extend(release.repository.as_ref().map(|repository| {
            ScreenLine::own(format!("  code:      {repository}, as its author says"))
        }));
        lines.push(ScreenLine::own(format!("  release:   {}", self.digest)));
        lines.push(ScreenLine::own(
            "  reviewed:  by nobody; read what it asks for",
        ));
        let notes = changes.notes.iter();
        lines.extend(notes.map(|note| ScreenLine::own(format!("  warning: {note}"))));
        if let Some(since) = changes.since {
            let title = if changes.more.is_empty() {
                format!("  asks for nothing new since version {since}")
            } else {
                format!("  asks for more than version {since}, which you have:")
            };
            lines.push(ScreenLine::own(title));
        }
        let more = changes.more.iter();
        lines.extend(more.map(|more| ScreenLine::own(format!("    + {more}"))));
        lines.push(ScreenLine::own(""));
        lines
    }

    pub(crate) fn facts(&self, changes: &Changes) -> Value {
        json!({
            "name": self.release.name,
            "version": self.release.version,
            "kind": self.release.kind,
            "summary": self.release.summary,
            "license": self.release.license,
            "repository": self.release.repository,
            "from": self.from,
            "name_checked": self.is_proved,
            "release": self.digest,
            "digest": self.tree,
            "changes": changes,
        })
    }
}
