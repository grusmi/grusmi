use grusmi_launcher::syscalls;
use seccompiler::{BpfProgram, TargetArch};

const X86_64: u32 = 0xc000_003e;
const AARCH64: u32 = 0xc000_00b7;
const I386: u32 = 0x4000_0003;
const X32: u32 = 0x4000_0000;

const IMAGE: i32 = 7;
const GATE: u64 = 0x8_0000;
const FLOOR: u64 = 0x10_0000;
const ANYWHERE: u64 = 0x7f00_0000_0000;

const LOAD_WORD: u16 = 0x20;
const AND: u16 = 0x54;
const JUMP: u16 = 0x05;
const JUMP_EQUAL: u16 = 0x15;
const JUMP_GREATER: u16 = 0x25;
const JUMP_GREATER_OR_EQUAL: u16 = 0x35;
const RETURN: u16 = 0x06;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Allowed,
    Refused,
    Killed,
}

struct Call {
    audit: u32,
    number: u32,
    arguments: [u64; 6],
}

fn word(call: &Call, offset: u32) -> u32 {
    let half = |value: u64, high: bool| (if high { value >> 32 } else { value }) as u32;
    match offset {
        0 => call.number,
        4 => call.audit,
        16.. => half(call.arguments[(offset as usize - 16) / 8], offset % 8 == 4),
        _ => panic!("the filter reads offset {offset}"),
    }
}

fn verdict(program: &BpfProgram, call: &Call) -> Verdict {
    let (mut next, mut accumulator) = (0, 0);
    loop {
        let step = &program[next];
        next += 1;
        let branch = |taken: bool| usize::from(if taken { step.jt } else { step.jf });
        match step.code {
            LOAD_WORD => accumulator = word(call, step.k),
            AND => accumulator &= step.k,
            JUMP => next += step.k as usize,
            JUMP_EQUAL => next += branch(accumulator == step.k),
            JUMP_GREATER => next += branch(accumulator > step.k),
            JUMP_GREATER_OR_EQUAL => next += branch(accumulator >= step.k),
            RETURN => {
                return match step.k {
                    libc::SECCOMP_RET_ALLOW => Verdict::Allowed,
                    libc::SECCOMP_RET_KILL_PROCESS => Verdict::Killed,
                    refused if refused == libc::SECCOMP_RET_ERRNO | libc::ENOSYS as u32 => {
                        Verdict::Refused
                    }
                    other => panic!("the filter returns {other:#x}"),
                };
            }
            other => panic!("the filter uses the instruction {other:#x}"),
        }
    }
}

struct Machine {
    audit: u32,
    program: BpfProgram,
    numbers: &'static [(&'static str, u32)],
}

const ON_X86_64: &[(&str, u32)] = &[
    ("clone", 56),
    ("execveat", 322),
    ("mmap", 9),
    ("mremap", 25),
    ("openat", 257),
    ("getpid", 39),
    ("ioctl", 16),
    ("prctl", 157),
    ("prlimit64", 302),
];

const ON_AARCH64: &[(&str, u32)] = &[
    ("clone", 220),
    ("execveat", 281),
    ("mmap", 222),
    ("mremap", 216),
    ("openat", 56),
    ("getpid", 172),
    ("ioctl", 29),
    ("prctl", 167),
    ("prlimit64", 261),
];

impl Machine {
    fn all() -> [Machine; 2] {
        [
            (TargetArch::x86_64, X86_64, ON_X86_64),
            (TargetArch::aarch64, AARCH64, ON_AARCH64),
        ]
        .map(|(arch, audit, numbers)| Machine {
            audit,
            program: syscalls::filter(arch, IMAGE).unwrap(),
            numbers,
        })
    }

    fn number(&self, name: &str) -> u32 {
        let found = self.numbers.iter().find(|(known, _)| *known == name);
        found.unwrap().1
    }

    fn answer(&self, name: &str, arguments: &[u64]) -> Verdict {
        let mut all = [0; 6];
        all[..arguments.len()].copy_from_slice(arguments);
        verdict(
            &self.program,
            &Call {
                audit: self.audit,
                number: self.number(name),
                arguments: all,
            },
        )
    }
}

#[test]
fn only_a_whole_thread_can_be_cloned() {
    let parts = [
        libc::CLONE_THREAD,
        libc::CLONE_VM,
        libc::CLONE_FS,
        libc::CLONE_FILES,
        libc::CLONE_SIGHAND,
    ];
    let whole: i32 = parts.iter().sum();
    let musl = libc::CLONE_SETTLS | libc::CLONE_SYSVSEM | libc::CLONE_PARENT_SETTID;
    for machine in Machine::all() {
        let clone = |flags: i32| machine.answer("clone", &[flags as u64]);
        assert_eq!(clone(whole), Verdict::Allowed);
        assert_eq!(clone(whole | musl), Verdict::Allowed);
        assert_eq!(clone(libc::SIGCHLD), Verdict::Refused);
        for part in parts {
            assert_eq!(clone((whole | musl) & !part), Verdict::Refused, "{part:#x}");
        }
    }
}

#[test]
fn only_the_launcher_can_execute_its_image() {
    let empty = libc::AT_EMPTY_PATH as u64;
    for machine in Machine::all() {
        let execute = |image: i32, path: u64, flags: u64| {
            machine.answer("execveat", &[image as u64, path, 1, 1, flags])
        };
        assert_eq!(execute(IMAGE, GATE, empty), Verdict::Allowed);
        for (image, path, flags) in [
            (IMAGE + 1, GATE, empty),
            (libc::AT_FDCWD, GATE, empty),
            (IMAGE, GATE + 1, empty),
            (IMAGE, GATE | 1 << 32, empty),
            (IMAGE, ANYWHERE, empty),
            (IMAGE, GATE, 0),
        ] {
            assert_eq!(execute(image, path, flags), Verdict::Refused);
        }
    }
}

#[test]
fn no_mapping_can_land_under_the_floor() {
    let read = libc::PROT_READ as u64;
    let private = libc::MAP_PRIVATE as u64;
    let fixed = private | libc::MAP_FIXED as u64;
    let kept = private | libc::MAP_FIXED_NOREPLACE as u64;
    let down = private | libc::MAP_GROWSDOWN as u64;
    for machine in Machine::all() {
        let map = |address: u64, flags: u64| machine.answer("mmap", &[address, 4096, read, flags]);
        for (address, flags) in [(0, private), (FLOOR, fixed), (ANYWHERE, kept)] {
            assert_eq!(map(address, flags), Verdict::Allowed);
        }
        for (address, flags) in [
            (0, fixed),
            (0, kept),
            (0, down),
            (FLOOR - 1, private),
            (GATE, private),
            (GATE, fixed),
            (ANYWHERE, down),
        ] {
            assert_eq!(map(address, flags), Verdict::Refused);
        }
        for address in [0, ANYWHERE] {
            let executable = [address, 4096, libc::PROT_EXEC as u64, private];
            assert_eq!(machine.answer("mmap", &executable), Verdict::Refused);
        }
        let mv = |flags: i32| machine.answer("mremap", &[ANYWHERE, 4096, 8192, flags as u64, GATE]);
        assert_eq!(mv(libc::MREMAP_MAYMOVE), Verdict::Allowed);
        for chosen in [libc::MREMAP_FIXED, libc::MREMAP_DONTUNMAP] {
            assert_eq!(mv(libc::MREMAP_MAYMOVE | chosen), Verdict::Refused);
        }
    }
}

#[test]
fn a_file_can_only_be_opened_to_read_its_content() {
    let unknown_access = libc::O_WRONLY | libc::O_RDWR;
    for machine in Machine::all() {
        let open = |flags: i32| machine.answer("openat", &[0, ANYWHERE, flags as u64]);
        for flags in [libc::O_RDONLY, libc::O_CLOEXEC, libc::O_NONBLOCK] {
            assert_eq!(open(flags), Verdict::Allowed, "{flags:#o}");
        }
        for flags in [
            libc::O_WRONLY,
            libc::O_RDWR,
            unknown_access,
            libc::O_CREAT,
            libc::O_TRUNC,
            libc::O_PATH,
        ] {
            let flags = flags | libc::O_CLOEXEC;
            assert_eq!(open(flags), Verdict::Refused, "{flags:#o}");
        }
    }
}

#[test]
fn a_shared_call_only_takes_the_arguments_a_driver_needs() {
    const FIONBIO: u64 = 0x5421;
    const FIOASYNC: u64 = 0x5452;
    let table: [(&str, &[u64], &[u64]); 6] = [
        ("ioctl", &[0, FIONBIO], &[0, FIOASYNC]),
        (
            "prctl",
            &[libc::PR_SET_NAME as u64],
            &[libc::PR_SET_PDEATHSIG as u64],
        ),
        (
            "prctl",
            &[libc::PR_GET_NO_NEW_PRIVS as u64],
            &[libc::PR_SET_MM as u64],
        ),
        (
            "prctl",
            &[libc::PR_SET_DUMPABLE as u64, 0],
            &[libc::PR_SET_DUMPABLE as u64, 1],
        ),
        ("prlimit64", &[0], &[1]),
        ("prlimit64", &[0], &[u64::from(std::process::id())]),
    ];
    for machine in Machine::all() {
        for (name, needed, other) in table {
            assert_eq!(machine.answer(name, needed), Verdict::Allowed, "{name}");
            assert_eq!(machine.answer(name, other), Verdict::Refused, "{name}");
        }
    }
}

#[test]
fn the_calls_of_another_machine_never_pass() {
    let [native, foreign] = Machine::all();
    let getpid = |audit: u32, number: u32| Call {
        audit,
        number,
        arguments: [0; 6],
    };
    let number = native.number("getpid");
    let answers = [
        (getpid(X86_64, number), Verdict::Allowed),
        (getpid(X86_64, X32 | number), Verdict::Refused),
        (getpid(I386, 20), Verdict::Killed),
        (getpid(I386, number), Verdict::Killed),
        (getpid(AARCH64, number), Verdict::Killed),
    ];
    for (call, expected) in answers {
        assert_eq!(
            verdict(&native.program, &call),
            expected,
            "{:#x} {:#x}",
            call.audit,
            call.number
        );
    }
    assert_eq!(
        verdict(&foreign.program, &getpid(X86_64, 172)),
        Verdict::Killed
    );
}
