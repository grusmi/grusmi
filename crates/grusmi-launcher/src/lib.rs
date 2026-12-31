pub mod exchange;
pub mod fence;
pub mod image;
pub mod inside;
mod limits;
mod privileges;
#[allow(unsafe_code)]
mod raw;
pub mod syscalls;

use std::ffi::CString;
use std::fmt::Display;
use std::io;
use std::os::fd::{AsFd, OwnedFd};

use grusmi_abi::{LaunchFailure, LaunchReply, Layer};
use rustix::io::fcntl_dupfd_cloexec;
use rustix::stdio::{dup2_stdin, dup2_stdout, stderr, stdin};

use crate::exchange::{Control, Request};

const FIRST_PRIVATE_DESCRIPTOR: i32 = 10;
const FIRST_INHERITED_DESCRIPTOR: u32 = 3;

pub(crate) fn failed<E: Display>(layer: Layer, what: &str) -> impl FnOnce(E) -> LaunchFailure {
    move |error| LaunchFailure {
        layer,
        reason: format!("{what}: {error}"),
    }
}

pub fn control() -> io::Result<Control> {
    Ok(fcntl_dupfd_cloexec(stdin(), FIRST_PRIVATE_DESCRIPTOR)?.into())
}

fn place(channel: OwnedFd, egress: Option<OwnedFd>) -> io::Result<()> {
    dup2_stdin(channel)?;
    match egress {
        Some(egress) => dup2_stdout(egress)?,
        None => dup2_stdout(stderr())?,
    }
    raw::close_on_exec_from(FIRST_INHERITED_DESCRIPTOR)
}

pub fn launch(control: &Control) -> LaunchFailure {
    match prepare(control) {
        Ok((image, name)) => {
            failed(Layer::Execution, "execveat")(raw::execute(image.as_fd(), &name))
        }
        Err(failure) => failure,
    }
}

fn prepare(control: &Control) -> Result<(OwnedFd, CString), LaunchFailure> {
    let Request {
        spec,
        binary,
        channel,
        egress,
    } = control.request()?;
    let name = CString::new(spec.name.as_str()).map_err(failed(Layer::Protocol, "driver name"))?;
    privileges::forbid_new()?;
    privileges::die_with(spec.parent)?;
    limits::forbid_dumps()?;
    let image = image::seal(binary, &spec.sha256)?;
    let fence = fence::raise(&spec)?;
    privileges::drop()?;
    privileges::die_with(spec.parent)?;
    place(channel, egress).map_err(failed(Layer::Descriptors, "cannot place the descriptors"))?;
    raw::reserve_the_gate().map_err(failed(Layer::Execution, "cannot reserve the empty path"))?;
    limits::apply(spec.memory_bytes)?;
    syscalls::restrict(image.as_fd())?;
    control
        .answer(&LaunchReply::Ready { fence })
        .map_err(failed(Layer::Protocol, "cannot answer"))?;
    Ok((image, name))
}
