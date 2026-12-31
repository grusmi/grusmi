use std::ffi::OsStr;
use std::fs::{self, File, Permissions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use grusmi_devices::{
    CopyError, CopyLimits, CopySize, CopyState, copy_folder, copy_state, remove_copy,
};
use rustix::fs::{CWD, FileType, Mode, OFlags, ioctl_ficlone, mkdirat, mknodat, openat};
use tempfile::TempDir;

const ROOMY: CopyLimits = CopyLimits {
    max_bytes: 1 << 30,
    max_files: 100_000,
};

struct Bench {
    dir: TempDir,
}

impl Bench {
    fn new() -> Bench {
        let dir = TempDir::new().unwrap();
        fs::create_dir(dir.path().join("source")).unwrap();
        fs::create_dir(dir.path().join("copies")).unwrap();
        Bench { dir }
    }

    fn source(&self, path: &str) -> PathBuf {
        self.dir.path().join("source").join(path)
    }

    fn copies(&self, path: &str) -> PathBuf {
        self.dir.path().join("copies").join(path)
    }

    fn write(&self, path: &str, content: &str, mode: u32) {
        let path = self.source(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        set_mode(&path, mode);
    }

    fn node(&self, path: &str, kind: FileType) {
        mknodat(CWD, self.source(path), kind, Mode::RUSR, 0).unwrap();
    }

    fn copy(&self, limits: CopyLimits) -> Result<CopySize, CopyError> {
        let source = File::open(self.source("")).unwrap();
        copy_folder(source, self.opened_copies(), "work", limits)
    }

    fn state(&self) -> CopyState {
        copy_state(self.opened_copies(), "work").unwrap()
    }

    fn opened_copies(&self) -> File {
        File::open(self.copies("")).unwrap()
    }

    fn left_behind(&self) -> Vec<String> {
        fs::read_dir(self.copies(""))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

fn mode_of(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

fn special(path: &str, kind: &'static str) -> CopyError {
    CopyError::Special {
        path: path.to_owned(),
        kind,
    }
}

#[test]
fn files_folders_and_permissions_arrive_whole() {
    let bench = Bench::new();
    bench.write("run.sh", "#!/bin/sh\n", 0o755);
    bench.write("secret/key.txt", "key", 0o600);
    bench.write("sealed/deep/a.txt", "sealed", 0o444);
    bench.write("empty.txt", "", 0o640);
    fs::create_dir(bench.source("bare")).unwrap();
    set_mode(&bench.source("sealed"), 0o555);
    set_mode(&bench.source(""), 0o750);

    let size = bench.copy(ROOMY).unwrap();

    assert_eq!(
        size,
        CopySize {
            bytes: 19,
            files: 8
        }
    );
    assert_eq!(
        fs::read_to_string(bench.copies("work/run.sh")).unwrap(),
        "#!/bin/sh\n"
    );
    assert_eq!(
        fs::read_to_string(bench.copies("work/sealed/deep/a.txt")).unwrap(),
        "sealed"
    );
    for (path, mode) in [
        ("work", 0o750),
        ("work/run.sh", 0o755),
        ("work/secret/key.txt", 0o600),
        ("work/sealed", 0o555),
        ("work/sealed/deep/a.txt", 0o444),
        ("work/empty.txt", 0o640),
    ] {
        assert_eq!(mode_of(&bench.copies(path)), mode, "{path}");
    }
    assert!(bench.copies("work/bare").is_dir());
    assert_eq!(bench.left_behind(), ["work"]);
    assert_eq!(bench.state(), CopyState::Finished);
    set_mode(&bench.source("sealed"), 0o755);
    set_mode(&bench.copies("work/sealed"), 0o755);
}

#[test]
fn a_copy_is_apart_from_its_origin() {
    let bench = Bench::new();
    bench.write("a.txt", "first", 0o644);
    bench.copy(ROOMY).unwrap();
    fs::write(bench.copies("work/a.txt"), "changed").unwrap();
    assert_eq!(fs::read_to_string(bench.source("a.txt")).unwrap(), "first");
}

#[test]
fn a_program_that_runs_as_its_owner_loses_that() {
    let bench = Bench::new();
    bench.write("tool", "x", 0o6755);
    bench.copy(ROOMY).unwrap();
    assert_eq!(mode_of(&bench.copies("work/tool")), 0o755);
}

#[test]
fn links_are_copied_as_links_and_never_followed() {
    let bench = Bench::new();
    let outside = bench.dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret.txt"), "secret").unwrap();
    let outside = outside.to_str().unwrap();
    let targets = [
        ("absolute", outside),
        ("above", "../outside/secret.txt"),
        ("dangling", "nowhere\nat all"),
        ("password", "/etc/passwd"),
    ];
    for (name, target) in targets {
        symlink(target, bench.source(name)).unwrap();
    }
    let size = bench.copy(ROOMY).unwrap();
    assert_eq!(size, CopySize { bytes: 0, files: 4 });
    for (name, target) in targets {
        assert_eq!(
            fs::read_link(bench.copies("work").join(name)).unwrap(),
            Path::new(target)
        );
    }
}

#[test]
fn a_socket_or_a_pipe_is_refused_by_name() {
    let bench = Bench::new();
    bench.write("a.txt", "a", 0o644);
    fs::create_dir(bench.source("run")).unwrap();
    bench.node("run/queue", FileType::Fifo);
    let error = bench.copy(ROOMY).unwrap_err();
    assert_eq!(error, special("run/queue", "pipe"));
    assert_eq!(
        error.to_string(),
        "`run/queue` is a pipe, which cannot be copied"
    );
    fs::remove_file(bench.source("run/queue")).unwrap();

    bench.node("s", FileType::Socket);
    assert_eq!(bench.copy(ROOMY), Err(special("s", "socket")));
    assert_eq!(bench.left_behind(), Vec::<String>::new());
    assert_eq!(bench.state(), CopyState::Missing);
}

#[test]
fn a_file_with_more_than_one_name_is_refused_by_name() {
    let bench = Bench::new();
    let outside = bench.dir.path().join("secret.txt");
    fs::write(&outside, "secret").unwrap();
    fs::create_dir(bench.source("notes")).unwrap();
    fs::hard_link(&outside, bench.source("notes/a.txt")).unwrap();
    let error = bench.copy(ROOMY).unwrap_err();
    assert_eq!(
        error,
        CopyError::HardLink {
            path: "notes/a.txt".to_owned()
        }
    );
    assert_eq!(
        error.to_string(),
        "`notes/a.txt` is a hard link, whose other names may be outside the folder, \
         so it cannot be copied"
    );
    assert_eq!(bench.left_behind(), Vec::<String>::new());
    fs::remove_file(outside).unwrap();
    assert_eq!(bench.copy(ROOMY).unwrap().files, 2);
}

#[test]
fn a_finished_copy_is_removed_with_what_is_closed_inside() {
    let bench = Bench::new();
    let outside = bench.dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("kept.txt"), "kept").unwrap();
    set_mode(&outside, 0o755);
    bench.write("sealed/inner/a.txt", "a", 0o444);
    bench.write("sealed/inner/deep/b.txt", "b", 0o400);
    bench.write("moved-1/moved-2/c.txt", "c", 0o400);
    bench.write("moved-2", "a file", 0o400);
    symlink(&outside, bench.source("sealed/link")).unwrap();
    bench.copy(ROOMY).unwrap();
    for (path, mode) in [
        ("work/sealed/inner/deep", 0o000),
        ("work/sealed/inner", 0o555),
        ("work/sealed", 0o555),
        ("work", 0o555),
    ] {
        set_mode(&bench.copies(path), mode);
    }
    fs::create_dir(bench.copies("other")).unwrap();

    assert_eq!(remove_copy(bench.opened_copies(), "work"), Ok(()));

    assert_eq!(bench.state(), CopyState::Missing);
    assert_eq!(bench.left_behind(), ["other"]);
    assert!(outside.join("kept.txt").exists());
    assert_eq!(mode_of(&outside), 0o755);
    assert!(bench.source("sealed/inner/a.txt").exists());
}

#[test]
fn removing_a_copy_that_is_not_there_is_no_error() {
    let bench = Bench::new();
    assert_eq!(remove_copy(bench.opened_copies(), "work"), Ok(()));
}

#[test]
fn an_unfinished_copy_is_removed_too() {
    let bench = Bench::new();
    fs::create_dir(bench.copies("work")).unwrap();
    fs::create_dir_all(bench.copies(".work.unfinished/inner")).unwrap();
    assert_eq!(remove_copy(bench.opened_copies(), "work"), Ok(()));
    assert_eq!(bench.left_behind(), Vec::<String>::new());
}

#[test]
fn only_a_folder_with_a_good_name_is_removed() {
    let bench = Bench::new();
    fs::write(bench.dir.path().join("x"), "kept").unwrap();
    for name in ["", ".", "..", "../x", "a/b", ".hidden"] {
        assert_eq!(
            remove_copy(bench.opened_copies(), name),
            Err(CopyError::BadName {
                name: name.to_owned()
            })
        );
    }
    symlink(bench.source(""), bench.copies("work")).unwrap();
    let error = remove_copy(bench.opened_copies(), "work").unwrap_err();
    assert_eq!(
        error.to_string(),
        "cannot remove the copy `work`: it is not a folder"
    );
    assert_eq!(bench.left_behind(), ["work"]);
    assert!(bench.dir.path().join("x").exists());
}

#[test]
fn a_copy_that_became_very_deep_can_still_be_removed() {
    let bench = Bench::new();
    let mut folder = bench.opened_copies();
    mkdirat(&folder, "work", Mode::RWXU).unwrap();
    folder = openat(&folder, "work", OFlags::DIRECTORY, Mode::empty())
        .unwrap()
        .into();
    for _ in 0..20_000 {
        mkdirat(&folder, "d", Mode::RWXU).unwrap();
        folder = openat(&folder, "d", OFlags::DIRECTORY, Mode::empty())
            .unwrap()
            .into();
    }
    drop(folder);
    assert_eq!(remove_copy(bench.opened_copies(), "work"), Ok(()));
    assert_eq!(bench.left_behind(), Vec::<String>::new());
}

#[test]
fn a_device_is_refused_by_name() {
    let bench = Bench::new();
    let devices = File::open("/dev").unwrap();
    let error = copy_folder(devices, bench.opened_copies(), "work", ROOMY).unwrap_err();
    assert!(
        matches!(error, CopyError::Special { kind: "device", .. }),
        "{error}"
    );
}

#[test]
fn the_limit_of_files_counts_every_entry() {
    let bench = Bench::new();
    bench.write("one/a.txt", "a", 0o644);
    fs::create_dir(bench.source("two")).unwrap();
    symlink("a.txt", bench.source("link")).unwrap();
    let limited = |max_files| CopyLimits { max_files, ..ROOMY };
    assert_eq!(
        bench.copy(limited(3)),
        Err(CopyError::TooManyFiles { limit: 3 })
    );
    assert_eq!(bench.left_behind(), Vec::<String>::new());
    assert_eq!(bench.copy(limited(4)).unwrap().files, 4);
}

#[test]
fn the_limit_of_bytes_covers_all_the_files_together() {
    let bench = Bench::new();
    bench.write("a.txt", "12345", 0o644);
    bench.write("b.txt", "12345", 0o644);
    let limited = |max_bytes| CopyLimits { max_bytes, ..ROOMY };
    assert_eq!(
        bench.copy(limited(9)),
        Err(CopyError::TooManyBytes { limit: 9 })
    );
    assert_eq!(bench.left_behind(), Vec::<String>::new());
    assert_eq!(bench.copy(limited(10)).unwrap().bytes, 10);
}

#[test]
fn a_file_of_holes_counts_whole() {
    let bench = Bench::new();
    File::create(bench.source("disk.img"))
        .unwrap()
        .set_len(1 << 40)
        .unwrap();
    assert_eq!(
        bench.copy(ROOMY),
        Err(CopyError::TooManyBytes {
            limit: ROOMY.max_bytes
        })
    );
}

#[test]
fn a_file_whose_size_is_not_known_ahead_is_held_to_the_limit() {
    let bench = Bench::new();
    let processor = File::open("/proc/sys/kernel/random").unwrap();
    let limits = CopyLimits {
        max_bytes: 8,
        ..ROOMY
    };
    assert_eq!(
        copy_folder(processor, bench.opened_copies(), "work", limits),
        Err(CopyError::TooManyBytes { limit: 8 })
    );
}

#[test]
fn an_unfinished_copy_is_recognised_and_done_again() {
    let bench = Bench::new();
    bench.write("a.txt", "whole", 0o644);
    bench.copy(ROOMY).unwrap();
    let unfinished = bench.copies(".work.unfinished");
    fs::rename(bench.copies("work"), &unfinished).unwrap();
    fs::write(unfinished.join("a.txt"), "ha").unwrap();
    fs::create_dir_all(unfinished.join("old/sealed")).unwrap();
    fs::write(unfinished.join("old/sealed/b.txt"), "old").unwrap();
    set_mode(&unfinished.join("old/sealed"), 0o000);
    set_mode(&unfinished.join("old"), 0o555);
    let outside = bench.dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("kept.txt"), "kept").unwrap();
    symlink(&outside, unfinished.join("link")).unwrap();
    assert_eq!(bench.state(), CopyState::Unfinished);

    bench.copy(ROOMY).unwrap();

    assert_eq!(bench.state(), CopyState::Finished);
    assert_eq!(bench.left_behind(), ["work"]);
    assert_eq!(
        fs::read_to_string(bench.copies("work/a.txt")).unwrap(),
        "whole"
    );
    assert!(!bench.copies("work/old").exists());
    assert!(outside.join("kept.txt").exists());
}

#[test]
fn a_finished_copy_is_never_written_over() {
    let bench = Bench::new();
    bench.write("a.txt", "first", 0o644);
    bench.copy(ROOMY).unwrap();
    fs::write(bench.copies("work/a.txt"), "work done").unwrap();
    assert_eq!(
        bench.copy(ROOMY),
        Err(CopyError::AlreadyCopied {
            name: "work".to_owned()
        })
    );
    assert_eq!(
        fs::read_to_string(bench.copies("work/a.txt")).unwrap(),
        "work done"
    );
}

#[test]
fn a_link_in_the_place_of_a_copy_is_not_a_copy() {
    let bench = Bench::new();
    symlink(bench.source(""), bench.copies("work")).unwrap();
    let refused = CopyError::Failed {
        path: "work".to_owned(),
        reason: "it is not a folder".to_owned(),
    };
    assert_eq!(
        copy_state(bench.opened_copies(), "work"),
        Err(refused.clone())
    );
    assert_eq!(bench.copy(ROOMY), Err(refused));
}

#[test]
fn a_failure_halfway_leaves_nothing_and_can_be_tried_again() {
    let bench = Bench::new();
    bench.write("a.txt", "a", 0o644);
    bench.write("b/closed.txt", "b", 0o000);
    let error = bench.copy(ROOMY).unwrap_err();
    assert_eq!(
        error.to_string(),
        "cannot copy `b/closed.txt`: Permission denied (os error 13)"
    );
    assert_eq!(bench.left_behind(), Vec::<String>::new());
    set_mode(&bench.source("b/closed.txt"), 0o644);
    assert_eq!(bench.copy(ROOMY).unwrap().files, 3);
}

#[test]
fn a_name_that_leaves_the_folder_of_copies_is_refused() {
    let bench = Bench::new();
    for name in ["", ".", "..", "../x", "a/b", ".hidden", "a\0b"] {
        let refused = CopyError::BadName {
            name: name.escape_debug().to_string(),
        };
        let source = File::open(bench.source("")).unwrap();
        assert_eq!(
            copy_folder(source, bench.opened_copies(), name, ROOMY),
            Err(refused.clone())
        );
        assert_eq!(copy_state(bench.opened_copies(), name), Err(refused));
    }
}

#[test]
fn a_folder_that_holds_its_own_copy_is_refused() {
    let bench = Bench::new();
    fs::create_dir_all(bench.source("state/copies")).unwrap();
    let copies = File::open(bench.source("state/copies")).unwrap();
    let source = File::open(bench.source("")).unwrap();
    assert_eq!(
        copy_folder(source, &copies, "work", ROOMY),
        Err(CopyError::HoldsTheCopy {
            path: "state/copies/.work.unfinished".to_owned()
        })
    );
    assert_eq!(copy_state(&copies, "work"), Ok(CopyState::Missing));
}

#[test]
fn a_folder_too_deep_is_refused() {
    let bench = Bench::new();
    let deep = |folders: usize| vec!["d"; folders].join("/");
    fs::create_dir_all(bench.source(&deep(128))).unwrap();
    assert_eq!(bench.copy(ROOMY).unwrap().files, 128);
    fs::remove_dir_all(bench.copies("work")).unwrap();
    fs::create_dir_all(bench.source(&deep(129))).unwrap();
    assert_eq!(
        bench.copy(ROOMY),
        Err(CopyError::TooDeep { path: deep(129) })
    );
}

#[test]
fn any_name_a_disk_allows_is_copied_and_shown_on_one_line() {
    let bench = Bench::new();
    let names: [&[u8]; 4] = [
        b"two\nlines",
        b"-dash \"quoted\"",
        b"latin\xf1",
        "año".as_bytes(),
    ];
    for name in names {
        fs::write(bench.source("").join(OsStr::from_bytes(name)), name).unwrap();
    }
    bench.copy(ROOMY).unwrap();
    for name in names {
        let copied = bench.copies("work").join(OsStr::from_bytes(name));
        assert_eq!(fs::read(copied).unwrap(), name);
    }
    fs::remove_dir_all(bench.copies("work")).unwrap();
    bench.node("a\n`b", FileType::Socket);
    assert_eq!(bench.copy(ROOMY), Err(special("a\\n`b", "socket")));
}

#[test]
fn a_disk_that_can_share_the_content_does() {
    let bench = Bench::new();
    bench.write("big.bin", &"0123456789abcdef".repeat(1 << 16), 0o644);
    let source = File::open(bench.source("big.bin")).unwrap();
    source.sync_all().unwrap();
    let probe = File::create(bench.dir.path().join("probe")).unwrap();
    if ioctl_ficlone(&probe, &source).is_err() {
        eprintln!("this disk cannot share content");
        return;
    }
    drop(probe);
    fs::remove_file(bench.dir.path().join("probe")).unwrap();
    bench.copy(ROOMY).unwrap();
    let extents = Command::new("filefrag")
        .arg("-v")
        .arg(bench.copies("work/big.bin"))
        .output()
        .unwrap();
    let extents = String::from_utf8(extents.stdout).unwrap();
    assert!(extents.contains("shared"), "{extents}");
}
