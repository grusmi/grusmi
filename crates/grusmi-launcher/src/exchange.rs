use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use grusmi_abi::{LAUNCH_PROTOCOL, LaunchFailure, LaunchReply, LaunchSpec, Layer};
use rustix::cmsg_space;
use rustix::io::retry_on_intr;
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};
use serde::{Deserialize, Serialize};

use crate::failed;

pub const MESSAGE_LIMIT: usize = 64 * 1024;
const MOST_DESCRIPTORS: usize = 3;

pub struct Request {
    pub spec: LaunchSpec,
    pub binary: OwnedFd,
    pub channel: OwnedFd,
    pub egress: Option<OwnedFd>,
}

pub struct Control(OwnedFd);

struct Message {
    bytes: Vec<u8>,
    descriptors: Vec<OwnedFd>,
}

#[derive(Deserialize)]
struct Version {
    protocol: u32,
}

impl From<OwnedFd> for Control {
    fn from(socket: OwnedFd) -> Self {
        Control(socket)
    }
}

impl AsFd for Control {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

pub fn send(
    control: BorrowedFd<'_>,
    message: &impl Serialize,
    descriptors: &[BorrowedFd<'_>],
) -> io::Result<()> {
    let bytes = serde_json::to_vec(message)?;
    if bytes.len() > MESSAGE_LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("a launch message cannot pass {MESSAGE_LIMIT} bytes"),
        ));
    }
    let mut space = vec![MaybeUninit::uninit(); cmsg_space!(ScmRights(descriptors.len()))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    if !descriptors.is_empty() && !ancillary.push(SendAncillaryMessage::ScmRights(descriptors)) {
        return Err(io::Error::other("the descriptors do not fit in a message"));
    }
    retry_on_intr(|| {
        sendmsg(
            control,
            &[IoSlice::new(&bytes)],
            &mut ancillary,
            SendFlags::NOSIGNAL,
        )
    })?;
    Ok(())
}

fn take(control: BorrowedFd<'_>) -> Result<Option<Message>, LaunchFailure> {
    let mut bytes = vec![0; MESSAGE_LIMIT];
    let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(MOST_DESCRIPTORS))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let received = retry_on_intr(|| {
        recvmsg(
            control,
            &mut [IoSliceMut::new(&mut bytes)],
            &mut ancillary,
            RecvFlags::CMSG_CLOEXEC,
        )
    })
    .map_err(failed(Layer::Protocol, "cannot read the launch channel"))?;
    let descriptors: Vec<OwnedFd> = ancillary
        .drain()
        .filter_map(|message| match message {
            RecvAncillaryMessage::ScmRights(descriptors) => Some(descriptors),
            _ => None,
        })
        .flatten()
        .collect();
    if received.flags.contains(ReturnFlags::CTRUNC) || descriptors.len() > MOST_DESCRIPTORS {
        return Err(protocol(format!(
            "a request carries at most {MOST_DESCRIPTORS} descriptors"
        )));
    }
    if received.flags.contains(ReturnFlags::TRUNC) {
        return Err(protocol(format!(
            "a launch message cannot pass {MESSAGE_LIMIT} bytes"
        )));
    }
    if received.bytes == 0 {
        return Ok(None);
    }
    bytes.truncate(received.bytes);
    Ok(Some(Message { bytes, descriptors }))
}

fn protocol(reason: impl Into<String>) -> LaunchFailure {
    LaunchFailure {
        layer: Layer::Protocol,
        reason: reason.into(),
    }
}

impl Control {
    pub fn request(&self) -> Result<Request, LaunchFailure> {
        let Message { bytes, descriptors } =
            take(self.as_fd())?.ok_or_else(|| protocol("the request never arrived"))?;
        let unreadable =
            |error: serde_json::Error| protocol(format!("the request is not readable: {error}"));
        let version: Version = serde_json::from_slice(&bytes).map_err(unreadable)?;
        if version.protocol != LAUNCH_PROTOCOL {
            return Err(protocol(format!(
                "the request uses protocol {} and this launcher speaks {LAUNCH_PROTOCOL}",
                version.protocol
            )));
        }
        let spec = serde_json::from_slice(&bytes).map_err(unreadable)?;
        let count = descriptors.len();
        let mut descriptors = descriptors.into_iter();
        let (Some(binary), Some(channel)) = (descriptors.next(), descriptors.next()) else {
            return Err(protocol(format!(
                "a request needs the descriptors of the binary and the channel, and {count} arrived"
            )));
        };
        Ok(Request {
            spec,
            binary,
            channel,
            egress: descriptors.next(),
        })
    }

    pub fn answer(&self, reply: &LaunchReply) -> io::Result<()> {
        send(self.as_fd(), reply, &[])
    }

    pub fn reply(&self) -> Result<Option<LaunchReply>, LaunchFailure> {
        let Some(Message { bytes, .. }) = take(self.as_fd())? else {
            return Ok(None);
        };
        parse_reply(&bytes).map(Some)
    }
}

pub fn parse_reply(bytes: &[u8]) -> Result<LaunchReply, LaunchFailure> {
    serde_json::from_slice(bytes)
        .map_err(|error| protocol(format!("the launcher sent an unreadable reply: {error}")))
}
