use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use grusmi_abi::device::Manifest;
use grusmi_abi::{NodeManifest, PackageContents};
use grusmi_package::{
    ANY, ARCHITECTURES, Body, Folder, Kind, LICENSE, PROJECT_FILE, Packed, Project, README,
    RELEASE_FILE, SUGGESTED_NODE, addressees, pack, part_files, read_body, read_suggestion,
};
use grusmi_testing::{part_use, test_part};
use rustix::fs::{AtFlags, Mode, OFlags, open, openat, statat};
use rustix::io::Errno;
use serde_json::json;

use crate::error::Failure;
use crate::fitting::{ScreenLine, fitted};
use crate::live::{printable, shown};
use crate::output::{print_text, print_value};
use crate::package::{collect, read_file};
use crate::render::operation_lines;

const LARGEST_TEXT: usize = 1024 * 1024;
const DIRECTORY: OFlags = OFlags::DIRECTORY.union(OFlags::CLOEXEC);

type Files = BTreeMap<String, Vec<u8>>;

fn is_there(folder: &OwnedFd, name: &str) -> Result<bool, String> {
    match statat(folder, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Ok(true),
        Err(Errno::NOENT) => Ok(false),
        Err(error) => Err(format!("cannot read `{name}`: {error}")),
    }
}

fn read_texts<'n>(
    folder: &OwnedFd,
    names: impl IntoIterator<Item = &'n str>,
) -> Result<Files, String> {
    let mut files = Files::new();
    for name in names {
        if is_there(folder, name)? {
            files.insert(name.to_owned(), read_file(folder, name, LARGEST_TEXT)?);
        }
    }
    Ok(files)
}

fn files_of(contents: &PackageContents) -> Files {
    contents
        .paths()
        .filter_map(|path| Some((path.to_owned(), contents.get(path)?.to_vec())))
        .collect()
}

fn read_drivers(folder: &OwnedFd) -> Result<BTreeMap<String, Files>, String> {
    let mut trees = BTreeMap::new();
    for architecture in ARCHITECTURES {
        if !is_there(folder, architecture)? {
            continue;
        }
        let refused = |reason: String| format!("{architecture}: {reason}");
        let flags = DIRECTORY | OFlags::NOFOLLOW;
        let inside = openat(folder, architecture, flags, Mode::empty())
            .map_err(|error| refused(error.to_string()))?;
        let contents = collect(&inside).map_err(refused)?;
        trees.insert(architecture.to_owned(), files_of(&contents));
    }
    Ok(trees)
}

fn read_folder(folder: &OwnedFd) -> Result<Folder, String> {
    let project = read_file(folder, PROJECT_FILE, LARGEST_TEXT)?;
    let project = str::from_utf8(&project)
        .map_err(|error| error.to_string())
        .and_then(Project::read)
        .map_err(|reason| format!("{PROJECT_FILE}: {reason}"))?;
    let drivers = read_drivers(folder)?;
    let expected = part_files(&project.name);
    let part = read_texts(folder, expected.iter().map(String::as_str))?;
    let has_a_part = part.contains_key(&expected[0]);
    let (kind, trees) = match (drivers.is_empty(), has_a_part) {
        (false, false) => (Kind::Driver, drivers),
        (true, true) => (Kind::Part, BTreeMap::from([(ANY.to_owned(), part)])),
        (false, true) => {
            return Err("a package is a driver or a part, and this folder has both".to_owned());
        }
        (true, false) => {
            return Err(format!(
                "there is nothing to pack: a driver goes in {}, with its driver.toml, and a part in {}",
                ARCHITECTURES.join(" or "),
                expected[0]
            ));
        }
    };
    let about = match kind {
        Kind::Driver => vec![README, LICENSE, SUGGESTED_NODE],
        Kind::Part => vec![README, LICENSE],
    };
    Ok(Folder {
        project,
        kind,
        about: read_texts(folder, about)?,
        trees,
    })
}

fn check_cases(folder: &Path, name: &str, source: &str, cases: &str) -> Result<usize, String> {
    let [file, _] = part_files(name);
    let report = test_part(name, source, Some(cases), None);
    let passed = report.cases.iter().filter(|case| case.passed()).count();
    if report.wrong_file || passed == 0 || passed < report.cases.len() {
        return Err(format!(
            "its cases do not pass; see why with: grusmi test {}",
            shown(&folder.join(file))
        ));
    }
    Ok(passed)
}

fn driver_lines(manifest: &Manifest, node: Option<&NodeManifest>) -> Vec<String> {
    let mut lines = vec!["  operations:".to_owned()];
    lines.extend(manifest.ops.iter().flat_map(operation_lines));
    let Some(node) = node else {
        lines.push(format!(
            "  no {SUGGESTED_NODE}: whoever installs it has to write the node"
        ));
        return lines;
    };
    let asked = [
        ("connect to", &node.network),
        ("the secret", &node.secrets),
        ("the path", &node.paths),
        ("what cannot be undone:", &node.commit),
    ];
    let asked: Vec<String> = asked
        .iter()
        .flat_map(|(kind, list)| list.iter().map(move |one| format!("    {kind} {one}")))
        .collect();
    let sends = addressees(manifest);
    let sends = sends
        .keys()
        .map(|name| format!("    to whom it may send: {name}"));
    let asked: Vec<String> = asked.into_iter().chain(sends).collect();
    let name = &node.name;
    lines.push(if asked.is_empty() {
        format!("  suggested node `{name}`: it asks for nothing")
    } else {
        format!("  suggested node `{name}`, which asks for:")
    });
    lines.extend(asked);
    lines
}

fn contents_lines(folder: &Path, read: &Folder, packed: &Packed) -> Result<Vec<String>, String> {
    let (architecture, files) = read.trees.iter().next().ok_or("there is nothing to pack")?;
    match read_body(&packed.release, architecture, files.clone())? {
        Body::Driver(driver) => {
            let node = read.about.get(SUGGESTED_NODE);
            let node = node
                .map(|node| read_suggestion(node, &driver.manifest))
                .transpose()?;
            Ok(driver_lines(&driver.manifest, node.as_ref()))
        }
        Body::Part(part) => {
            let name = &packed.release.name;
            let passed = check_cases(folder, name, &part.source, &part.cases)?;
            let used = part_use(name, &part.source, &part.cases)?;
            let mut lines = vec![format!("  cases:     {passed} passed")];
            lines.extend(
                used.facts
                    .allows
                    .iter()
                    .map(|allow| format!("  asks for:  {allow}")),
            );
            lines.extend(used.names.iter().map(|node| {
                format!("  warning:   it names the node `{node}`, and others may call theirs in another way")
            }));
            Ok(lines)
        }
    }
}

fn is_a_blob(name: &str) -> bool {
    name.strip_suffix(".gz")
        .is_some_and(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn check_out(out: &Path) -> Result<bool, String> {
    let entries = match fs::read_dir(out) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.to_string()),
    };
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_a_file = entry.file_type().is_ok_and(|kind| kind.is_file());
        if !is_a_file || (name != RELEASE_FILE && !is_a_blob(&name)) {
            return Err(format!(
                "it has `{}`, which does not come from grusmi pack; choose another folder",
                printable(&name)
            ));
        }
    }
    Ok(true)
}

fn write_out(out: &Path, packed: &Packed) -> std::io::Result<()> {
    let name = out.file_name().unwrap_or_default().to_string_lossy();
    let partial: PathBuf = out.with_file_name(format!(".{name}.{}.partial", std::process::id()));
    let write = || {
        fs::create_dir_all(&partial)?;
        for (blob, bytes) in &packed.blobs {
            fs::write(partial.join(blob), bytes)?;
        }
        fs::write(partial.join(RELEASE_FILE), &packed.written)?;
        if out.exists() {
            fs::remove_dir_all(out)?;
        }
        fs::rename(&partial, out)
    };
    write().inspect_err(|_| {
        let _ = fs::remove_dir_all(&partial);
    })
}

pub(crate) fn run(
    folder: &Path,
    into: &Path,
    json: bool,
    width: Option<usize>,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let refused =
        |reason: String| Failure::usage(format!("{}: {}", shown(folder), printable(&reason)));
    let unwritable = |reason: String| Failure::usage(format!("{}: {reason}", shown(into)));
    if into.file_name().is_none() {
        return Err(unwritable(
            "it is not a folder that can be written".to_owned(),
        ));
    }
    let handle =
        open(folder, DIRECTORY, Mode::empty()).map_err(|error| refused(error.to_string()))?;
    let read = read_folder(&handle).map_err(refused)?;
    let packed = pack(read.clone()).map_err(refused)?;
    let contents = contents_lines(folder, &read, &packed).map_err(refused)?;
    check_out(into).map_err(unwritable)?;
    write_out(into, &packed).map_err(|error| unwritable(error.to_string()))?;
    let release = &packed.release;
    let digests: BTreeMap<&String, &String> = release
        .trees
        .iter()
        .map(|(architecture, tree)| (architecture, &tree.digest))
        .collect();
    if json {
        let value = json!({
            "name": release.name,
            "version": release.version,
            "kind": release.kind,
            "release": packed.digest,
            "digests": digests,
            "out": into.display().to_string(),
        });
        print_value(out, value)?;
        return Ok(0);
    }
    let mut lines = vec![
        ScreenLine::own(format!(
            "{} {} · {} · {}",
            release.name,
            release.version,
            release.kind.label(),
            release.license
        )),
        ScreenLine::quoted("summary", &release.summary),
    ];
    lines.extend(contents.iter().map(ScreenLine::own));
    lines.push(ScreenLine::own(format!("  release:   {}", packed.digest)));
    lines.extend(digests.iter().map(|(architecture, digest)| {
        ScreenLine::own(format!("  digest:    {digest} ({architecture})"))
    }));
    lines.push(ScreenLine::own(format!(
        "wrote {RELEASE_FILE} and {} files in {}",
        packed.blobs.len(),
        shown(into)
    )));
    print_text(out, &fitted(&lines, width).join("\n"))?;
    Ok(0)
}
