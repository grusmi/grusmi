mod support;

use std::fs;
use std::os::unix::fs::symlink;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

use grusmi_abi::{FenceKind, FileFence, Isolation, LaunchReply, LaunchSpec, Layer};
use grusmi_launcher::fence::{TRIAL, choose};
use grusmi_launcher::inside::{Attempt, Question};
use grusmi_testkit::require;
use support::{denying, eventually, fenced, launch, launcher, spec};
use tempfile::TempDir;

const BOTH: [FenceKind; 2] = [FenceKind::Landlock, FenceKind::MountNamespace];

const NOT_FOUND: Attempt = Err(libc::ENOENT);
const NOT_PERMITTED: Attempt = Err(libc::EACCES);
const READ_ONLY: Attempt = Err(libc::EROFS);

fn available() -> impl Iterator<Item = FenceKind> {
    BOTH.into_iter().filter(|kind| require(*kind))
}

fn hidden(kind: FenceKind) -> Attempt {
    match kind {
        FenceKind::Landlock => NOT_PERMITTED,
        FenceKind::MountNamespace => NOT_FOUND,
    }
}

fn unwritable(kind: FenceKind) -> Attempt {
    match kind {
        FenceKind::Landlock => NOT_PERMITTED,
        FenceKind::MountNamespace => READ_ONLY,
    }
}

fn is(kind: FenceKind, fence: FileFence) -> bool {
    match kind {
        FenceKind::Landlock => matches!(fence, FileFence::Landlock { abi } if abi >= 3),
        FenceKind::MountNamespace => fence == FileFence::MountNamespace,
    }
}

fn with_paths(paths: &[&Path], only: Option<FenceKind>) -> LaunchSpec {
    let mut spec = spec(&launcher());
    spec.paths = paths.iter().map(|path| path.to_path_buf()).collect();
    spec.only = only;
    spec
}

fn data() -> TempDir {
    let dir = TempDir::new().unwrap();
    fs::create_dir(dir.path().join("inner")).unwrap();
    fs::write(dir.path().join("inner/file"), "public").unwrap();
    dir
}

#[test]
fn a_declared_path_can_be_read_and_nothing_else() {
    let declared = data();
    let state = data();
    let environment = PathBuf::from(format!("/proc/{}/environ", std::process::id()));
    fs::read(&environment).unwrap();
    for kind in available() {
        let mut running = launch(&with_paths(&[declared.path()], Some(kind)), &launcher());
        let LaunchReply::Ready { fence } = running.reply else {
            panic!("{kind:?}: {:?}", running.reply);
        };
        assert!(is(kind, fence), "{kind:?}: {fence:?}");
        let inside = running.ask(&Question {
            read: vec![
                declared.path().to_path_buf(),
                declared.path().join("inner"),
                declared.path().join("inner/file"),
                "/etc/passwd".into(),
                environment.clone(),
                state.path().to_path_buf(),
                state.path().join("inner/file"),
                declared.path().join("../..").join("etc/passwd"),
            ],
            ..Question::default()
        });
        assert_eq!(inside.read[..3], [Ok(()), Ok(()), Ok(())], "{kind:?}");
        for (index, attempt) in inside.read[3..].iter().enumerate() {
            assert_eq!(*attempt, hidden(kind), "{kind:?} {index}");
        }
    }
}

#[test]
fn without_declared_paths_even_the_root_is_empty() {
    for kind in available() {
        let inside = fenced(&with_paths(&[], Some(kind))).ask(&Question {
            read: vec!["/".into(), "/proc/self/status".into(), ".".into()],
            write: vec!["/planted".into(), "planted".into()],
            ..Question::default()
        });
        match kind {
            FenceKind::Landlock => assert_eq!(inside.read, vec![NOT_PERMITTED; 3]),
            FenceKind::MountNamespace => {
                assert_eq!(inside.read, vec![Ok(()), NOT_FOUND, Ok(())]);
            }
        }
        assert_eq!(inside.write, vec![unwritable(kind); 2], "{kind:?}");
    }
}

#[test]
fn a_declared_path_cannot_be_written() {
    let declared = data();
    for kind in available() {
        let inside = fenced(&with_paths(&[declared.path()], Some(kind))).ask(&Question {
            write: vec![
                declared.path().join("inner/file"),
                declared.path().join("inner/planted"),
                declared.path().join("planted"),
            ],
            truncate: vec![declared.path().join("inner/file")],
            ..Question::default()
        });
        assert_eq!(inside.write, vec![unwritable(kind); 3], "{kind:?}");
        assert_eq!(inside.truncate, vec![unwritable(kind)], "{kind:?}");
        assert_eq!(
            fs::read_to_string(declared.path().join("inner/file")).unwrap(),
            "public"
        );
    }
}

#[test]
fn a_mount_inside_a_declared_path_is_read_only_too() {
    let planted = PathBuf::from(format!("/dev/shm/grusmi-fence-{}", std::process::id()));
    fs::write(&planted, "mine").unwrap();
    for kind in available() {
        let inside = fenced(&with_paths(&[Path::new("/dev")], Some(kind))).ask(&Question {
            read: vec![planted.clone()],
            write: vec![planted.clone(), planted.with_extension("new")],
            ..Question::default()
        });
        assert_eq!(inside.read, vec![Ok(())], "{kind:?}");
        assert_eq!(inside.write, vec![unwritable(kind); 2], "{kind:?}");
    }
    fs::remove_file(&planted).unwrap();
}

#[test]
fn a_symlink_inside_a_declared_path_does_not_leave_it() {
    let declared = data();
    let state = data();
    symlink(state.path(), declared.path().join("directory")).unwrap();
    symlink("/etc/passwd", declared.path().join("file")).unwrap();
    symlink("inner/file", declared.path().join("local")).unwrap();
    for kind in available() {
        let mut running = launch(&with_paths(&[declared.path()], Some(kind)), &launcher());
        let inside = running.ask(&Question {
            read: vec![
                declared.path().join("directory/inner/file"),
                declared.path().join("file"),
                declared.path().join("local"),
            ],
            ..Question::default()
        });
        assert_eq!(
            inside.read,
            vec![hidden(kind), hidden(kind), Ok(())],
            "{kind:?}"
        );
    }
}

#[test]
fn a_file_and_overlapping_directories_can_be_declared() {
    let declared = data();
    fs::write(declared.path().join("sibling"), "private").unwrap();
    for kind in available() {
        let file = declared.path().join("inner/file");
        let mut running = launch(&with_paths(&[&file], Some(kind)), &launcher());
        let inside = running.ask(&Question {
            read: vec![file.clone(), declared.path().join("sibling")],
            ..Question::default()
        });
        assert_eq!(inside.read, vec![Ok(()), hidden(kind)], "{kind:?}");

        let inner = declared.path().join("inner");
        let paths = [file.as_path(), inner.as_path(), declared.path()];
        let mut running = launch(&with_paths(&paths, Some(kind)), &launcher());
        let inside = running.ask(&Question {
            read: vec![file.clone(), declared.path().join("sibling")],
            ..Question::default()
        });
        assert_eq!(inside.read, vec![Ok(()); 2], "{kind:?}");
    }
}

#[test]
fn a_missing_path_fails_with_its_name() {
    let missing = Path::new("/srv/grusmi/does-not-exist");
    for isolation in [Isolation::Full, Isolation::WithoutFilesystem] {
        for kind in available() {
            let mut spec = with_paths(&[missing], Some(kind));
            spec.isolation = isolation;
            let failure = launch(&spec, &launcher()).failure();
            assert_eq!(failure.layer, Layer::Filesystem, "{kind:?}");
            assert!(
                failure.reason.contains("/srv/grusmi/does-not-exist"),
                "{kind:?}: {}",
                failure.reason
            );
        }
    }
}

#[test]
fn a_declared_path_that_leads_to_the_root_is_refused() {
    let dir = data();
    let direct = dir.path().join("direct");
    let chained = dir.path().join("chained");
    let climbing = dir.path().join("climbing");
    symlink("/", &direct).unwrap();
    symlink(&direct, &chained).unwrap();
    symlink("/usr/..", &climbing).unwrap();
    let process = PathBuf::from("/proc/self/root");
    for kind in available() {
        for path in [&direct, &chained, &climbing, &process] {
            let spec = with_paths(&[&dir.path().join("inner"), path], Some(kind));
            let failure = launch(&spec, &launcher()).failure();
            assert_eq!(failure.layer, Layer::Filesystem);
            assert_eq!(
                failure.reason,
                format!("the declared path {} leads to the root", path.display())
            );
        }
    }
}

#[test]
fn a_declared_link_to_a_folder_can_be_read() {
    let dir = data();
    let link = dir.path().join("link");
    symlink(dir.path().join("inner"), &link).unwrap();
    for kind in available() {
        let inside = fenced(&with_paths(&[&link], Some(kind))).ask(&Question {
            read: vec![link.join("file")],
            ..Question::default()
        });
        assert_eq!(inside.read, [Ok(())], "{kind:?}");
    }
}

#[test]
fn only_an_absolute_and_normal_path_can_be_declared() {
    for path in [
        "/",
        "..",
        "data",
        "/../etc",
        "/etc/../srv",
        "/etc/",
        "//etc",
    ] {
        for isolation in [Isolation::Full, Isolation::WithoutFilesystem] {
            for kind in available() {
                let mut spec = with_paths(&[Path::new(path)], Some(kind));
                spec.isolation = isolation;
                let failure = launch(&spec, &launcher()).failure();
                assert_eq!(failure.layer, Layer::Filesystem, "{path} {kind:?}");
                assert!(failure.reason.contains("absolute"), "{path}: {failure}");
            }
        }
    }
}

const NO_LANDLOCK: (i64, u32) = (libc::SYS_landlock_create_ruleset, libc::EOPNOTSUPP as u32);
const NO_MOUNTS: (i64, u32) = (libc::SYS_mount, libc::EACCES as u32);
const NO_NAMESPACES: (i64, u32) = (libc::SYS_unshare, libc::EPERM as u32);

#[test]
fn without_landlock_the_namespace_is_used() {
    if !require(FenceKind::MountNamespace) {
        return;
    }
    let question = Question {
        read: vec!["/etc/passwd".into()],
        ..Question::default()
    };
    let (reply, inside) = denying(&[NO_LANDLOCK], || {
        let mut running = launch(&with_paths(&[], None), &launcher());
        (running.reply.clone(), running.ask(&question))
    });
    assert_eq!(
        reply,
        LaunchReply::Ready {
            fence: FileFence::MountNamespace
        }
    );
    assert_eq!(inside.read, vec![NOT_FOUND]);
}

#[test]
fn without_mounts_landlock_is_used() {
    if !require(FenceKind::Landlock) {
        return;
    }
    for denied in [NO_MOUNTS, NO_NAMESPACES] {
        let running = denying(&[denied], || launch(&with_paths(&[], None), &launcher()));
        let LaunchReply::Ready { fence } = running.reply else {
            panic!("{:?}", running.reply);
        };
        assert!(is(FenceKind::Landlock, fence), "{fence:?}");
    }
}

#[test]
fn a_host_that_unshares_but_cannot_mount_has_no_namespace() {
    let forced = with_paths(&[], Some(FenceKind::MountNamespace));
    let failure = denying(&[NO_MOUNTS], || launch(&forced, &launcher())).failure();
    assert_eq!(failure.layer, Layer::Filesystem);
    assert!(
        failure.reason.contains("mount namespace"),
        "{}",
        failure.reason
    );
    assert!(failure.reason.contains("os error 13"), "{}", failure.reason);
}

#[test]
fn without_any_fence_a_full_node_never_starts() {
    for denied in [NO_MOUNTS, NO_NAMESPACES] {
        let failure = denying(&[NO_LANDLOCK, denied], || {
            launch(&with_paths(&[], None), &launcher())
        })
        .failure();
        assert_eq!(failure.layer, Layer::Filesystem);
        assert!(failure.reason.contains("landlock"), "{}", failure.reason);
        assert!(failure.reason.contains("os error 95"), "{}", failure.reason);
        assert!(
            failure.reason.contains("mount namespace"),
            "{}",
            failure.reason
        );
    }
}

#[test]
fn without_filesystem_starts_open_and_says_so() {
    let mut open = with_paths(&[], None);
    open.isolation = Isolation::WithoutFilesystem;
    let question = Question {
        read: vec!["/etc/passwd".into()],
        ..Question::default()
    };
    let namespaces = |process: &str| {
        ["uid_map", "mountinfo"].map(|file| {
            let text = fs::read_to_string(format!("/proc/{process}/{file}")).unwrap();
            text.lines().next().map(str::to_owned)
        })
    };
    let own = namespaces("self");
    let no_pivot = (libc::SYS_pivot_root, libc::EPERM as u32);
    for denied in [NO_MOUNTS, NO_NAMESPACES, no_pivot] {
        let (reply, inside, held) = denying(&[NO_LANDLOCK, denied], || {
            let mut running = launch(&open, &launcher());
            let inside = running.ask(&question);
            let held = namespaces(&running.pid().to_string());
            (running.reply.clone(), inside, held)
        });
        assert_eq!(
            reply,
            LaunchReply::Ready {
                fence: FileFence::Open
            }
        );
        assert_eq!(inside.read, vec![Ok(())]);
        assert_eq!(held, own);
    }
}

#[test]
fn without_filesystem_still_uses_the_fence_of_the_host() {
    for kind in available() {
        let mut open = with_paths(&[], Some(kind));
        open.isolation = Isolation::WithoutFilesystem;
        let mut running = launch(&open, &launcher());
        let inside = running.ask(&Question {
            read: vec!["/etc/passwd".into()],
            ..Question::default()
        });
        assert_eq!(inside.read, vec![hidden(kind)], "{kind:?}");
    }
}

#[test]
fn the_choice_prefers_landlock_and_only_opens_when_allowed() {
    let landlock = FileFence::Landlock { abi: 4 };
    let table = [
        (true, true, Isolation::Full, Some(landlock)),
        (true, false, Isolation::Full, Some(landlock)),
        (
            false,
            true,
            Isolation::Full,
            Some(FileFence::MountNamespace),
        ),
        (false, false, Isolation::Full, None),
        (true, true, Isolation::WithoutFilesystem, Some(landlock)),
        (true, false, Isolation::WithoutFilesystem, Some(landlock)),
        (
            false,
            true,
            Isolation::WithoutFilesystem,
            Some(FileFence::MountNamespace),
        ),
        (
            false,
            false,
            Isolation::WithoutFilesystem,
            Some(FileFence::Open),
        ),
    ];
    for (landlock, namespace, isolation, expected) in table {
        let chosen = choose(
            landlock.then_some(4).ok_or_else(|| "no rules".to_owned()),
            || {
                namespace
                    .then_some(())
                    .ok_or_else(|| "no mounts".to_owned())
            },
            isolation,
        );
        match expected {
            Some(fence) => assert_eq!(chosen, Ok(fence)),
            None => {
                let reason = chosen.unwrap_err();
                assert!(reason.contains("no rules"), "{reason}");
                assert!(reason.contains("no mounts"), "{reason}");
            }
        }
    }
}

#[test]
fn an_old_landlock_that_lets_files_be_truncated_is_not_a_fence() {
    for abi in [1, 2] {
        let reason = choose(Ok(abi), || Err("no mounts".to_owned()), Isolation::Full).unwrap_err();
        assert!(reason.contains(&format!("abi {abi}")), "{reason}");
        assert_eq!(
            choose(Ok(abi), || Ok(()), Isolation::Full),
            Ok(FileFence::MountNamespace)
        );
    }
    assert_eq!(
        choose(Ok(3), || panic!("not needed"), Isolation::Full),
        Ok(FileFence::Landlock { abi: 3 })
    );
}

const NO_RULES: (i64, u32) = (libc::SYS_landlock_add_rule, libc::EPERM as u32);
const NO_DOMAIN: (i64, u32) = (libc::SYS_landlock_restrict_self, libc::EPERM as u32);

#[test]
fn a_landlock_that_cannot_be_applied_gives_way_to_the_namespace() {
    if !require(FenceKind::MountNamespace) {
        return;
    }
    let declared = data();
    let question = Question {
        read: vec![declared.path().join("inner/file"), "/etc/passwd".into()],
        ..Question::default()
    };
    for denied in [NO_RULES, NO_DOMAIN] {
        let (reply, inside) = denying(&[denied], || {
            let mut running = launch(&with_paths(&[declared.path()], None), &launcher());
            (running.reply.clone(), running.ask(&question))
        });
        assert_eq!(
            reply,
            LaunchReply::Ready {
                fence: FileFence::MountNamespace
            }
        );
        assert_eq!(inside.read, vec![Ok(()), NOT_FOUND]);
    }
}

#[test]
fn a_landlock_that_cannot_be_applied_is_a_missing_fence() {
    for (isolation, opens) in [
        (Isolation::Full, false),
        (Isolation::WithoutFilesystem, true),
    ] {
        let mut spec = with_paths(&[], None);
        spec.isolation = isolation;
        let mut running = denying(&[NO_DOMAIN, NO_MOUNTS], || launch(&spec, &launcher()));
        if opens {
            let fence = FileFence::Open;
            assert_eq!(running.reply, LaunchReply::Ready { fence });
            continue;
        }
        let reason = running.failure().reason;
        assert!(reason.contains("landlock"), "{reason}");
        assert!(reason.contains("mount namespace"), "{reason}");
    }
}

#[test]
fn a_requested_fence_never_becomes_an_open_one() {
    for (kind, denied) in [
        (FenceKind::Landlock, NO_LANDLOCK),
        (FenceKind::MountNamespace, NO_MOUNTS),
    ] {
        let mut spec = with_paths(&[], Some(kind));
        spec.isolation = Isolation::WithoutFilesystem;
        let failure = denying(&[denied], || launch(&spec, &launcher())).failure();
        assert_eq!(failure.layer, Layer::Filesystem, "{kind:?}: {failure}");
    }
}

#[test]
fn a_declared_path_that_cannot_be_attached_always_aborts_the_launch() {
    let no_clones = (libc::SYS_open_tree, libc::EPERM as u32);
    let declared = data();
    let mut open = with_paths(&[declared.path()], None);
    open.isolation = Isolation::WithoutFilesystem;
    let without_clones = require(FenceKind::MountNamespace).then_some([NO_LANDLOCK, no_clones]);
    for denied in without_clones.into_iter().chain([[NO_RULES, NO_MOUNTS]]) {
        let failure = denying(&denied, || launch(&open, &launcher())).failure();
        assert_eq!(failure.layer, Layer::Filesystem, "{failure}");
        let name = declared.path().to_str().unwrap();
        assert!(failure.reason.contains(name), "{failure}");
    }
}

#[test]
fn a_node_can_declare_more_paths_than_its_driver_can_open() {
    let declared = TempDir::new().unwrap();
    let paths: Vec<PathBuf> = (0..200)
        .map(|index| declared.path().join(index.to_string()))
        .collect();
    for path in &paths {
        fs::write(path, "public").unwrap();
    }
    let named: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
    for kind in available() {
        let mut running = launch(&with_paths(&named, Some(kind)), &launcher());
        let inside = running.ask(&Question {
            read: paths.clone(),
            ..Question::default()
        });
        assert_eq!(inside.read, vec![Ok(()); 200], "{kind:?}");
        assert_eq!(inside.descriptors, vec![0, 1, 2], "{kind:?}");
    }
}

#[test]
fn the_namespace_does_not_untie_a_process_from_its_parent() {
    if !require(FenceKind::MountNamespace) {
        return;
    }
    let mut inside = thread::spawn(|| {
        let mut inside = fenced(&with_paths(&[], Some(FenceKind::MountNamespace)));
        inside.ask(&Question::default());
        assert!(inside.ended().is_none());
        inside
    })
    .join()
    .unwrap();
    eventually("the death of the process", Duration::from_secs(1), || {
        inside
            .ended()
            .is_some_and(|status| status.signal() == Some(libc::SIGKILL))
    });
}

#[test]
fn a_rehearsal_only_serves_its_parent() {
    if !require(FenceKind::MountNamespace) {
        return;
    }
    let own = std::process::id();
    for (parent, serves) in [(own, true), (u32::MAX, false)] {
        let empty = TempDir::new().unwrap();
        let output = Command::new(launcher())
            .arg0(TRIAL)
            .arg(parent.to_string())
            .current_dir(empty.path())
            .output()
            .unwrap();
        let reason = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), serves, "{reason}");
        assert_eq!(reason.contains("parent"), !serves, "{reason}");
    }
}
