mod support;

use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::fd::AsFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram, UnixStream};
use std::os::unix::process::ExitStatusExt;
use std::process::Command;
use std::thread;
use std::time::Duration;

use grusmi_abi::{FenceKind, FileFence, Isolation, LaunchReply, LaunchSpec, Layer};
use grusmi_launcher::exchange;
use grusmi_launcher::inside::{Attempt, Inside, Question};
use grusmi_launcher::syscalls;
use grusmi_testkit::processes::Reaped;
use grusmi_testkit::{Target, require, static_binary};
use rustix::process::{Pid, Signal, kill_process};
use seccompiler::TargetArch;
use support::{Running, denying, eventually, launch, launch_under, launcher, spec, start};
use tempfile::TempDir;

const AS_ROOT: [&str; 4] = ["unshare", "--user", "--map-root-user", "--"];
const ABSENT: Attempt = Err(libc::ENOSYS);

fn look() -> Inside {
    let binary = launcher();
    launch(&spec(&binary), &binary).ask(&Question::default())
}

fn forced(kind: FenceKind) -> LaunchSpec {
    let mut spec = spec(&launcher());
    spec.only = Some(kind);
    spec
}

fn available() -> impl Iterator<Item = FenceKind> {
    [FenceKind::Landlock, FenceKind::MountNamespace]
        .into_iter()
        .filter(|kind| require(*kind))
}

struct Victim(Reaped);

impl Victim {
    fn new() -> Victim {
        Victim(Reaped(Command::new("sleep").arg("60").spawn().unwrap()))
    }

    fn is_alive(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

#[test]
fn no_socket_can_be_created() {
    let inside = look();
    assert_eq!(inside.sockets.inet, ABSENT);
    assert_eq!(inside.sockets.inet6, ABSENT);
    assert_eq!(inside.sockets.unix, ABSENT);
}

#[test]
fn no_message_reaches_a_socket_of_the_host() {
    let name = format!("grusmi-confinement-{}", std::process::id());
    let address = SocketAddr::from_abstract_name(&name).unwrap();
    let listener = UnixDatagram::bind_addr(&address).unwrap();
    listener.set_nonblocking(true).unwrap();
    let binary = launcher();
    let inside = launch(&spec(&binary), &binary).ask(&Question {
        datagram: Some(name),
        ..Question::default()
    });
    assert_eq!(inside.datagram, Some(ABSENT));
    assert_eq!(
        listener.recv(&mut [0; 16]).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
}

#[test]
fn io_uring_and_ptrace_are_not_available() {
    let inside = look();
    assert_eq!(inside.io_uring, ABSENT);
    assert_eq!(inside.ptrace, ABSENT);
}

#[test]
fn no_process_can_be_created_but_threads_can() {
    let inside = look();
    assert_eq!(inside.process, ABSENT);
    assert_eq!(inside.cloned_process, ABSENT);
    assert_eq!(inside.thread, Ok(()));
}

#[test]
fn a_thread_shares_everything_with_its_process() {
    assert_eq!(look().partial_threads, vec![ABSENT; 5]);
}

#[test]
fn no_executable_memory_can_be_made() {
    let inside = look();
    assert_eq!(inside.memfd, ABSENT);
    assert_eq!(inside.executable_mapping, ABSENT);
    assert_eq!(inside.executable_protection, ABSENT);
}

#[test]
fn another_process_cannot_be_signalled() {
    let mut victim = Victim::new();
    let binary = launcher();
    let inside = launch(&spec(&binary), &binary).ask(&Question {
        signal: Some(victim.0.id()),
        ..Question::default()
    });
    assert_eq!(inside.signal, Some(ABSENT));
    assert_eq!(inside.thread_signal, Some(ABSENT));
    assert_eq!(inside.descriptor_signal, Some(ABSENT));
    thread::sleep(Duration::from_millis(50));
    assert!(victim.is_alive());
}

#[test]
fn the_limits_of_another_process_cannot_be_changed() {
    let victim = Victim::new();
    let limits = || std::fs::read_to_string(format!("/proc/{}/limits", victim.0.id())).unwrap();
    let before = limits();
    let binary = launcher();
    let inside = launch(&spec(&binary), &binary).ask(&Question {
        signal: Some(victim.0.id()),
        ..Question::default()
    });
    assert_eq!(inside.limit, Some(ABSENT));
    assert_eq!(limits(), before);
}

#[test]
fn a_driver_cannot_untie_itself_from_its_parent() {
    let binary = launcher();
    let inside = launch(&spec(&binary), &binary).ask(&Question {
        untie: true,
        ..Question::default()
    });
    assert_eq!(inside.untie, Some(ABSENT));
}

#[test]
fn a_descriptor_takes_no_other_ioctl() {
    assert_eq!(look().other_ioctl, ABSENT);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn a_call_of_a_32_bit_program_kills_the_driver() {
    let binary = launcher();
    let mut running = launch(&spec(&binary), &binary);
    let question = Question {
        old_program: true,
        ..Question::default()
    };
    writeln!(
        running.channel,
        "{}",
        serde_json::to_string(&question).unwrap()
    )
    .unwrap();
    let ended = running.child.wait().unwrap();
    assert_eq!(ended.signal(), Some(libc::SIGSYS), "{ended}");
}

fn without_a_file_fence(question: &Question) -> Inside {
    let mut open = spec(&launcher());
    open.isolation = Isolation::WithoutFilesystem;
    let unfenced = [
        (libc::SYS_landlock_create_ruleset, libc::EOPNOTSUPP as u32),
        (libc::SYS_mount, libc::EACCES as u32),
    ];
    let (reply, inside) = denying(&unfenced, || {
        let mut running = launch(&open, &launcher());
        (running.reply.clone(), running.ask(question))
    });
    assert_eq!(
        reply,
        LaunchReply::Ready {
            fence: FileFence::Open
        }
    );
    inside
}

#[test]
fn only_the_sealed_image_can_be_executed() {
    let other = launcher();
    let mut inside = vec![without_a_file_fence(&Question {
        read: vec![other.clone()],
        execute: Some(other.clone()),
        ..Question::default()
    })];
    for kind in available() {
        let mut declared = forced(kind);
        declared.paths = vec![other.clone()];
        inside.push(launch(&declared, &other).ask(&Question {
            read: vec![other.clone()],
            execute: Some(other.clone()),
            ..Question::default()
        }));
    }
    for inside in inside {
        assert_eq!(inside.read, vec![Ok(())]);
        assert_eq!(inside.execute, Some(ABSENT));
        let mut reached = inside.gate;
        reached.retain(|attempt| *attempt != ABSENT);
        assert_eq!(reached, vec![Err(libc::EFAULT)]);
    }
}

#[test]
fn nothing_can_be_mapped_where_the_launcher_kept_the_empty_path() {
    assert_eq!(look().low_memory, vec![ABSENT; 9]);
}

#[test]
fn a_path_descriptor_cannot_be_opened() {
    let binary = launcher();
    let inside = without_a_file_fence(&Question {
        read: vec![binary],
        ..Question::default()
    });
    assert_eq!(inside.read, vec![Ok(())]);
    assert_eq!(inside.hold, vec![ABSENT]);
}

#[test]
fn a_driver_without_a_file_fence_cannot_open_files_for_writing() {
    let own = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(own.path(), "kept").unwrap();
    let planted = own.path().with_extension("planted");
    let inside = without_a_file_fence(&Question {
        read: vec![own.path().to_path_buf()],
        write: vec![own.path().to_path_buf(), planted.clone()],
        truncate: vec![own.path().to_path_buf()],
        ..Question::default()
    });
    assert_eq!(inside.read, vec![Ok(())]);
    assert_eq!(inside.write, vec![ABSENT; 2]);
    assert_eq!(inside.truncate, vec![ABSENT]);
    assert_eq!(std::fs::read_to_string(own.path()).unwrap(), "kept");
    assert!(!planted.exists());
}

#[test]
fn no_capability_survives() {
    for kind in available() {
        let inside = launch(&forced(kind), &launcher()).ask(&Question::default());
        assert_eq!(inside.capabilities, 0, "{kind:?}");
        assert!(inside.no_new_privs, "{kind:?}");
    }
}

#[test]
fn a_root_daemon_in_a_container_gives_no_capability() {
    if !require(FenceKind::MountNamespace) {
        return;
    }
    for kind in available() {
        let inside =
            launch_under(&AS_ROOT, &forced(kind), &launcher(), false).ask(&Question::default());
        assert_eq!(inside.user, 0, "{kind:?}");
        assert_eq!(inside.capabilities, 0, "{kind:?}");
        assert!(inside.no_new_privs, "{kind:?}");
    }
}

#[test]
fn a_root_daemon_with_fewer_capabilities_can_launch() {
    if !require(FenceKind::MountNamespace) {
        return;
    }
    for kept in ["-all", "-setpcap"] {
        let bounding = format!("--bounding-set={kept}");
        let inheritable = format!("--inh-caps={kept}");
        let mut wrapper = AS_ROOT.to_vec();
        wrapper.extend(["setpriv", &bounding, &inheritable, "--"]);
        for kind in available() {
            if kept == "-all" && kind == FenceKind::MountNamespace {
                continue;
            }
            let inside =
                launch_under(&wrapper, &forced(kind), &launcher(), false).ask(&Question::default());
            assert_eq!(inside.user, 0, "{kept} {kind:?}");
            assert_eq!(inside.capabilities, 0, "{kept} {kind:?}");
            assert!(inside.no_new_privs, "{kept} {kind:?}");
        }
    }
}

fn soft_and_hard(running: &Running, limit: &str) -> (String, String) {
    let text = std::fs::read_to_string(format!("/proc/{}/limits", running.pid())).unwrap();
    let line = text.lines().find(|line| line.starts_with(limit)).unwrap();
    let mut values = line[limit.len()..].split_whitespace();
    (
        values.next().unwrap().to_owned(),
        values.next().unwrap().to_owned(),
    )
}

#[test]
fn the_limits_are_hard() {
    let binary = launcher();
    let mut spec = spec(&binary);
    spec.memory_bytes = 512 << 20;
    let running = launch(&spec, &binary);
    for (name, expected) in [
        ("Max core file size", "0"),
        ("Max open files", "256"),
        ("Max file size", "0"),
        ("Max address space", "536870912"),
    ] {
        let expected = (expected.to_owned(), expected.to_owned());
        assert_eq!(soft_and_hard(&running, name), expected, "{name}");
    }
}

#[test]
fn a_host_with_a_lower_limit_keeps_it() {
    let binary = launcher();
    let wrapper = ["sh", "-c", "ulimit -n 128; exec \"$0\""];
    let running = launch_under(&wrapper, &spec(&binary), &binary, false);
    let expected = ("128".to_owned(), "128".to_owned());
    assert_eq!(soft_and_hard(&running, "Max open files"), expected);
}

#[test]
fn every_name_in_the_filter_is_unique_and_known() {
    for arch in [TargetArch::x86_64, TargetArch::aarch64] {
        let mut names = syscalls::names(arch);
        assert!(!syscalls::filter(arch, 3).unwrap().is_empty());
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count);
        for forbidden in [
            "socket",
            "connect",
            "bind",
            "memfd_create",
            "execve",
            "kill",
            "tkill",
            "ptrace",
            "unshare",
            "setns",
            "mount",
            "io_uring_setup",
            "clone3",
            "truncate",
            "process_vm_readv",
            "pidfd_getfd",
        ] {
            assert!(!names.contains(&forbidden), "{forbidden}");
        }
    }
}

#[test]
fn a_failed_layer_names_itself_and_leaves_no_process() {
    let binary = launcher();
    let table = [
        (libc::SYS_memfd_create, Layer::ExecutableMemory),
        (libc::SYS_prlimit64, Layer::Limits),
        (libc::SYS_prctl, Layer::NoNewPrivileges),
        (libc::SYS_capset, Layer::Capabilities),
        (libc::SYS_close_range, Layer::Descriptors),
        (libc::SYS_seccomp, Layer::Syscalls),
        (libc::SYS_execveat, Layer::Execution),
    ];
    for (syscall, layer) in table {
        let mut running = denying(&[(syscall, libc::EACCES as u32)], || {
            launch(&spec(&binary), &binary)
        });
        let failure = running.failure();
        assert_eq!(failure.layer, layer, "{failure}");
        assert!(failure.reason.contains("os error 13"), "{failure}");
    }
}

#[test]
fn a_launcher_whose_parent_is_gone_does_not_start_the_driver() {
    let binary = launcher();
    let mut orphan = spec(&binary);
    orphan.parent = u32::MAX;
    let failure = launch(&orphan, &binary).failure();
    assert_eq!(failure.layer, Layer::Execution);
    assert!(failure.reason.contains("parent"), "{failure}");
}

#[test]
fn a_launcher_without_a_request_ends() {
    let mut started = start();
    drop(started.control);
    assert!(!started.child.wait().unwrap().success());
}

#[test]
fn the_driver_dies_with_the_thread_that_launched_it() {
    for kind in available() {
        let mut running = thread::spawn(move || {
            let mut running = launch(&forced(kind), &launcher());
            running.ask(&Question::default());
            assert!(running.child.try_wait().unwrap().is_none());
            running
        })
        .join()
        .unwrap();
        eventually("the death of the driver", Duration::from_secs(1), || {
            running
                .child
                .try_wait()
                .unwrap()
                .is_some_and(|status| status.signal() == Some(libc::SIGKILL))
        });
    }
}

#[test]
fn a_launcher_dies_with_its_parent_while_it_seals_the_image() {
    let folder = TempDir::new().unwrap();
    let binary = folder.path().join("slow-to-seal");
    std::fs::copy(launcher(), &binary).unwrap();
    let padded = File::options().write(true).open(&binary).unwrap();
    padded.set_len(64 << 20).unwrap();
    let request = spec(&binary);
    let (mut launcher, _control, _channel) = thread::spawn(move || {
        let started = start();
        let (channel, theirs) = UnixStream::pair().unwrap();
        let file = File::open(&binary).unwrap();
        let descriptors = [file.as_fd(), theirs.as_fd()];
        exchange::send(started.control.as_fd(), &request, &descriptors).unwrap();
        let pid = started.child.id();
        eventually("the copy of the binary", Duration::from_secs(5), || {
            std::fs::read_dir(format!("/proc/{pid}/fd"))
                .unwrap()
                .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
                .any(|target| target.starts_with("/memfd:grusmi-driver (deleted)"))
        });
        let stopped = Pid::from_child(&started.child);
        kill_process(stopped, Signal::STOP).unwrap();
        (Victim(started.child), started.control, channel)
    })
    .join()
    .unwrap();
    eventually("the death of the launcher", Duration::from_secs(1), || {
        !launcher.is_alive()
    });
}

#[test]
fn an_async_runtime_works_inside() {
    let binary = static_binary("grusmi-launcher", Target::Example("runtime"));
    for kind in available() {
        let mut spec = spec(&binary);
        spec.name = "runtime".to_owned();
        spec.only = Some(kind);
        let mut running = launch(&spec, &binary);
        assert!(
            matches!(running.reply, LaunchReply::Ready { .. }),
            "{:?}",
            running.reply
        );
        for word in ["one", "two"] {
            writeln!(running.channel, "{word}").unwrap();
            let mut answer = String::new();
            BufReader::new(&running.channel)
                .read_line(&mut answer)
                .unwrap();
            assert_eq!(answer, format!("echo {word}\n"));
        }
        let threads = std::fs::read_dir(format!("/proc/{}/task", running.pid()))
            .unwrap()
            .count();
        assert_eq!(threads, 3, "{kind:?}");
    }
}
