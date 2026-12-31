use std::os::fd::{AsRawFd, BorrowedFd, RawFd};

use grusmi_abi::{LaunchFailure, Layer};
use seccompiler::{BpfProgram, TargetArch, apply_filter, compile_from_json};
use serde_json::{Value, json};

use crate::{failed, raw};

const FILTER: &str = "driver";
const NO_IMAGE: RawFd = -1;

const ALLOWED: &[&str] = &[
    "read",
    "write",
    "readv",
    "writev",
    "close",
    "fstat",
    "statx",
    "newfstatat",
    "lseek",
    "getdents64",
    "readlinkat",
    "dup",
    "dup3",
    "ppoll",
    "pipe2",
    "eventfd2",
    "epoll_create1",
    "epoll_ctl",
    "epoll_pwait",
    "munmap",
    "madvise",
    "brk",
    "rt_sigaction",
    "rt_sigprocmask",
    "rt_sigreturn",
    "sigaltstack",
    "futex",
    "sched_yield",
    "sched_getaffinity",
    "clock_gettime",
    "clock_getres",
    "clock_nanosleep",
    "nanosleep",
    "gettimeofday",
    "getpid",
    "getppid",
    "gettid",
    "getuid",
    "geteuid",
    "getgid",
    "getegid",
    "capget",
    "getrandom",
    "rseq",
    "set_tid_address",
    "set_robust_list",
    "restart_syscall",
    "membarrier",
    "exit",
    "exit_group",
    "sendmsg",
    "recvmsg",
    "sendto",
    "recvfrom",
    "shutdown",
    "getsockopt",
    "setsockopt",
    "getsockname",
    "getpeername",
];

const ALLOWED_ON_X86_64: &[&str] = &["readlink", "dup2", "poll", "epoll_wait"];

const ACCESS_MODE: libc::c_int = 0b11;
const NOT_FOR_READING: i64 = (ACCESS_MODE | libc::O_CREAT | libc::O_TRUNC | libc::O_PATH) as i64;
const EXECUTES: i64 = libc::PROT_EXEC as i64;
const PLACES_LOW_MEMORY: i64 =
    (libc::MAP_FIXED | libc::MAP_FIXED_NOREPLACE | libc::MAP_GROWSDOWN) as i64;
const GROWS_DOWN: i64 = libc::MAP_GROWSDOWN as i64;
const CHOOSES_ADDRESS: i64 = (libc::MREMAP_FIXED | libc::MREMAP_DONTUNMAP) as i64;
const ARCH_SET_FS: i64 = 0x1002;
const FIONBIO: i64 = 0x5421;
const SOCKET_KIND: i64 = 0xf;
const DESCRIPTOR_COMMANDS: &[i64] = &[
    libc::F_DUPFD as i64,
    libc::F_DUPFD_CLOEXEC as i64,
    libc::F_GETFD as i64,
    libc::F_SETFD as i64,
    libc::F_GETFL as i64,
    libc::F_SETFL as i64,
];

struct Conditional {
    syscall: &'static str,
    alternatives: Vec<Value>,
}

fn equals(argument: u8, value: i64) -> Value {
    json!({"index": argument, "type": "dword", "op": "eq", "val": value})
}

fn masked(argument: u8, mask: i64, value: i64) -> Value {
    json!({"index": argument, "type": "dword", "op": {"masked_eq": mask}, "val": value})
}

fn address(argument: u8, operator: &str, value: usize) -> Value {
    json!({"index": argument, "type": "qword", "op": operator, "val": value})
}

fn one_of(argument: u8, values: &[i64]) -> Vec<Value> {
    values
        .iter()
        .map(|value| json!([equals(argument, *value)]))
        .collect()
}

fn conditional(arch: TargetArch, image: RawFd) -> Vec<Conditional> {
    let thread = i64::from(raw::THREAD);
    let mut rules = vec![
        Conditional {
            syscall: "openat",
            alternatives: vec![json!([masked(2, NOT_FOR_READING, 0)])],
        },
        Conditional {
            syscall: "fcntl",
            alternatives: one_of(1, DESCRIPTOR_COMMANDS),
        },
        Conditional {
            syscall: "mmap",
            alternatives: vec![
                json!([
                    address(0, "eq", 0),
                    masked(2, EXECUTES, 0),
                    masked(3, PLACES_LOW_MEMORY, 0),
                ]),
                json!([
                    address(0, "ge", raw::FLOOR),
                    masked(2, EXECUTES, 0),
                    masked(3, GROWS_DOWN, 0),
                ]),
            ],
        },
        Conditional {
            syscall: "mremap",
            alternatives: vec![json!([masked(3, CHOOSES_ADDRESS, 0)])],
        },
        Conditional {
            syscall: "execveat",
            alternatives: vec![json!([
                equals(0, image.into()),
                address(1, "eq", raw::GATE),
                equals(4, libc::AT_EMPTY_PATH.into()),
            ])],
        },
        Conditional {
            syscall: "mprotect",
            alternatives: vec![json!([masked(2, EXECUTES, 0)])],
        },
        Conditional {
            syscall: "socketpair",
            alternatives: vec![json!([
                equals(0, libc::AF_UNIX.into()),
                masked(1, SOCKET_KIND, libc::SOCK_STREAM.into()),
            ])],
        },
        Conditional {
            syscall: "clone",
            alternatives: vec![json!([masked(0, thread, thread)])],
        },
        Conditional {
            syscall: "tgkill",
            alternatives: one_of(0, &[i64::from(std::process::id())]),
        },
        Conditional {
            syscall: "ioctl",
            alternatives: one_of(1, &[FIONBIO]),
        },
        Conditional {
            syscall: "prctl",
            alternatives: vec![
                json!([equals(0, libc::PR_SET_NAME.into())]),
                json!([equals(0, libc::PR_SET_DUMPABLE.into()), equals(1, 0)]),
                json!([equals(0, libc::PR_GET_NO_NEW_PRIVS.into())]),
            ],
        },
        Conditional {
            syscall: "prlimit64",
            alternatives: one_of(0, &[0]),
        },
    ];
    if arch == TargetArch::x86_64 {
        rules.push(Conditional {
            syscall: "open",
            alternatives: vec![json!([masked(1, NOT_FOR_READING, 0)])],
        });
        rules.push(Conditional {
            syscall: "arch_prctl",
            alternatives: one_of(0, &[ARCH_SET_FS]),
        });
    }
    rules
}

fn unconditional(arch: TargetArch) -> impl Iterator<Item = &'static str> {
    let extra = match arch {
        TargetArch::x86_64 => ALLOWED_ON_X86_64,
        _ => &[],
    };
    ALLOWED.iter().chain(extra).copied()
}

pub fn names(arch: TargetArch) -> Vec<&'static str> {
    unconditional(arch)
        .chain(conditional(arch, NO_IMAGE).iter().map(|rule| rule.syscall))
        .collect()
}

pub fn filter(arch: TargetArch, image: RawFd) -> Result<BpfProgram, String> {
    let mut rules: Vec<Value> = unconditional(arch)
        .map(|syscall| json!({"syscall": syscall}))
        .collect();
    for rule in conditional(arch, image) {
        rules.extend(
            rule.alternatives
                .into_iter()
                .map(|arguments| json!({"syscall": rule.syscall, "args": arguments})),
        );
    }
    let source = json!({
        FILTER: {
            "mismatch_action": {"errno": libc::ENOSYS},
            "match_action": "allow",
            "filter": rules,
        }
    });
    compile_from_json(source.to_string().as_bytes(), arch)
        .map_err(|error| error.to_string())?
        .remove(FILTER)
        .ok_or_else(|| "the filter was not compiled".to_owned())
}

pub fn restrict(image: BorrowedFd<'_>) -> Result<(), LaunchFailure> {
    let layer = Layer::Syscalls;
    let arch = TargetArch::try_from(std::env::consts::ARCH)
        .map_err(failed(layer, "unknown architecture"))?;
    let program =
        filter(arch, image.as_raw_fd()).map_err(failed(layer, "cannot build the filter"))?;
    apply_filter(&program).map_err(failed(layer, "cannot apply the filter"))
}
