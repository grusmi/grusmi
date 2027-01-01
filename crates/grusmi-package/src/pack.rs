use std::collections::BTreeMap;

use grusmi_abi::content_digest;

use crate::content::{Body, read_body, read_suggestion};
use crate::gzip::compress;
use crate::project::Project;
use crate::release::{Kind, PackedFile, Release, SUGGESTED_NODE, Tree};

type Files = BTreeMap<String, Vec<u8>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub project: Project,
    pub kind: Kind,
    pub about: Files,
    pub trees: BTreeMap<String, Files>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packed {
    pub release: Release,
    pub written: Vec<u8>,
    pub digest: String,
    pub blobs: BTreeMap<String, Vec<u8>>,
}

fn add_files(
    files: &Files,
    blobs: &mut BTreeMap<String, Vec<u8>>,
) -> Result<Vec<PackedFile>, String> {
    let mut packed = Vec::new();
    for (path, bytes) in files {
        let compressed = compress(bytes)?;
        let file = PackedFile {
            path: path.clone(),
            sha256: content_digest(bytes),
            size: bytes.len() as u64,
            gz_sha256: content_digest(&compressed),
            gz_size: compressed.len() as u64,
        };
        blobs.insert(file.blob(), compressed);
        packed.push(file);
    }
    Ok(packed)
}

pub fn pack(folder: Folder) -> Result<Packed, String> {
    let Folder {
        project,
        kind,
        about,
        trees,
    } = folder;
    let mut blobs = BTreeMap::new();
    let mut release = Release {
        schema: Release::SCHEMA,
        name: project.name,
        version: project.version,
        kind,
        summary: project.summary,
        license: project.license,
        repository: project.repository,
        about: add_files(&about, &mut blobs)?,
        trees: BTreeMap::new(),
    };
    for (architecture, files) in &trees {
        let files = add_files(files, &mut blobs)?;
        let digest = Tree::digest_of(&files);
        release
            .trees
            .insert(architecture.clone(), Tree { digest, files });
    }
    release.check()?;
    for (architecture, files) in trees {
        let body = read_body(&release, &architecture, files)
            .map_err(|reason| format!("{architecture}: {reason}"))?;
        if let (Body::Driver(driver), Some(node)) = (body, about.get(SUGGESTED_NODE)) {
            read_suggestion(node, &driver.manifest)?;
        }
    }
    let mut written = serde_json::to_vec_pretty(&release).map_err(|error| error.to_string())?;
    written.push(b'\n');
    Release::read(&written)?;
    Ok(Packed {
        digest: content_digest(&written),
        release,
        written,
        blobs,
    })
}
