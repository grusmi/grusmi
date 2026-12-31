use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use std::{fs, panic, thread};

use grusmi_testkit::processes::{Reaped, waits, waits_for};
use tempfile::TempDir;

fn eventually(holds: impl Fn() -> bool) -> bool {
    let limit = Instant::now() + Duration::from_secs(10);
    while !holds() {
        if Instant::now() > limit {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
    true
}

fn waiting(script: &str) -> Reaped {
    Reaped(Command::new("sh").arg("-c").arg(script).spawn().unwrap())
}

fn is_running(process: &mut Reaped) -> bool {
    process.try_wait().unwrap().is_none()
}

fn ends(mut process: Reaped) {
    let limit = Instant::now() + Duration::from_secs(10);
    while is_running(&mut process) {
        assert!(Instant::now() < limit, "it still waits");
        thread::sleep(Duration::from_millis(10));
    }
}

fn is_there(pid: &str) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| stat.split_whitespace().nth(2) != Some("Z"))
}

#[test]
fn a_wait_ends_with_its_file_or_with_its_folder() {
    for ending in ["file", "folder"] {
        let folder = TempDir::new().unwrap();
        let script = waits_for(folder.path().to_str().unwrap(), "go");
        let mut process = waiting(&script);
        thread::sleep(Duration::from_millis(100));
        assert!(is_running(&mut process), "{ending}");
        if ending == "file" {
            fs::write(folder.path().join("go"), "").unwrap();
        } else {
            drop(folder);
        }
        ends(process);
    }
}

#[test]
fn a_wait_ends_with_the_process_that_asked_for_it() {
    let folder = TempDir::new().unwrap();
    let place = folder.path().to_str().unwrap();
    let inner = folder.path().join("inner");
    fs::write(&inner, waits(place)).unwrap();
    let script = format!("sh '{}' & echo $!; read line", inner.display());
    let mut tester = Reaped(
        Command::new("sh")
            .arg("-c")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut pid = String::new();
    BufReader::new(tester.stdout.take().unwrap())
        .read_line(&mut pid)
        .unwrap();
    let pid = pid.trim().to_owned();
    thread::sleep(Duration::from_millis(100));
    assert!(is_there(&pid));
    drop(tester);
    assert!(eventually(|| !is_there(&pid)));
    assert!(Path::new(place).is_dir());
}

#[test]
fn a_process_is_reaped_when_its_test_fails() {
    let folder = TempDir::new().unwrap();
    let script = waits(folder.path().to_str().unwrap());
    let pid = folder.path().join("pid");
    let failed = panic::catch_unwind(|| {
        let process = waiting(&script);
        fs::write(&pid, process.id().to_string()).unwrap();
        panic!("the test fails");
    });
    assert!(failed.is_err());
    let pid = fs::read_to_string(&pid).unwrap();
    assert!(!is_there(&pid));
}
