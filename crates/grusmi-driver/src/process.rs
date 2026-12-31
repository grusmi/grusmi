use std::io;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream as Channel;
use std::sync::Arc;

use grusmi_abi::device::Manifest;
use grusmi_egress::Egress;
use grusmi_hal::{CoreDriver, DeviceDriver};
use rustix::process::{DumpableBehavior, set_dumpable_behavior};
use serde::Serialize;
use tokio::net::UnixStream;

use crate::server::{serve_core, serve_device};

#[derive(Serialize)]
struct PackageFile<'a> {
    binary: &'a str,
    #[serde(flatten)]
    manifest: &'a Manifest,
}

pub fn package_file(manifest: &Manifest, binary: &str) -> Result<String, String> {
    toml::to_string(&PackageFile { binary, manifest })
        .map_err(|error| format!("cannot write the package file: {error}"))
}

fn channel() -> io::Result<UnixStream> {
    let stream = Channel::from(io::stdin().as_fd().try_clone_to_owned()?);
    let (nothing, _) = io::pipe()?;
    rustix::stdio::dup2_stdin(nothing)?;
    stream.set_nonblocking(true)?;
    UnixStream::from_std(stream)
}

fn inherit() -> Result<(UnixStream, UnixStream), String> {
    let egress = Egress::from_stdout()?;
    set_dumpable_behavior(DumpableBehavior::NotDumpable)
        .map_err(|error| format!("cannot protect the memory of the driver: {error}"))?;
    let channel = channel().map_err(|error| format!("cannot take the driver channel: {error}"))?;
    Ok((channel, egress))
}

pub async fn drive_core(
    build: impl FnOnce(UnixStream) -> Result<Arc<dyn CoreDriver>, String>,
) -> Result<(), String> {
    let (channel, egress) = inherit()?;
    serve_core(build(egress)?, channel).await
}

pub async fn drive_device(
    build: impl FnOnce(UnixStream) -> Result<Arc<dyn DeviceDriver>, String>,
) -> Result<(), String> {
    let (channel, egress) = inherit()?;
    serve_device(build(egress)?, channel).await
}
