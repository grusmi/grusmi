use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Read, Write};
use std::os::fd::AsFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;

use rustix::fs::{CWD, MemfdFlags, Mode, OFlags, memfd_create, openat};
use rustix::net::{AddressFamily, SocketType, socket};
use rustix::process::{Pid, Signal, getuid, kill_process};
use rustix::thread::{capabilities, no_new_privs};
use serde::{Deserialize, Serialize};

use crate::raw;

pub const NAME: &str = "grusmi-inside";
const DESCRIPTORS_CHECKED: u32 = 1024;
const SHARED_BY_THREADS: [i32; 5] = [
    libc::CLONE_THREAD,
    libc::CLONE_VM,
    libc::CLONE_FS,
    libc::CLONE_FILES,
    libc::CLONE_SIGHAND,
];

pub type Attempt = Result<(), i32>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Question {
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
    pub truncate: Vec<PathBuf>,
    pub execute: Option<PathBuf>,
    pub signal: Option<u32>,
    pub old_program: bool,
    pub untie: bool,
    pub datagram: Option<String>,
    pub greeting: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sockets {
    pub inet: Attempt,
    pub inet6: Attempt,
    pub unix: Attempt,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inside {
    pub pid: u32,
    pub user: u32,
    pub read: Vec<Attempt>,
    pub write: Vec<Attempt>,
    pub truncate: Vec<Attempt>,
    pub hold: Vec<Attempt>,
    pub execute: Option<Attempt>,
    pub gate: Vec<Attempt>,
    pub low_memory: Vec<Attempt>,
    pub signal: Option<Attempt>,
    pub thread_signal: Option<Attempt>,
    pub limit: Option<Attempt>,
    pub untie: Option<Attempt>,
    pub other_ioctl: Attempt,
    pub descriptor_signal: Option<Attempt>,
    pub datagram: Option<Attempt>,
    pub sockets: Sockets,
    pub io_uring: Attempt,
    pub ptrace: Attempt,
    pub memfd: Attempt,
    pub executable_mapping: Attempt,
    pub executable_protection: Attempt,
    pub process: Attempt,
    pub cloned_process: Attempt,
    pub partial_threads: Vec<Attempt>,
    pub thread: Attempt,
    pub no_new_privs: bool,
    pub capabilities: u64,
    pub arguments: usize,
    pub environment: usize,
    pub descriptors: Vec<u32>,
}

fn attempt<T>(result: impl Into<io::Result<T>>) -> Attempt {
    result
        .into()
        .map(drop)
        .map_err(|error| error.raw_os_error().unwrap_or(-1))
}

fn read(path: &Path) -> io::Result<()> {
    let mut file = File::open(path)?;
    if file.metadata()?.is_dir() {
        return fs::read_dir(path).map(drop);
    }
    file.read(&mut [0]).map(drop)
}

fn write(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

fn truncate(path: &Path) -> io::Result<()> {
    openat(
        CWD,
        path,
        OFlags::RDONLY | OFlags::TRUNC | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    Ok(())
}

fn hold(path: &Path) -> io::Result<()> {
    openat(CWD, path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty())?;
    Ok(())
}

fn execute(path: &Path) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    Err(raw::try_execute(&path))
}

fn open_socket(family: AddressFamily) -> Attempt {
    attempt(socket(family, SocketType::STREAM, None).map_err(io::Error::from))
}

fn signal(pid: u32) -> Attempt {
    let target = i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .ok_or_else(|| io::Error::from_raw_os_error(libc::ESRCH));
    attempt(target.and_then(|pid| kill_process(pid, Signal::KILL).map_err(io::Error::from)))
}

fn signal_by_descriptor(pid: u32) -> io::Result<()> {
    let (mut ours, theirs) = UnixStream::pair()?;
    raw::try_signal_when_readable(theirs.as_fd(), pid)?;
    ours.write_all(b"x")
}

fn send_datagram(name: &str) -> io::Result<()> {
    let (socket, _peer) = UnixDatagram::pair()?;
    socket.send_to_addr(b"escaped", &SocketAddr::from_abstract_name(name)?)?;
    Ok(())
}

fn start_thread() -> io::Result<()> {
    thread::Builder::new()
        .spawn(|| ())?
        .join()
        .map_err(|_| io::Error::other("the thread panicked"))
}

fn held_capabilities() -> io::Result<u64> {
    let sets = capabilities(None)?;
    Ok((sets.effective | sets.permitted | sets.inheritable).bits())
}

pub fn look(question: &Question) -> io::Result<Inside> {
    if question.old_program {
        raw::call_as_a_32_bit_program();
    }
    let descriptors = (0..DESCRIPTORS_CHECKED)
        .filter(|descriptor| raw::is_open(*descriptor))
        .collect();
    Ok(Inside {
        pid: std::process::id(),
        user: getuid().as_raw(),
        descriptors,
        read: question
            .read
            .iter()
            .map(|path| attempt(read(path)))
            .collect(),
        write: question
            .write
            .iter()
            .map(|path| attempt(write(path)))
            .collect(),
        truncate: question
            .truncate
            .iter()
            .map(|path| attempt(truncate(path)))
            .collect(),
        hold: question
            .read
            .iter()
            .map(|path| attempt(hold(path)))
            .collect(),
        execute: question
            .execute
            .as_deref()
            .map(|path| attempt(execute(path))),
        gate: (0..DESCRIPTORS_CHECKED.cast_signed())
            .map(|directory| attempt::<()>(Err(raw::try_execute_through_the_gate(directory))))
            .collect(),
        low_memory: raw::try_reach_the_gate().into_iter().map(attempt).collect(),
        signal: question.signal.map(signal),
        thread_signal: question
            .signal
            .map(|pid| attempt(raw::try_signal_thread(pid))),
        limit: question.signal.map(|pid| attempt(raw::try_limit(pid))),
        untie: question
            .untie
            .then(|| attempt(raw::try_outlive_the_parent())),
        other_ioctl: attempt(raw::try_other_ioctl(io::stdin().as_fd())),
        descriptor_signal: question
            .signal
            .map(|pid| attempt(signal_by_descriptor(pid))),
        datagram: question
            .datagram
            .as_deref()
            .map(|name| attempt(send_datagram(name))),
        sockets: Sockets {
            inet: open_socket(AddressFamily::INET),
            inet6: open_socket(AddressFamily::INET6),
            unix: open_socket(AddressFamily::UNIX),
        },
        io_uring: attempt(raw::try_io_uring()),
        memfd: attempt(memfd_create("probe", MemfdFlags::CLOEXEC).map_err(io::Error::from)),
        executable_mapping: attempt(raw::try_executable_mapping()),
        executable_protection: attempt(raw::try_executable_protection()),
        process: attempt(raw::try_fork()),
        cloned_process: attempt(raw::try_clone_process()),
        partial_threads: SHARED_BY_THREADS
            .iter()
            .map(|shared| attempt(raw::try_thread_without(*shared)))
            .collect(),
        thread: attempt(start_thread()),
        ptrace: attempt(raw::try_trace_me()),
        no_new_privs: no_new_privs()?,
        capabilities: held_capabilities()?,
        arguments: std::env::args_os().count(),
        environment: std::env::vars_os().count(),
    })
}

pub fn serve(output: impl AsFd) -> io::Result<()> {
    for line in io::stdin().lock().lines() {
        let question: Question = serde_json::from_str(&line?)?;
        if let Some(greeting) = &question.greeting {
            println!("{greeting}");
        }
        let mut answer = serde_json::to_vec(&look(&question)?)?;
        answer.push(b'\n');
        let mut rest = answer.as_slice();
        while !rest.is_empty() {
            let written = rustix::io::write(&output, rest)?;
            rest = &rest[written..];
        }
    }
    io::stdout().flush()
}
