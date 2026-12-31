use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;

use grusmi_abi::{LaunchFailure, Layer, lowest_fixed_address, needs_loader};
use rustix::fs::{MemfdFlags, Mode, SealFlags, fchmod, fcntl_add_seals, memfd_create};
use rustix::io::Errno;
use sha2::{Digest, Sha256};

use crate::{failed, raw};

const NAME: &str = "grusmi-driver";
const CHUNK: usize = 1 << 20;
const EXECUTE_ONLY: Mode = Mode::XUSR.union(Mode::XGRP).union(Mode::XOTH);

pub fn digest(binary: &[u8]) -> String {
    Sha256::digest(binary)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn refused(reason: String) -> LaunchFailure {
    LaunchFailure {
        layer: Layer::ExecutableMemory,
        reason,
    }
}

fn create() -> Result<OwnedFd, Errno> {
    let sealable = MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING;
    match memfd_create(NAME, sealable | MemfdFlags::EXEC) {
        Err(Errno::INVAL) => memfd_create(NAME, sealable),
        created => created,
    }
}

fn copy(binary: &File, image: &mut File) -> io::Result<()> {
    let mut chunk = vec![0; CHUNK];
    let mut offset = 0;
    loop {
        match binary.read_at(&mut chunk, offset) {
            Ok(0) => return Ok(()),
            Ok(size) => {
                image.write_all(&chunk[..size])?;
                offset += size as u64;
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

pub fn seal(binary: OwnedFd, sha256: &str) -> Result<OwnedFd, LaunchFailure> {
    let layer = Layer::ExecutableMemory;
    let mut image = File::from(create().map_err(failed(layer, "memfd_create"))?);
    copy(&File::from(binary), &mut image).map_err(failed(layer, "cannot copy the binary"))?;
    fcntl_add_seals(
        &image,
        SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL,
    )
    .map_err(failed(layer, "cannot seal the binary"))?;
    let mut sealed = Vec::new();
    image
        .rewind()
        .and_then(|()| image.read_to_end(&mut sealed))
        .map_err(failed(layer, "cannot read the sealed binary"))?;
    let actual = digest(&sealed);
    if actual != sha256 {
        return Err(refused(format!(
            "the binary has sha256 {actual} and {sha256} was approved"
        )));
    }
    if lowest_fixed_address(&sealed)
        .map_err(refused)?
        .is_some_and(|address| address < raw::FLOOR as u64)
    {
        return Err(refused(format!(
            "the driver loads below the address {:#x}, which the launcher reserves",
            raw::FLOOR
        )));
    }
    fchmod(&image, EXECUTE_ONLY)
        .map_err(failed(layer, "cannot make the sealed binary unreadable"))?;
    match needs_loader(&sealed) {
        Ok(false) => Ok(image.into()),
        Ok(true) => Err(refused(
            "the driver must be statically linked, and this binary asks for a dynamic loader"
                .to_owned(),
        )),
        Err(reason) => Err(refused(reason)),
    }
}
