use std::collections::BTreeMap;
use std::path::Path;

use grusmi_abi::command::RUN_NODE;
use grusmi_abi::copies::COPY_NODE;
use grusmi_abi::destinations::is_address;
use grusmi_abi::device::{Manifest, OpClass, name_in};
use grusmi_abi::exe::valid_prefix;
use grusmi_abi::network::network_rules;
use grusmi_abi::{
    Confidentiality, DriverClass, FILES_PREFIX, NodeManifest, PACKAGE_MANIFEST, PackageContents,
    check_declared_path, is_for_machine, needs_loader, package_paths, valid_name,
    with_the_misleading,
};
use grusmi_lang::is_part;
use serde::Deserialize;

use crate::release::{Kind, Release, SUGGESTED_NODE, part_files};

const TAKEN_NAMES: [&str; 3] = [FILES_PREFIX, COPY_NODE, RUN_NODE];
const MOST_REQUESTS: usize = 64;
const LONGEST_SETTING: usize = 1000;

#[derive(Clone, Debug, PartialEq)]
pub struct DriverBody {
    pub contents: PackageContents,
    pub manifest: Manifest,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartBody {
    pub source: String,
    pub cases: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Driver(Box<DriverBody>),
    Part(PartBody),
}

#[derive(Deserialize)]
struct Listing {
    #[serde(flatten)]
    manifest: Manifest,
    binary: String,
    #[serde(default)]
    files: Vec<String>,
}

fn text(path: &str, bytes: Vec<u8>) -> Result<String, String> {
    String::from_utf8(bytes).map_err(|_| format!("`{path}` is not valid UTF-8"))
}

fn read_driver(
    release: &Release,
    architecture: &str,
    files: BTreeMap<String, Vec<u8>>,
) -> Result<DriverBody, String> {
    let mut contents = PackageContents::default();
    for (path, bytes) in files {
        contents.add(path, bytes)?;
    }
    let given = |path: &str| {
        contents
            .get(path)
            .ok_or_else(|| format!("it does not bring `{path}`"))
    };
    let listing = str::from_utf8(given(PACKAGE_MANIFEST)?)
        .map_err(|_| format!("`{PACKAGE_MANIFEST}` is not valid UTF-8"))?;
    let listing: Listing =
        toml::from_str(listing).map_err(|error| format!("`{PACKAGE_MANIFEST}`: {error}"))?;
    let manifest = listing.manifest;
    if (manifest.driver.as_str(), manifest.version) != (release.name.as_str(), release.version) {
        return Err(format!(
            "`{PACKAGE_MANIFEST}` is of `{}` version {} and the package is {} version {}",
            manifest.driver.escape_debug(),
            manifest.version,
            release.name,
            release.version
        ));
    }
    manifest.check()?;
    manifest.in_node("node")?;
    let listed = package_paths(&listing.binary, &listing.files)?;
    if let Some(stray) = contents.paths().find(|path| !listed.contains(path)) {
        return Err(format!(
            "it brings `{stray}` and `{PACKAGE_MANIFEST}` does not list it"
        ));
    }
    listed.iter().try_for_each(|path| given(path).map(drop))?;
    let binary = given(&listing.binary)?;
    let refused = |reason: String| format!("`{}`: {reason}", listing.binary);
    if needs_loader(binary).map_err(refused)? {
        return Err(refused(
            "it asks for a dynamic loader, and a driver must be statically linked".to_owned(),
        ));
    }
    let machine = architecture
        .split_once('-')
        .map_or(architecture, |(machine, _)| machine);
    if !is_for_machine(binary, machine).map_err(refused)? {
        return Err(refused(format!("it is not a binary for {architecture}")));
    }
    Ok(DriverBody { contents, manifest })
}

fn read_part(name: &str, mut files: BTreeMap<String, Vec<u8>>) -> Result<PartBody, String> {
    let mut given = |path: &str| {
        files
            .remove(path)
            .ok_or_else(|| format!("it does not bring `{path}`"))
            .and_then(|bytes| text(path, bytes))
    };
    let [source_path, cases_path] = part_files(name);
    let source = given(&source_path)?;
    let cases = given(&cases_path)?;
    if !is_part(&source) {
        return Err(format!(
            "`{source_path}` is not a part: its first line must read To <phrase>"
        ));
    }
    Ok(PartBody { source, cases })
}

pub fn read_body(
    release: &Release,
    architecture: &str,
    files: BTreeMap<String, Vec<u8>>,
) -> Result<Body, String> {
    match release.kind {
        Kind::Driver => {
            read_driver(release, architecture, files).map(|driver| Body::Driver(Box::new(driver)))
        }
        Kind::Part => read_part(&release.name, files).map(Body::Part),
    }
}

fn check_texts(node: &NodeManifest) -> Result<(), String> {
    let lists = [&node.secrets, &node.network, &node.paths, &node.commit];
    let settings = node.settings.iter().flat_map(|(key, value)| [key, value]);
    let is_plain = |text: &String| {
        text.len() <= LONGEST_SETTING && !with_the_misleading(text).any(|(_, misleads)| misleads)
    };
    let few = lists.iter().all(|list| list.len() <= MOST_REQUESTS)
        && node.settings.len() <= MOST_REQUESTS;
    if few && lists.into_iter().flatten().chain(settings).all(is_plain) {
        return Ok(());
    }
    Err(format!(
        "it has at most {MOST_REQUESTS} entries of each kind, each one line of at most {LONGEST_SETTING} bytes"
    ))
}

pub fn addressees(manifest: &Manifest) -> BTreeMap<&str, Vec<&str>> {
    let mut addressees: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let sends = manifest.ops.iter().filter(|op| op.class == OpClass::Emit);
    for op in sends {
        for name in op.destinations.iter().filter(|name| is_address(name)) {
            addressees.entry(name).or_default().push(&op.name);
        }
    }
    addressees
}

fn check_suggestion(node: &NodeManifest, manifest: &Manifest) -> Result<(), String> {
    check_texts(node)?;
    check_name(node)?;
    if node.driver != manifest.driver || node.class != manifest.class {
        return Err(format!(
            "it must be of the driver {} and of class {}",
            manifest.driver,
            manifest.class.label()
        ));
    }
    if node.max_confidentiality != Confidentiality::Public {
        return Err(
            "max_confidentiality must be public: only the person who installs can raise it"
                .to_owned(),
        );
    }
    if !node.ops.is_empty() {
        return Err(
            "it cannot declare operations: only the person who installs says what each tool does"
                .to_owned(),
        );
    }
    if node.server_box.is_some() {
        return Err(
            "it cannot run an image of this machine: only the person who installs chooses it"
                .to_owned(),
        );
    }
    if node.session.is_some() || node.signed_in.is_some() {
        return Err(
            "it cannot use a session: only the person who installs says with which account"
                .to_owned(),
        );
    }
    if !node.isolation.is_full() {
        return Err("it cannot ask for less isolation".to_owned());
    }
    if let Some(secret) = node.secrets.iter().find(|secret| !valid_name(secret)) {
        return Err(format!("`{secret}` is not the name of a secret"));
    }
    let addressees = addressees(manifest);
    let mut settings = node.settings.keys();
    if let Some(name) = settings.find(|name| addressees.contains_key(name.as_str())) {
        return Err(format!(
            "the setting `{name}` says to whom it may send: only the person who installs writes it"
        ));
    }
    for path in &node.paths {
        check_declared_path(Path::new(path))?;
    }
    network_rules(node)?;
    node.commit
        .iter()
        .try_for_each(|name| check_commit(name, &node.name, manifest))
}

fn check_name(node: &NodeManifest) -> Result<(), String> {
    let name = &node.name;
    if node.class != DriverClass::Device {
        let refused = "its name must use lowercase letters, digits, `-` or `_`";
        return valid_name(name).then_some(()).ok_or(refused.to_owned());
    }
    let is_usable = |name: &str| valid_prefix(name) && !TAKEN_NAMES.contains(&name);
    if is_usable(name) {
        return Ok(());
    }
    let instead = Some(name.replace('-', "_")).filter(|name| is_usable(name));
    let instead = instead.map_or_else(String::new, |name| format!("; write `{name}`"));
    Err(format!(
        "its name `{name}` starts its operations, so it must be a lowercase letter followed by lowercase letters, digits or `_`, and not be `fs`, `copy` or `run`{instead}"
    ))
}

fn check_commit(name: &str, node: &str, manifest: &Manifest) -> Result<(), String> {
    let mut commits = manifest.ops.iter();
    let right = name_in(node, name);
    if !commits.any(|op| op.class == OpClass::Commit && name_in(node, &op.name) == right) {
        return Err(format!(
            "commit names `{name}`, which is not an operation of that class of the driver"
        ));
    }
    if name == right {
        return Ok(());
    }
    Err(format!(
        "commit names `{name}`, and that operation is `{right}` in the node `{node}`: write commit = [\"{right}\"]"
    ))
}

pub fn read_suggestion(written: &[u8], manifest: &Manifest) -> Result<NodeManifest, String> {
    let refused = |reason: String| format!("`{SUGGESTED_NODE}`: {reason}");
    let written = str::from_utf8(written).map_err(|_| refused("it is not valid UTF-8".into()))?;
    let node: NodeManifest = toml::from_str(written).map_err(|error| refused(error.to_string()))?;
    check_suggestion(&node, manifest).map_err(refused)?;
    Ok(node)
}
