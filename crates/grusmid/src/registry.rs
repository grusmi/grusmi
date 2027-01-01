use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use grusmi_abi::control::Client;
use grusmi_abi::device::Manifest;
use grusmi_abi::network::network_rules;
use grusmi_abi::registry::{
    ApprovalPolicy, ApprovedDriver, AuditLine, Builtin, Channel, DriverEntry, FileEntry, NodeEntry,
    Origin, RegistryView, Request, RequestKind, Status,
};
use grusmi_abi::session::SignedIn;
pub use grusmi_abi::tree_digest;
use grusmi_abi::{
    NodeManifest, PACKAGE_MANIFEST, PackageContents, check_package_path, needs_loader,
    owner_and_name, package_paths,
};
use grusmi_devices::{RUN_DRIVER, commands_manifest, copies_manifest, files_manifest};
use grusmi_runtime::{
    FILES_DRIVER, check_destinations, check_node, check_not_run, check_shared_folders, node_ops,
    wall_ms,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

const MAX_NAME_LEN: usize = 128;
const DIGEST_PREFIX: usize = 12;

pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryError {
    NotFound(String),
    DigestMismatch(String),
    Refused(String),
    Installed { name: String, digest: String },
}

impl std::fmt::Display for RegistryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegistryError::NotFound(message)
            | RegistryError::DigestMismatch(message)
            | RegistryError::Refused(message) => formatter.write_str(message),
            RegistryError::Installed { name, .. } => write!(
                formatter,
                "driver `{name}` is already installed and approved at this digest"
            ),
        }
    }
}

impl From<String> for RegistryError {
    fn from(message: String) -> RegistryError {
        RegistryError::Refused(message)
    }
}

impl From<RegistryError> for String {
    fn from(error: RegistryError) -> String {
        error.to_string()
    }
}

#[derive(Deserialize)]
struct PackageFile {
    #[serde(flatten)]
    manifest: Manifest,
    binary: String,
    #[serde(default)]
    files: Vec<String>,
}

impl PackageFile {
    fn parse(bytes: &[u8]) -> Result<PackageFile, String> {
        let text = str::from_utf8(bytes)
            .map_err(|_| format!("`{PACKAGE_MANIFEST}` is not valid UTF-8"))?;
        toml::from_str(text).map_err(|error| format!("`{PACKAGE_MANIFEST}`: {error}"))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Package {
    pub manifest: Manifest,
    pub binary: PathBuf,
    pub sha256: String,
    pub tree_digest: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Demand {
    pub node: NodeManifest,
    pub driver: Result<String, String>,
}

struct Pinned<'e> {
    digest: &'e str,
    files: &'e [FileEntry],
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn is_digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn safe_name(name: &str) -> bool {
    owner_and_name(name).is_some() || plain_name(name)
}

fn json_file(name: &str) -> String {
    format!("{}.json", name.replace('/', "@"))
}

fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && !name.starts_with('.')
        && !name.contains("..")
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-".contains(&byte)
        })
}

fn private_dir(path: &Path) -> Result<(), String> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|error| format!("cannot create `{}`: {error}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("cannot protect `{}`: {error}", path.display()))
}

fn protect_file(path: &Path, mode: u32) -> Result<(), String> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|error| format!("cannot protect `{}`: {error}", path.display()))
}

fn protect_files(dir: &Path, mode: u32) -> Result<(), String> {
    for entry in
        fs::read_dir(dir).map_err(|error| format!("cannot read `{}`: {error}", dir.display()))?
    {
        let path = entry
            .map_err(|error| format!("cannot read `{}`: {error}", dir.display()))?
            .path();
        if path.is_file() {
            protect_file(&path, mode)?;
        }
    }
    Ok(())
}

fn write_file(path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    let staging = path.with_extension("partial");
    let _ = fs::remove_file(&staging);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&staging)
        .map_err(|error| format!("cannot write `{}`: {error}", staging.display()))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("cannot write `{}`: {error}", staging.display()))?;
    fs::rename(&staging, path)
        .map_err(|error| format!("cannot write `{}`: {error}", path.display()))
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    write_file(path, &bytes, 0o600)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let bytes =
        fs::read(path).map_err(|error| format!("cannot read `{}`: {error}", path.display()))?;
    serde_json::from_slice(&bytes)
        .map_err(|error| format!("`{}` is not valid: {error}", path.display()))
}

fn json_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut paths = Vec::new();
    for entry in
        fs::read_dir(dir).map_err(|error| format!("cannot read `{}`: {error}", dir.display()))?
    {
        let path = entry
            .map_err(|error| format!("cannot read `{}`: {error}", dir.display()))?
            .path();
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

fn request_id(kind: RequestKind, name: &str, digest: &str) -> String {
    format!(
        "{}-{name}-{}",
        kind.label(),
        &digest[..DIGEST_PREFIX.min(digest.len())]
    )
}

fn builtin_manifests() -> Vec<(&'static str, Manifest)> {
    vec![
        (FILES_DRIVER, files_manifest(true)),
        (RUN_DRIVER, commands_manifest(&BTreeMap::new())),
    ]
}

pub fn is_builtin(name: &str) -> bool {
    [FILES_DRIVER, RUN_DRIVER].contains(&name)
}

pub(crate) fn append_audit(dir: &Path, line: &AuditLine) -> Result<(), String> {
    let mut text = serde_json::to_string(line).map_err(|error| error.to_string())?;
    text.push('\n');
    let path = dir.join("audit.jsonl");
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)
        .map_err(|error| format!("cannot open `{}`: {error}", path.display()))?;
    protect_file(&path, 0o600)?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("cannot write `{}`: {error}", path.display()))
}

pub struct Registry {
    dir: PathBuf,
    drivers: BTreeMap<String, DriverEntry>,
    nodes: BTreeMap<String, NodeEntry>,
    requests: BTreeMap<String, Request>,
    revoked: BTreeSet<String>,
    builtin: Vec<Builtin>,
    policy: ApprovalPolicy,
    permissive: bool,
    secrets: BTreeSet<String>,
    degraded: BTreeMap<String, String>,
    declared: BTreeMap<String, String>,
    clock: Clock,
}

impl Registry {
    pub fn open(dir: &Path) -> Result<Registry, String> {
        private_dir(dir)?;
        for sub in ["blobs", "installed", "nodes", "requests"] {
            private_dir(&dir.join(sub))?;
        }
        protect_files(&dir.join("blobs"), 0o400)?;
        for sub in ["installed", "nodes", "requests"] {
            protect_files(&dir.join(sub), 0o600)?;
        }
        for name in ["audit.jsonl", "revoked.json", "builtin.json"] {
            let path = dir.join(name);
            if path.is_file() {
                protect_file(&path, 0o600)?;
            }
        }
        let revoked_path = dir.join("revoked.json");
        let revoked: BTreeSet<String> = if revoked_path.exists() {
            read_json::<Vec<String>>(&revoked_path)?
                .into_iter()
                .collect()
        } else {
            BTreeSet::new()
        };
        let mut registry = Registry {
            dir: dir.to_path_buf(),
            drivers: BTreeMap::new(),
            nodes: BTreeMap::new(),
            requests: BTreeMap::new(),
            revoked,
            builtin: Vec::new(),
            policy: ApprovalPolicy::default(),
            permissive: false,
            secrets: BTreeSet::new(),
            degraded: BTreeMap::new(),
            declared: BTreeMap::new(),
            clock: Arc::new(wall_ms),
        };
        for path in json_files(&dir.join("installed"))? {
            let mut entry: DriverEntry = read_json(&path)?;
            entry.state = registry.driver_state(&entry);
            registry.drivers.insert(entry.name.clone(), entry);
        }
        for path in json_files(&dir.join("nodes"))? {
            let mut entry: NodeEntry = read_json(&path)?;
            entry.digest = entry.manifest.digest();
            entry.state = registry.node_state(&entry);
            registry.nodes.insert(entry.manifest.name.clone(), entry);
        }
        for path in json_files(&dir.join("requests"))? {
            let request: Request = read_json(&path)?;
            registry.requests.insert(request.id.clone(), request);
        }
        registry.pin_builtin()?;
        Ok(registry)
    }

    pub fn with_policy(mut self, policy: ApprovalPolicy) -> Registry {
        self.policy = policy;
        self
    }

    pub fn with_permissive(mut self, permissive: bool) -> Registry {
        self.permissive = permissive;
        self
    }

    pub fn taint(&self) -> Vec<String> {
        if self.permissive {
            vec!["permissive".to_owned()]
        } else {
            Vec::new()
        }
    }

    pub fn with_secrets(mut self, secrets: BTreeSet<String>) -> Registry {
        self.secrets = secrets;
        self
    }

    pub fn mark_degraded(&mut self, name: &str, reason: &str) {
        self.degraded.insert(name.to_owned(), reason.to_owned());
    }

    pub fn clear_degraded(&mut self) {
        self.degraded.clear();
    }

    fn check_secrets(&self, manifest: &NodeManifest) -> Result<(), String> {
        match manifest
            .secrets
            .iter()
            .find(|secret| !self.secrets.contains(*secret))
        {
            Some(secret) => Err(format!(
                "node `{}` names unknown secret `{secret}`",
                manifest.name
            )),
            None => Ok(()),
        }
    }

    pub fn with_clock(mut self, clock: Clock) -> Registry {
        self.clock = clock;
        self
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    fn pin_builtin(&mut self) -> Result<(), String> {
        let mut pins: Vec<Builtin> = builtin_manifests()
            .into_iter()
            .map(|(name, manifest)| Builtin {
                name: name.to_owned(),
                digest: manifest.digest(),
            })
            .collect();
        pins.sort_by(|a, b| a.name.cmp(&b.name));
        write_json(&self.dir.join("builtin.json"), &pins)?;
        self.builtin = pins;
        Ok(())
    }

    fn blob_path(&self, sha256: &str) -> PathBuf {
        self.dir.join("blobs").join(sha256)
    }

    fn intact(&self, pinned: &Pinned<'_>) -> bool {
        tree_digest(pinned.files) == pinned.digest
            && pinned
                .files
                .iter()
                .all(|file| check_package_path(&file.path).is_ok())
            && pinned.files.iter().all(|file| {
                fs::read(self.blob_path(&file.sha256)).is_ok_and(|bytes| hex(&bytes) == file.sha256)
            })
    }

    fn driver_state(&self, entry: &DriverEntry) -> Status {
        let latest = Pinned {
            digest: &entry.tree_digest,
            files: &entry.files,
        };
        if !self.intact(&latest) {
            Status::Tampered
        } else if self.revoked.contains(&entry.tree_digest) {
            Status::Revoked
        } else if entry.approved_digest.as_deref() == Some(entry.tree_digest.as_str()) {
            Status::Approved
        } else {
            Status::Pending
        }
    }

    fn node_state(&self, entry: &NodeEntry) -> Status {
        if self.revoked.contains(&entry.digest) {
            Status::Revoked
        } else if entry.approved_digest.as_deref() == Some(entry.digest.as_str()) {
            Status::Approved
        } else {
            Status::Pending
        }
    }

    fn refresh_states(&mut self) {
        let drivers: Vec<(String, Status)> = self
            .drivers
            .iter()
            .map(|(name, entry)| (name.clone(), self.driver_state(entry)))
            .collect();
        for (name, state) in drivers {
            if let Some(entry) = self.drivers.get_mut(&name) {
                entry.state = state;
            }
        }
        let nodes: Vec<(String, Status)> = self
            .nodes
            .iter()
            .map(|(name, entry)| (name.clone(), self.node_state(entry)))
            .collect();
        for (name, state) in nodes {
            if let Some(entry) = self.nodes.get_mut(&name) {
                entry.state = state;
            }
        }
    }

    fn persist_driver(&self, name: &str) -> Result<(), String> {
        match self.drivers.get(name) {
            Some(entry) => write_json(&self.dir.join("installed").join(json_file(name)), entry),
            None => Ok(()),
        }
    }

    fn persist_node(&self, name: &str) -> Result<(), String> {
        match self.nodes.get(name) {
            Some(entry) => write_json(&self.dir.join("nodes").join(json_file(name)), entry),
            None => Ok(()),
        }
    }

    fn persist_all(&self) -> Result<(), String> {
        for name in self.drivers.keys() {
            self.persist_driver(name)?;
        }
        for name in self.nodes.keys() {
            self.persist_node(name)?;
        }
        Ok(())
    }

    fn persist_revoked(&self) -> Result<(), String> {
        let list: Vec<&String> = self.revoked.iter().collect();
        write_json(&self.dir.join("revoked.json"), &list)
    }

    fn drop_request(&mut self, id: &str) -> Result<(), String> {
        self.requests.remove(id);
        remove_file(&self.dir.join("requests").join(json_file(id)))
    }

    fn ensure_request(
        &mut self,
        kind: RequestKind,
        name: &str,
        digest: &str,
        previous_digest: Option<String>,
        origin: &Origin,
    ) -> Result<Request, String> {
        let id = request_id(kind, name, digest);
        let superseded: Vec<String> = self
            .requests
            .values()
            .filter(|request| request.kind == kind && request.name == name && request.id != id)
            .map(|request| request.id.clone())
            .collect();
        for stale in superseded {
            self.drop_request(&stale)?;
        }
        if let Some(existing) = self.requests.get(&id) {
            return Ok(existing.clone());
        }
        let request = Request {
            id: id.clone(),
            kind,
            name: name.to_owned(),
            digest: digest.to_owned(),
            previous_digest,
            requested_by: origin.client.clone(),
            created_ms: self.now(),
        };
        write_json(&self.dir.join("requests").join(json_file(&id)), &request)?;
        self.requests.insert(id, request.clone());
        self.audit("requested", Some(origin), Some(&request), digest)?;
        Ok(request)
    }

    fn audit(
        &self,
        event: &str,
        origin: Option<&Origin>,
        request: Option<&Request>,
        digest: &str,
    ) -> Result<(), String> {
        let line = AuditLine {
            ts_ms: self.now(),
            event: event.to_owned(),
            channel: origin.map(|origin| origin.channel),
            client: origin.map(|origin| origin.client.clone()),
            kind: request.map(|request| request.kind),
            name: request.map(|request| request.name.clone()),
            digest: digest.to_owned(),
            request: request.map(|request| request.id.clone()),
            taint: self.taint(),
        };
        append_audit(&self.dir, &line)
    }

    pub fn install(
        &mut self,
        package: &PackageContents,
        origin: Origin,
    ) -> Result<Request, RegistryError> {
        let given = |path: &str| {
            package
                .get(path)
                .ok_or_else(|| format!("the package does not bring `{path}`"))
        };
        let spec = PackageFile::parse(given(PACKAGE_MANIFEST)?)?;
        let name = spec.manifest.driver.clone();
        if !safe_name(&name) {
            return Err(format!("driver name `{name}` is not allowed").into());
        }
        if is_builtin(&name) {
            return Err(format!("`{name}` is a built-in driver and cannot be installed").into());
        }
        if spec.manifest.abi.is_empty() {
            return Err(format!("driver `{name}` declares no ABI revision").into());
        }
        spec.manifest
            .check()
            .map_err(|problem| format!("driver `{name}`: {problem}"))?;
        let listed = package_paths(&spec.binary, &spec.files)?;
        if let Some(stray) = package.paths().find(|path| !listed.contains(path)) {
            return Err(format!("the package brings `{stray}` and does not list it").into());
        }
        let binary = given(&spec.binary)?;
        if needs_loader(binary).map_err(|error| format!("`{}`: {error}", spec.binary))? {
            return Err(format!(
                "`{}` asks for a dynamic loader, and a driver must be statically linked",
                spec.binary
            )
            .into());
        }
        let mut contents: Vec<(FileEntry, &[u8])> = Vec::new();
        for path in listed {
            let bytes = given(path)?;
            contents.push((
                FileEntry {
                    path: path.to_owned(),
                    sha256: hex(bytes),
                },
                bytes,
            ));
        }
        contents.sort_by(|a, b| a.0.path.cmp(&b.0.path));
        let files: Vec<FileEntry> = contents.iter().map(|(file, _)| file.clone()).collect();
        let digest = tree_digest(&files);
        if self.revoked.contains(&digest) {
            return Err(format!("driver `{name}` at this digest is revoked").into());
        }
        let previous = self.drivers.get(&name).cloned();
        if let Some(existing) = &previous
            && existing.tree_digest == digest
            && existing.state == Status::Approved
        {
            return Err(RegistryError::Installed { name, digest });
        }
        for (file, bytes) in &contents {
            let blob = self.blob_path(&file.sha256);
            let intact = fs::read(&blob).is_ok_and(|stored| hex(&stored) == file.sha256);
            if !intact {
                write_file(&blob, bytes, 0o400)?;
            }
        }
        let (approved_digest, approved) = previous.map_or((None, None), |entry| {
            (entry.approved_digest, entry.approved)
        });
        let mut entry = DriverEntry {
            name: name.clone(),
            manifest: spec.manifest,
            binary: spec.binary,
            files,
            tree_digest: digest.clone(),
            state: Status::Pending,
            approved_digest: approved_digest.clone(),
            approved,
        };
        entry.state = self.driver_state(&entry);
        self.drivers.insert(name.clone(), entry);
        self.persist_driver(&name)?;
        let previous_digest = approved_digest.filter(|approved| *approved != digest);
        Ok(self.ensure_request(
            RequestKind::Driver,
            &name,
            &digest,
            previous_digest,
            &origin,
        )?)
    }

    pub fn add_node(
        &mut self,
        manifest: NodeManifest,
        origin: Origin,
    ) -> Result<NodeEntry, RegistryError> {
        check_node(&manifest)?;
        if origin.channel != Channel::Config {
            check_not_run(&manifest)?;
            let in_use = self.nodes.values().filter_map(|entry| self.in_force(entry));
            check_shared_folders(&manifest, in_use)?;
            if let Ok(package) = self.package(&manifest.driver) {
                check_destinations(&manifest, &package.manifest.serving(&manifest)?)?;
            }
        }
        self.check_secrets(&manifest)?;
        let name = manifest.name.clone();
        let digest = manifest.digest();
        let approved_digest = self
            .nodes
            .get(&name)
            .and_then(|entry| entry.approved_digest.clone());
        let approved_manifest = self
            .nodes
            .get(&name)
            .and_then(|entry| entry.approved.clone());
        let from_config = self
            .nodes
            .get(&name)
            .is_some_and(|entry| entry.origin == Channel::Config);
        let mut entry = NodeEntry {
            manifest,
            digest: digest.clone(),
            state: Status::Pending,
            approved_digest: approved_digest.clone(),
            approved: approved_manifest,
            origin: if from_config {
                Channel::Config
            } else {
                origin.channel
            },
            degraded: None,
            process: None,
        };
        if origin.channel == Channel::Config {
            self.declared.insert(name.clone(), digest.clone());
        }
        entry.state = self.node_state(&entry);
        let state = entry.state;
        self.nodes.insert(name.clone(), entry);
        self.persist_node(&name)?;
        if state == Status::Pending {
            let previous_digest = approved_digest.filter(|approved| *approved != digest);
            self.ensure_request(RequestKind::Node, &name, &digest, previous_digest, &origin)?;
        } else {
            self.drop_requests(RequestKind::Node, &name)?;
        }
        Ok(self.nodes[&name].clone())
    }

    pub fn node_names(&self) -> Vec<String> {
        self.nodes.keys().cloned().collect()
    }

    fn is_in_force(&self, asked: &NodeManifest) -> bool {
        let without_ops = |node: &NodeManifest| NodeManifest {
            ops: Vec::new(),
            signed_in: None,
            ..node.clone()
        };
        let known = self.nodes.get(&asked.name);
        known
            .and_then(|entry| self.in_force(entry))
            .is_some_and(|node| without_ops(node) == without_ops(asked))
    }

    pub fn package_to_survey(
        &self,
        manifest: &NodeManifest,
        approve: Option<&str>,
        origin: &Origin,
    ) -> Result<Package, RegistryError> {
        check_node(manifest)?;
        self.check_secrets(manifest)?;
        let package = self.package(&manifest.driver)?;
        if !package.manifest.takes_node_ops() {
            return Err(format!(
                "driver \"{}\" has no server to ask for its tools",
                manifest.driver
            )
            .into());
        }
        if self.is_in_force(manifest) || !gives_something(manifest)? {
            return Ok(package);
        }
        if !self.policy.allows(origin.channel, RequestKind::Node) {
            return Err(format!(
                "the `{}` channel is not allowed to give a secret or a private address to a server, nor to run one",
                origin.channel.label()
            )
            .into());
        }
        let digest = manifest.digest();
        if approve != Some(digest.as_str()) {
            return Err(RegistryError::DigestMismatch(format!(
                "asking this server uses {}, and a person has to accept it: the digest is {digest}",
                what_it_uses(manifest)
            )));
        }
        self.audit("surveyed", Some(origin), None, &digest)?;
        Ok(package)
    }

    pub fn request_program(
        &mut self,
        name: &str,
        digest: &str,
        previous_digest: Option<String>,
        origin: &Origin,
    ) -> Result<Request, RegistryError> {
        if self.revoked.contains(digest) {
            return Err(format!("program `{name}` at this digest is revoked").into());
        }
        Ok(self.ensure_request(RequestKind::Program, name, digest, previous_digest, origin)?)
    }

    fn decidable(&self, id: &str, origin: &Origin) -> Result<Request, RegistryError> {
        let request = self.requests.get(id).cloned().ok_or_else(|| {
            RegistryError::NotFound(format!("there is no pending request `{id}`"))
        })?;
        if !self.policy.allows(origin.channel, request.kind) {
            return Err(format!(
                "the `{}` channel is not allowed to decide on a {} request",
                origin.channel.label(),
                request.kind.label()
            )
            .into());
        }
        Ok(request)
    }

    pub fn deny(&mut self, id: &str, origin: &Origin) -> Result<(), RegistryError> {
        let request = self.decidable(id, origin)?;
        self.drop_request(id)?;
        Ok(self.audit("denied", Some(origin), Some(&request), &request.digest)?)
    }

    pub fn accounts_of(&self, node: &NodeManifest) -> Vec<SignedIn> {
        let entry = self.nodes.get(&node.name);
        let known = entry.map(|entry| [entry.approved.as_ref(), Some(&entry.manifest)]);
        let known = known.into_iter().flatten().flatten();
        known
            .filter(|known| known.session == node.session)
            .filter_map(|known| known.signed_in.clone())
            .collect()
    }

    pub fn admit_session(&self, origin: &Origin) -> Result<(), RegistryError> {
        if self.policy.allows(origin.channel, RequestKind::Node) {
            return Ok(());
        }
        Err(format!(
            "the `{}` channel is not allowed to sign in to a server",
            origin.channel.label()
        )
        .into())
    }

    pub fn note_session(
        &self,
        event: &str,
        name: &str,
        digest: &str,
        origin: &Origin,
    ) -> Result<(), String> {
        let line = AuditLine {
            ts_ms: self.now(),
            event: event.to_owned(),
            channel: Some(origin.channel),
            client: Some(origin.client.clone()),
            kind: None,
            name: Some(name.to_owned()),
            digest: digest.to_owned(),
            request: None,
            taint: self.taint(),
        };
        append_audit(&self.dir, &line)
    }

    pub fn sign_in_node(
        &mut self,
        node: NodeManifest,
        origin: &Origin,
    ) -> Result<NodeEntry, RegistryError> {
        let is_declared = self
            .nodes
            .get(&node.name)
            .is_some_and(|entry| entry.origin == Channel::Config);
        if !is_declared {
            return self.add_node(node, origin.clone());
        }
        let origin = Origin {
            channel: Channel::Config,
            client: origin.client.clone(),
        };
        self.add_declared(node, &origin)
    }

    fn add_declared(
        &mut self,
        node: NodeManifest,
        origin: &Origin,
    ) -> Result<NodeEntry, RegistryError> {
        let entry = self.add_node(node, origin.clone())?;
        let approved = entry.approved.as_ref();
        let account = approved.and_then(|approved| approved.signed_in.as_ref());
        let is_another = account.is_some() && account != entry.manifest.signed_in.as_ref();
        let is_open = entry.state == Status::Pending
            && !is_another
            && self.policy.allows(Channel::Config, RequestKind::Node);
        if !is_open {
            return Ok(entry);
        }
        let name = &entry.manifest.name;
        let id = request_id(RequestKind::Node, name, &entry.digest);
        self.approve(&id, &entry.digest, origin)?;
        Ok(self.nodes[name].clone())
    }

    pub fn sync_config_nodes(
        &mut self,
        nodes: &[NodeManifest],
        daemon: Client,
    ) -> Result<(), String> {
        let origin = Origin {
            channel: Channel::Config,
            client: daemon,
        };
        for node in nodes {
            self.add_declared(node.clone(), &origin)?;
        }
        let declared: BTreeSet<&str> = nodes.iter().map(|node| node.name.as_str()).collect();
        let dropped: Vec<String> = self
            .nodes
            .values()
            .filter(|entry| {
                entry.origin == Channel::Config && !declared.contains(entry.manifest.name.as_str())
            })
            .map(|entry| entry.manifest.name.clone())
            .collect();
        for name in dropped {
            self.remove_node(&name, &origin)?;
        }
        Ok(())
    }

    pub fn drop_requests(&mut self, kind: RequestKind, name: &str) -> Result<(), String> {
        let stale: Vec<String> = self
            .requests
            .values()
            .filter(|request| request.kind == kind && request.name == name)
            .map(|request| request.id.clone())
            .collect();
        for id in stale {
            self.drop_request(&id)?;
        }
        Ok(())
    }

    pub fn remove_node(&mut self, name: &str, origin: &Origin) -> Result<(), RegistryError> {
        let Some(entry) = self.nodes.get(name).cloned() else {
            return Err(RegistryError::NotFound(format!(
                "there is no node `{name}`"
            )));
        };
        if origin.channel != Channel::Config && entry.origin == Channel::Config {
            return Err(format!(
                "node `{name}` comes from the daemon configuration; remove it there"
            )
            .into());
        }
        self.nodes.remove(name);
        self.declared.remove(name);
        remove_file(&self.dir.join("nodes").join(json_file(name)))?;
        self.drop_requests(RequestKind::Node, name)?;
        Ok(self.audit("removed", Some(origin), None, &entry.digest)?)
    }

    pub fn remove_driver(&mut self, name: &str, origin: &Origin) -> Result<(), RegistryError> {
        if is_builtin(name) {
            return Err(format!("`{name}` is a built-in driver and cannot be removed").into());
        }
        let Some(entry) = self.drivers.get(name).cloned() else {
            return Err(RegistryError::NotFound(format!(
                "there is no driver `{name}`"
            )));
        };
        let users: Vec<String> = self
            .nodes
            .values()
            .filter(|node| {
                node.manifest.driver == name
                    || node
                        .approved
                        .as_ref()
                        .is_some_and(|approved| approved.driver == name)
            })
            .map(|node| format!("`{}`", node.manifest.name))
            .collect();
        if !users.is_empty() {
            return Err(format!(
                "driver `{name}` is used by node {}; remove the node first",
                users.join(", ")
            )
            .into());
        }
        self.drivers.remove(name);
        remove_file(&self.dir.join("installed").join(json_file(name)))?;
        self.drop_requests(RequestKind::Driver, name)?;
        Ok(self.audit("removed", Some(origin), None, &entry.tree_digest)?)
    }

    pub fn forget_program(
        &mut self,
        name: &str,
        digest: &str,
        origin: &Origin,
    ) -> Result<(), RegistryError> {
        self.drop_requests(RequestKind::Program, name)?;
        Ok(self.audit("removed", Some(origin), None, digest)?)
    }

    pub fn retain_program_requests(
        &mut self,
        keep: impl Fn(&str, &str) -> bool,
    ) -> Result<(), String> {
        let doomed: Vec<String> = self
            .requests
            .values()
            .filter(|request| {
                request.kind == RequestKind::Program && !keep(&request.name, &request.digest)
            })
            .map(|request| request.id.clone())
            .collect();
        for id in doomed {
            self.drop_request(&id)?;
        }
        Ok(())
    }

    pub fn pending_request(&self, id: &str) -> Option<&Request> {
        self.requests.get(id)
    }

    pub fn request_of(&self, kind: RequestKind, name: &str) -> Option<&Request> {
        self.requests
            .values()
            .find(|request| request.kind == kind && request.name == name)
    }

    pub fn approve(
        &mut self,
        id: &str,
        digest: &str,
        origin: &Origin,
    ) -> Result<(), RegistryError> {
        let request = self.decidable(id, origin)?;
        if request.digest != digest {
            return Err(RegistryError::DigestMismatch(format!(
                "the digest does not match request `{id}`: approve the digest it shows"
            )));
        }
        match request.kind {
            RequestKind::Node => {
                let manifest = self
                    .nodes
                    .get(&request.name)
                    .map(|entry| entry.manifest.clone())
                    .ok_or_else(|| gone("node", &request.name))?;
                self.check_secrets(&manifest)?;
                let entry = self
                    .nodes
                    .get_mut(&request.name)
                    .ok_or_else(|| gone("node", &request.name))?;
                if entry.digest != request.digest {
                    return Err(format!("node `{}` changed after the request", request.name).into());
                }
                if self.revoked.contains(&entry.digest) {
                    return Err(format!("node `{}` at this digest is revoked", request.name).into());
                }
                entry.approved_digest = Some(request.digest.clone());
                entry.approved = Some(entry.manifest.clone());
                entry.state = Status::Approved;
                self.persist_node(&request.name)?;
            }
            RequestKind::Driver => {
                let entry = self
                    .drivers
                    .get(&request.name)
                    .cloned()
                    .ok_or_else(|| gone("driver", &request.name))?;
                if entry.tree_digest != request.digest {
                    return Err(
                        format!("driver `{}` changed after the request", request.name).into(),
                    );
                }
                if self.revoked.contains(&entry.tree_digest) {
                    return Err(
                        format!("driver `{}` at this digest is revoked", request.name).into(),
                    );
                }
                if self.driver_state(&entry) == Status::Tampered {
                    return Err(format!(
                        "driver `{}` no longer matches its pinned files",
                        request.name
                    )
                    .into());
                }
                if let Some(stored) = self.drivers.get_mut(&request.name) {
                    stored.approved_digest = Some(request.digest.clone());
                    stored.approved = Some(ApprovedDriver {
                        manifest: stored.manifest.clone(),
                        files: stored.files.clone(),
                    });
                    stored.state = Status::Approved;
                }
                self.persist_driver(&request.name)?;
            }
            RequestKind::Program => {
                if self.revoked.contains(&request.digest) {
                    return Err(
                        format!("program `{}` at this digest is revoked", request.name).into(),
                    );
                }
            }
        }
        self.drop_request(id)?;
        Ok(self.audit("approved", Some(origin), Some(&request), digest)?)
    }

    pub fn is_revoked(&self, digest: &str) -> bool {
        self.revoked.contains(digest)
    }

    pub fn revoke(&mut self, digest: &str, origin: &Origin) -> Result<(), RegistryError> {
        if !is_digest(digest) {
            return Err("a digest is 64 hexadecimal characters".to_owned().into());
        }
        self.revoked.insert(digest.to_owned());
        self.persist_revoked()?;
        self.refresh_states();
        self.persist_all()?;
        let doomed: Vec<String> = self
            .requests
            .values()
            .filter(|request| request.digest == digest)
            .map(|request| request.id.clone())
            .collect();
        for id in doomed {
            self.drop_request(&id)?;
        }
        Ok(self.audit("revoked", Some(origin), None, digest)?)
    }

    fn pinned(&self, driver: &str) -> Result<Pinned<'_>, String> {
        let refused = |reason: String| format!("driver \"{driver}\" {reason}");
        let entry = self.drivers.get(driver).ok_or_else(|| {
            refused("is not installed: grusmi driver install <folder>".to_owned())
        })?;
        let waiting = || {
            refused(if self.revoked.contains(&entry.tree_digest) {
                "is revoked".to_owned()
            } else {
                format!("is waiting for approval: grusmi driver approve {driver}")
            })
        };
        let digest = entry.approved_digest.as_deref().ok_or_else(waiting)?;
        if self.revoked.contains(digest) {
            return Err(refused("is revoked".to_owned()));
        }
        let files = match &entry.approved {
            Some(approved) => &approved.files,
            None if digest == entry.tree_digest => &entry.files,
            None => return Err(waiting()),
        };
        Ok(Pinned { digest, files })
    }

    fn digest_in_use(&self, driver: &str) -> Result<String, String> {
        match self.builtin.iter().find(|builtin| builtin.name == driver) {
            Some(builtin) => Ok(builtin.digest.clone()),
            None => self.package(driver).map(|package| package.tree_digest),
        }
    }

    pub fn package(&self, driver: &str) -> Result<Package, String> {
        let pinned = self.pinned(driver)?;
        let tampered = || format!("driver \"{driver}\" no longer matches its pinned files");
        if !self.intact(&pinned) {
            return Err(tampered());
        }
        let pin_of = |path: &str| {
            let pin = pinned.files.iter().find(|file| file.path == path);
            pin.map(|file| file.sha256.clone()).ok_or_else(tampered)
        };
        let listing = self.blob_path(&pin_of(PACKAGE_MANIFEST)?);
        let spec = fs::read(listing)
            .map_err(|_| tampered())
            .and_then(|bytes| PackageFile::parse(&bytes))?;
        let sha256 = pin_of(&spec.binary)?;
        Ok(Package {
            manifest: spec.manifest,
            binary: self.blob_path(&sha256),
            sha256,
            tree_digest: pinned.digest.to_owned(),
        })
    }

    pub fn demands(&self) -> Vec<Demand> {
        self.nodes
            .values()
            .filter_map(|entry| self.in_force(entry))
            .map(|node| Demand {
                node: node.clone(),
                driver: self.digest_in_use(&node.driver),
            })
            .collect()
    }

    fn in_force<'a>(&self, entry: &'a NodeEntry) -> Option<&'a NodeManifest> {
        if self.permissive
            && entry.state == Status::Pending
            && self.declared.get(&entry.manifest.name) == Some(&entry.digest)
        {
            return Some(&entry.manifest);
        }
        let digest = entry.approved_digest.as_deref()?;
        if self.revoked.contains(digest) {
            return None;
        }
        match &entry.approved {
            Some(approved) => Some(approved),
            None if digest == entry.digest => Some(&entry.manifest),
            None => None,
        }
    }

    pub fn nodes_in_force(&self) -> Vec<NodeManifest> {
        let nodes = self.nodes.values();
        nodes
            .filter_map(|entry| self.in_force(entry).cloned())
            .collect()
    }

    pub fn nodes_ready(&self) -> Vec<NodeManifest> {
        self.nodes
            .values()
            .filter(|entry| !self.degraded.contains_key(&entry.manifest.name))
            .filter_map(|entry| self.in_force(entry))
            .cloned()
            .collect()
    }

    pub fn offered_ops(&self) -> BTreeSet<String> {
        let nodes = self.nodes.values().map(|entry| &entry.manifest);
        let mut offered: BTreeSet<String> = nodes
            .clone()
            .flat_map(|node| self.driver_ops(node))
            .collect();
        if nodes.clone().any(|node| node.driver == FILES_DRIVER) {
            offered.extend(copies_manifest().ops.into_iter().map(|op| op.name));
        }
        offered
    }

    fn driver_ops(&self, node: &NodeManifest) -> Vec<String> {
        match self.drivers.get(&node.driver) {
            Some(entry) => {
                let manifest = entry
                    .approved
                    .as_ref()
                    .map_or(&entry.manifest, |approved| &approved.manifest);
                let serving = manifest.serving(node);
                let named = serving.and_then(|serving| serving.in_node(node.prefix()));
                let named = named.map(|named| named.ops);
                let ops = named.unwrap_or_default().into_iter();
                ops.map(|op| op.name).collect()
            }
            None => node_ops(node),
        }
    }

    pub fn list(&self) -> RegistryView {
        RegistryView {
            builtin: self.builtin.clone(),
            drivers: self.drivers.values().cloned().collect(),
            nodes: self
                .nodes
                .values()
                .map(|entry| NodeEntry {
                    degraded: self.degraded.get(&entry.manifest.name).cloned(),
                    ..entry.clone()
                })
                .collect(),
            requests: self.requests.values().cloned().collect(),
            revoked: self.revoked.iter().cloned().collect(),
            taint: self.taint(),
        }
    }
}

fn remove_file(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("cannot remove `{}`: {error}", path.display())),
    }
}

fn gives_something(manifest: &NodeManifest) -> Result<bool, String> {
    let network = network_rules(manifest)?;
    let is_private = network.rules.iter().any(|rule| rule.private);
    let is_plain = manifest.secrets.is_empty()
        && manifest.paths.is_empty()
        && manifest.isolation.is_full()
        && manifest.server_box.is_none();
    Ok(is_private || !is_plain)
}

fn what_it_uses(manifest: &NodeManifest) -> String {
    match (&manifest.server_box, manifest.secrets.first()) {
        (Some(server_box), _) => format!(
            "the image {} of this machine to run `{}`{}",
            server_box.short_image(),
            server_box.run_told(),
            server_box
                .folders_told()
                .map(|told| format!(", which {told}"))
                .unwrap_or_default()
        ),
        (None, Some(secret)) => format!("the secret `{secret}`"),
        (None, None) => "a private address or files of this machine".to_owned(),
    }
}

fn gone(kind: &str, name: &str) -> RegistryError {
    RegistryError::NotFound(format!("{kind} `{name}` is gone"))
}
