use std::fs::File;
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::path::Path;

use grusmi_abi::{PACKAGE_MANIFEST, PackageContents, package_paths};
use rustix::fs::{FileType, Mode, OFlags, fstat, openat};
use rustix::io::Errno;
use serde::Deserialize;

use crate::error::Failure;

#[derive(Deserialize)]
struct Listing {
    binary: String,
    #[serde(default)]
    files: Vec<String>,
}

fn open_plainly(folder: &OwnedFd, relative: &str) -> Result<File, String> {
    let named = |error: Errno| match error {
        Errno::LOOP | Errno::NOTDIR => {
            format!("`{relative}` must be a regular file, with no link on its way")
        }
        error => format!(
            "cannot read `{relative}` in the package: {}",
            io::Error::from(error)
        ),
    };
    let step = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let (parents, name) = relative.rsplit_once('/').unwrap_or(("", relative));
    let mut inside = folder.try_clone().map_err(|error| error.to_string())?;
    for segment in parents.split_terminator('/') {
        inside =
            openat(&inside, segment, step | OFlags::DIRECTORY, Mode::empty()).map_err(named)?;
    }
    let file = openat(&inside, name, step | OFlags::NONBLOCK, Mode::empty()).map_err(named)?;
    let kind = FileType::from_raw_mode(fstat(&file).map_err(named)?.st_mode);
    if kind != FileType::RegularFile {
        return Err(format!("`{relative}` must be a regular file"));
    }
    Ok(File::from(file))
}

pub(crate) fn read_file(folder: &OwnedFd, relative: &str, room: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    open_plainly(folder, relative)?
        .take(room as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read `{relative}` in the package: {error}"))?;
    Ok(bytes)
}

pub(crate) fn collect(folder: &OwnedFd) -> Result<PackageContents, String> {
    let mut package = PackageContents::default();
    let manifest = read_file(folder, PACKAGE_MANIFEST, package.room())?;
    let listing: Listing = str::from_utf8(&manifest)
        .map_err(|_| format!("`{PACKAGE_MANIFEST}` is not valid UTF-8"))
        .and_then(|text| {
            toml::from_str(text).map_err(|error| format!("`{PACKAGE_MANIFEST}`: {error}"))
        })?;
    package.add(PACKAGE_MANIFEST, manifest)?;
    for path in package_paths(&listing.binary, &listing.files)? {
        if path != PACKAGE_MANIFEST {
            let bytes = read_file(folder, path, package.room())?;
            package.add(path, bytes)?;
        }
    }
    Ok(package)
}

pub fn read_package(folder: &Path) -> Result<PackageContents, Failure> {
    File::open(folder)
        .map(OwnedFd::from)
        .map_err(|error| error.to_string())
        .and_then(|folder| collect(&folder))
        .map_err(|error| Failure::usage(format!("{}: {error}", folder.display())))
}
