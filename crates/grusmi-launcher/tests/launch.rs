mod support;

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;

use grusmi_abi::{LaunchReply, Layer};
use grusmi_launcher::exchange;
use grusmi_launcher::image::seal;
use grusmi_launcher::inside::Question;
use grusmi_testkit::denying_flag;
use rustix::fs::{Mode, OFlags, SealFlags, fcntl_get_seals, open};
use rustix::io::Errno;
use support::{digest, launch, launch_under, launch_with, launcher, settled, spec, start};
use tempfile::TempDir;

#[test]
fn the_image_runs_with_an_empty_environment_and_three_descriptors() {
    let inherited: Vec<_> = (0..10)
        .map(|_| open("/dev/null", OFlags::RDONLY, Mode::empty()).unwrap())
        .collect();
    let binary = launcher();
    let mut running = launch(&spec(&binary), &binary);
    let leaked = fs::read_dir("/proc/self/fd").unwrap().count();
    assert!(leaked > inherited.len());
    let inside = running.ask(&Question::default());
    assert_eq!(inside.environment, 0);
    assert_eq!(inside.arguments, 1);
    assert_eq!(inside.descriptors, vec![0, 1, 2]);
}

#[test]
fn the_supervised_process_is_the_driver() {
    let binary = launcher();
    let mut running = launch(&spec(&binary), &binary);
    let inside = running.ask(&Question::default());
    assert_eq!(inside.pid, running.pid());
}

#[test]
fn another_hash_never_runs() {
    let binary = launcher();
    let mut wrong = spec(&binary);
    wrong.sha256 = "0".repeat(64);
    let failure = launch(&wrong, &binary).failure();
    assert_eq!(failure.layer, Layer::ExecutableMemory);
    assert!(failure.reason.contains("sha256"), "{}", failure.reason);
}

#[test]
fn a_dynamic_binary_is_refused_with_its_reason() {
    let binary = Path::new(env!("CARGO_BIN_EXE_grusmi-launcher"));
    let failure = launch(&spec(binary), binary).failure();
    assert_eq!(failure.layer, Layer::ExecutableMemory);
    assert!(
        failure.reason.contains("statically linked"),
        "{}",
        failure.reason
    );
}

#[test]
fn a_script_is_refused() {
    let dir = TempDir::new().unwrap();
    let script = dir.path().join("driver");
    fs::write(&script, "#!/bin/sh\necho hello\n").unwrap();
    let failure = launch(&spec(&script), &script).failure();
    assert_eq!(failure.layer, Layer::ExecutableMemory);
    assert!(failure.reason.contains("ELF"), "{}", failure.reason);
}

#[test]
fn a_binary_that_loads_at_the_reserved_addresses_is_refused() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("driver");
    let mut binary = fs::read(launcher()).unwrap();
    let fixed_position = 2;
    binary[16] = fixed_position;
    fs::write(&path, &binary).unwrap();
    let failure = seal(File::open(&path).unwrap().into(), &digest(&path)).unwrap_err();
    assert_eq!(failure.layer, Layer::ExecutableMemory);
    assert!(failure.reason.contains("address"), "{failure}");
}

#[test]
fn the_binary_can_change_after_it_was_sealed() {
    let dir = TempDir::new().unwrap();
    let binary = dir.path().join("driver");
    let original = fs::read(launcher()).unwrap();
    let mut replacement = original.clone();
    let middle = replacement.len() / 2;
    replacement[middle..].fill(0x90);
    for _ in 0..12 {
        fs::write(&binary, &original).unwrap();
        let spec = spec(&binary);
        let mut running = launch_with(&spec, &binary, false, || {
            fs::write(&binary, &replacement).unwrap();
        });
        match running.reply {
            LaunchReply::Ready { .. } => {
                assert_eq!(running.ask(&Question::default()).environment, 0);
            }
            LaunchReply::Failed(_) => {
                assert_eq!(running.failure().layer, Layer::ExecutableMemory);
            }
        }
    }
}

#[test]
fn a_running_driver_does_not_read_its_file_again() {
    let dir = TempDir::new().unwrap();
    let binary = dir.path().join("driver");
    fs::copy(launcher(), &binary).unwrap();
    let mut running = launch(&spec(&binary), &binary);
    fs::write(&binary, "replaced").unwrap();
    assert_eq!(running.ask(&Question::default()).environment, 0);
}

#[test]
fn a_sealed_image_cannot_change() {
    let binary = launcher();
    let image = seal(File::open(&binary).unwrap().into(), &digest(&binary)).unwrap();
    assert_eq!(
        fcntl_get_seals(&image).unwrap(),
        SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL
    );
    assert_eq!(
        rustix::io::pwrite(&image, b"x", 0).unwrap_err(),
        Errno::PERM
    );
    assert_eq!(rustix::fs::ftruncate(&image, 0).unwrap_err(), Errno::PERM);
}

#[test]
fn the_binary_is_read_from_its_start_wherever_its_descriptor_is() {
    let binary = launcher();
    let mut file = File::open(&binary).unwrap();
    let end = file.seek(SeekFrom::End(0)).unwrap();
    let shared = file.try_clone().unwrap();
    seal(shared.into(), &digest(&binary)).unwrap();
    assert_eq!(file.stream_position().unwrap(), end);
}

#[test]
fn a_closed_output_does_not_lose_the_egress() {
    let binary = launcher();
    let wrapper = ["sh", "-c", "exec \"$0\" >&-"];
    let mut running = launch_under(&wrapper, &spec(&binary), &binary, true);
    let greeting = Some("through the proxy".to_owned());
    running.ask(&Question {
        greeting,
        ..Question::default()
    });
    let mut received = [0; 18];
    let mut egress = running.egress.take().unwrap();
    egress.read_exact(&mut received).unwrap();
    assert_eq!(&received, b"through the proxy\n");
}

#[test]
fn a_kernel_that_does_not_know_executable_memfds_still_launches() {
    let binary = launcher();
    let unknown = (libc::SYS_memfd_create, libc::EINVAL as u32);
    let executable = u64::from(libc::MFD_EXEC);
    let inside = denying_flag(unknown, 1, executable, || {
        launch(&spec(&binary), &binary).ask(&Question::default())
    });
    assert_eq!(inside.descriptors, vec![0, 1, 2]);

    let refused = (libc::SYS_memfd_create, libc::EACCES as u32);
    let failure = denying_flag(refused, 1, executable, || {
        launch(&spec(&binary), &binary).failure()
    });
    assert_eq!(failure.layer, Layer::ExecutableMemory);
    assert!(failure.reason.contains("os error 13"), "{failure}");
}

#[test]
fn a_newer_protocol_is_refused() {
    let binary = launcher();
    let mut newer = spec(&binary);
    newer.protocol += 1;
    let failure = launch(&newer, &binary).failure();
    assert_eq!(failure.layer, Layer::Protocol);
    assert!(failure.reason.contains("protocol 2"), "{}", failure.reason);
}

#[test]
fn a_newer_request_with_unknown_fields_is_refused_by_its_protocol() {
    let mut started = start();
    let file = File::open(launcher()).unwrap();
    let (_channel, theirs) = UnixStream::pair().unwrap();
    exchange::send(
        started.control.as_fd(),
        &serde_json::json!({"protocol": 7, "surprise": true}),
        &[file.as_fd(), theirs.as_fd()],
    )
    .unwrap();
    let LaunchReply::Failed(failure) = settled(&started.control) else {
        panic!("the request was accepted");
    };
    assert_eq!(failure.layer, Layer::Protocol);
    assert!(failure.reason.contains("protocol 7"), "{}", failure.reason);
    started.child.wait().unwrap();
}

#[test]
fn a_request_without_its_descriptors_is_refused() {
    let binary = launcher();
    let file = File::open(&binary).unwrap();
    for count in [0, 1, 4] {
        let mut started = start();
        let descriptors = vec![file.as_fd(); count];
        exchange::send(started.control.as_fd(), &spec(&binary), &descriptors).unwrap();
        let LaunchReply::Failed(failure) = settled(&started.control) else {
            panic!("{count} descriptors were accepted");
        };
        assert_eq!(failure.layer, Layer::Protocol, "{count}: {failure}");
        assert!(failure.reason.contains("descriptors"), "{count}: {failure}");
        started.child.wait().unwrap();
    }
}

#[test]
fn without_an_egress_descriptor_one_is_the_log() {
    let binary = launcher();
    let question = Question {
        greeting: Some("through the proxy".to_owned()),
        ..Question::default()
    };
    let mut running = launch(&spec(&binary), &binary);
    running.ask(&question);
    running.child.kill().unwrap();
    let mut log = String::new();
    running.log.read_to_string(&mut log).unwrap();
    assert_eq!(log, "through the proxy\n");

    let mut running = launch_with(&spec(&binary), &binary, true, || ());
    running.ask(&question);
    running.child.kill().unwrap();
    let mut received = String::new();
    running
        .egress
        .take()
        .unwrap()
        .read_to_string(&mut received)
        .unwrap();
    assert_eq!(received, "through the proxy\n");
    let mut log = String::new();
    running.log.read_to_string(&mut log).unwrap();
    assert_eq!(log, "");
}
