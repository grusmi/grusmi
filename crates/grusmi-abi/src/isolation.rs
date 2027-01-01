use std::fmt;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const LAUNCH_PROTOCOL: u32 = 1;
pub const DRIVER_MEMORY: u64 = 1 << 30;

const ELF_MACHINES: [(&str, u16); 2] = [("x86_64", 62), ("aarch64", 183)];
const ELF_MAGIC: &[u8] = b"\x7fELF";
const ELF_CLASS_64: u8 = 2;
const ELF_LITTLE_ENDIAN: u8 = 1;
const PROGRAM_HEADER_SIZE: usize = 56;
const ELF_POSITION_INDEPENDENT: u16 = 3;
const PROGRAM_LOADABLE: u32 = 1;
const PROGRAM_INTERPRETER: u32 = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Isolation {
    #[default]
    Full,
    WithoutFilesystem,
}

impl Isolation {
    pub fn is_full(&self) -> bool {
        *self == Isolation::Full
    }

    pub fn label(self) -> &'static str {
        match self {
            Isolation::Full => "full",
            Isolation::WithoutFilesystem => "without_filesystem",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    Protocol,
    ExecutableMemory,
    Limits,
    Filesystem,
    NoNewPrivileges,
    Capabilities,
    Descriptors,
    Syscalls,
    Execution,
}

impl Layer {
    pub fn label(self) -> &'static str {
        match self {
            Layer::Protocol => "protocol",
            Layer::ExecutableMemory => "executable memory",
            Layer::Limits => "limits",
            Layer::Filesystem => "file system",
            Layer::NoNewPrivileges => "no new privileges",
            Layer::Capabilities => "capabilities",
            Layer::Descriptors => "descriptors",
            Layer::Syscalls => "system calls",
            Layer::Execution => "execution",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileFence {
    Landlock { abi: u32 },
    MountNamespace,
    Open,
}

impl FileFence {
    pub fn label(self) -> String {
        match self {
            FileFence::Landlock { abi } => format!("landlock (abi {abi})"),
            FileFence::MountNamespace => "mount namespace".to_owned(),
            FileFence::Open => "none".to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FenceKind {
    Landlock,
    MountNamespace,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchSpec {
    pub protocol: u32,
    pub name: String,
    pub sha256: String,
    pub parent: u32,
    pub paths: Vec<PathBuf>,
    pub isolation: Isolation,
    pub only: Option<FenceKind>,
    pub memory_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchReply {
    Ready { fence: FileFence },
    Failed(LaunchFailure),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchFailure {
    pub layer: Layer,
    pub reason: String,
}

impl fmt::Display for LaunchFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.layer.label(), self.reason)
    }
}

impl std::error::Error for LaunchFailure {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostReport {
    pub landlock: ProbeResult,
    pub mount_namespace: ProbeResult,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeResult {
    Works { fence: FileFence },
    Fails(LaunchFailure),
}

pub fn check_declared_path(path: &Path) -> Result<(), String> {
    let bytes = path.as_os_str().as_bytes();
    let normal = bytes.strip_prefix(b"/").is_some_and(|rest| {
        !rest.contains(&0)
            && rest
                .split(|byte| *byte == b'/')
                .all(|part| !matches!(part, b"" | b"." | b".."))
    });
    if normal {
        return Ok(());
    }
    Err(format!(
        "path {path:?} must be absolute, without `.`, `..` or empty parts, and not the root"
    ))
}

fn field<const N: usize>(bytes: &[u8], offset: usize) -> Result<[u8; N], String> {
    offset
        .checked_add(N)
        .and_then(|end| bytes.get(offset..end))
        .and_then(|slice| slice.try_into().ok())
        .ok_or_else(|| "the ELF headers point outside the file".to_owned())
}

fn segments(elf: &[u8]) -> Result<impl Iterator<Item = Result<&[u8], String>>, String> {
    if !elf.starts_with(ELF_MAGIC) {
        return Err("the file is not an ELF binary".to_owned());
    }
    if field::<2>(elf, 4)? != [ELF_CLASS_64, ELF_LITTLE_ENDIAN] {
        return Err("the ELF binary is not a little-endian 64-bit one".to_owned());
    }
    let table = usize::try_from(u64::from_le_bytes(field(elf, 32)?))
        .map_err(|_| "the ELF headers point outside the file".to_owned())?;
    let size = usize::from(u16::from_le_bytes(field(elf, 54)?));
    let count = usize::from(u16::from_le_bytes(field(elf, 56)?));
    if size != PROGRAM_HEADER_SIZE || count == 0 {
        return Err("the ELF binary has no usable program headers".to_owned());
    }
    Ok((0..count).map(move |index| {
        let segment = table.saturating_add(index * size);
        field::<PROGRAM_HEADER_SIZE>(elf, segment)?;
        Ok(&elf[segment..segment + PROGRAM_HEADER_SIZE])
    }))
}

pub fn needs_loader(elf: &[u8]) -> Result<bool, String> {
    for segment in segments(elf)? {
        if u32::from_le_bytes(field(segment?, 0)?) == PROGRAM_INTERPRETER {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn is_for_machine(elf: &[u8], machine: &str) -> Result<bool, String> {
    let code = u16::from_le_bytes(field(elf, 18)?);
    Ok(ELF_MACHINES.contains(&(machine, code)))
}

pub fn lowest_fixed_address(elf: &[u8]) -> Result<Option<u64>, String> {
    let mut lowest = None;
    for segment in segments(elf)? {
        let segment = segment?;
        if u32::from_le_bytes(field(segment, 0)?) == PROGRAM_LOADABLE {
            let address = u64::from_le_bytes(field(segment, 16)?);
            lowest = Some(lowest.map_or(address, |lowest: u64| lowest.min(address)));
        }
    }
    let position_independent = u16::from_le_bytes(field(elf, 16)?) == ELF_POSITION_INDEPENDENT;
    Ok(lowest.filter(|_| !position_independent))
}
