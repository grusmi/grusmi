use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use grusmi_abi::NodeManifest;
use grusmi_runtime::{FILES_DRIVER, setting};

const MOUNTS: &str = "/proc/self/mountinfo";
const SOURCE_FIELD: usize = 3;
const OCTAL_DIGITS: usize = 3;

pub(crate) fn declared_root(node: &NodeManifest) -> Option<&Path> {
    setting(node, "root")
        .filter(|_| node.driver == FILES_DRIVER)
        .map(Path::new)
}

fn unescaped(field: &str) -> PathBuf {
    let mut bytes = Vec::with_capacity(field.len());
    let mut rest = field.as_bytes();
    while let [first, after @ ..] = rest {
        let escaped = (*first == b'\\')
            .then(|| after.get(..OCTAL_DIGITS))
            .flatten()
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        bytes.push(escaped.unwrap_or(*first));
        rest = &after[escaped.map_or(0, |_| OCTAL_DIGITS)..];
    }
    PathBuf::from(OsString::from_vec(bytes))
}

pub fn mounted_from(mounts: &str, folder: &Path) -> Option<PathBuf> {
    mounts.lines().rev().find_map(|line| {
        let mut fields = line.split(' ').skip(SOURCE_FIELD);
        let (source, point) = (fields.next()?, fields.next()?);
        (unescaped(point) == folder).then(|| unescaped(source))
    })
}

pub fn is_same_folder(source: &Path, folder: &Path) -> bool {
    let relative = |path: &Path| path.strip_prefix("/").unwrap_or(path).to_path_buf();
    let (source, folder) = (relative(source), relative(folder));
    let below_the_first: PathBuf = folder.components().skip(1).collect();
    folder.ends_with(&source) || source.ends_with(&below_the_first)
}

fn linked(folder: &Path, leads_to: &Path) -> String {
    format!(
        "the folder {} is or crosses a symbolic link that leads to {}; name the folder itself",
        folder.display(),
        leads_to.display()
    )
}

pub(crate) fn check_root(node: &NodeManifest, is_shared: bool) -> Result<(), String> {
    let Some(folder) = declared_root(node) else {
        return Ok(());
    };
    let absolute: PathBuf = std::path::absolute(folder)
        .map_err(|error| format!("cannot resolve the folder {}: {error}", folder.display()))?
        .components()
        .collect();
    if let Ok(real) = absolute.canonicalize()
        && real != absolute
    {
        return Err(linked(folder, &real));
    }
    if !is_shared {
        return Ok(());
    }
    let mounts = fs::read_to_string(MOUNTS)
        .map_err(|error| format!("cannot check where the folder is mounted from: {error}"))?;
    match mounted_from(&mounts, &absolute) {
        Some(source) if !is_same_folder(&source, &absolute) => Err(linked(folder, &source)),
        _ => Ok(()),
    }
}
