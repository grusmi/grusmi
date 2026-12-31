mod support;

use std::fs;
use std::future;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use grusmi_abi::device::Manifest;
use grusmi_abi::{CpuRequest, Executable, ImageRef, JobId, LogLine, MessageImage, Pid, to_jsonl};
use grusmi_devices::{Seen, files_manifest};
use grusmi_hal::{CoreDriver, CoreStream, Driver, IMAGES_FLAG, core_manifest, stream_from};
use grusmi_lang::Phrases;
use grusmi_runtime::{
    Clock, Engine, ImageStore, Inbox, Journal, OperatorMode, WalConfig, check_images, job_dir,
    pending, sweep_images,
};
use grusmi_sched::default_registry;
use grusmi_sim::restore;
use grusmi_testkit::images::png;
use support::{
    Rig, assert_replays, cores_of, drive, exit, files, header, settings, submit, tool_outputs,
};
use tempfile::TempDir;
use tokio::time;

const JOB: JobId = JobId(3);

fn seen(content: Vec<u8>) -> Seen {
    Seen {
        image: ImageRef::of(&content).unwrap(),
        content,
    }
}

fn kept(state: &TempDir, image: &ImageRef) -> PathBuf {
    job_dir(state.path(), JOB).join("images").join(&image.hash)
}

#[test]
fn an_image_is_kept_in_the_folder_of_its_job() {
    let state = TempDir::new().unwrap();
    let store = ImageStore::new(state.path());
    let photo = seen(png(b"photo"));
    store.keep(JOB, &photo).unwrap();
    let path = kept(&state, &photo.image);
    assert_eq!(fs::read(&path).unwrap(), photo.content);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(store.load(JOB, &photo.image), Ok(photo.content.clone()));
    assert_eq!(
        store.load(JobId(4), &photo.image),
        Err("is missing from the folder of the job".to_owned())
    );
}

#[test]
fn the_same_image_is_kept_once() {
    let state = TempDir::new().unwrap();
    let store = ImageStore::new(state.path());
    let photo = seen(png(b"photo"));
    store.keep(JOB, &photo).unwrap();
    let path = kept(&state, &photo.image);
    let first = fs::metadata(&path).unwrap().modified().unwrap();
    store.keep(JOB, &photo).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), first);
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn an_image_that_changed_is_not_given() {
    let state = TempDir::new().unwrap();
    let store = ImageStore::new(state.path());
    let photo = seen(png(b"photo"));
    store.keep(JOB, &photo).unwrap();
    for other in [png(b"other"), png(b"longer than before"), Vec::new()] {
        fs::write(kept(&state, &photo.image), other).unwrap();
        assert_eq!(
            store.load(JOB, &photo.image),
            Err("changed since it was read".to_owned())
        );
    }
    store.keep(JOB, &photo).unwrap();
    assert_eq!(store.load(JOB, &photo.image), Ok(photo.content));
}

#[test]
fn branches_that_read_the_same_image_do_not_disturb_each_other() {
    let state = TempDir::new().unwrap();
    let store = ImageStore::new(state.path());
    let photo = seen(png(&vec![7; 512 * 1024]));
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                store.keep(JOB, &photo).unwrap();
                assert!(store.load(JOB, &photo.image).is_ok());
            });
        }
    });
}

#[test]
fn without_a_folder_no_image_is_kept() {
    let photo = seen(png(b"photo"));
    assert_eq!(
        ImageStore::default().keep(JOB, &photo),
        Err("this kernel has no folder to keep images".to_owned())
    );
}

fn config() -> WalConfig {
    let mut config = support::config();
    config.nodes[0].core.as_mut().unwrap().images = true;
    config
}

fn compile(source: &str) -> Executable {
    let ops = files_manifest(true).ops;
    grusmi_lang::compile(source, &Phrases::new(&ops).unwrap()).unwrap()
}

const LOOK: &str = "Program p\n\nRead photos/a.png, as an image, into photo\nDescribe {photo}, into words\nReturn words\n";

#[derive(Default)]
struct Viewer {
    flags: Vec<String>,
    hangs: AtomicBool,
    seen: Mutex<Vec<Vec<MessageImage>>>,
}

impl Viewer {
    fn with(flags: &[&str]) -> Arc<Viewer> {
        Arc::new(Viewer {
            flags: flags.iter().map(|flag| (*flag).to_owned()).collect(),
            ..Viewer::default()
        })
    }

    fn seen(&self) -> Vec<Vec<MessageImage>> {
        self.seen.lock().unwrap().clone()
    }
}

impl Driver for Viewer {
    fn describe(&self) -> Manifest {
        Manifest {
            flags: self.flags.clone(),
            ..core_manifest("viewer")
        }
    }
}

impl CoreDriver for Viewer {
    fn generate(&self, request: CpuRequest) -> CoreStream {
        let shown = request.messages.into_iter().flat_map(|one| one.images);
        self.seen.lock().unwrap().push(shown.collect());
        let hangs = self.hangs.load(Ordering::SeqCst);
        stream_from(async move {
            if hangs {
                future::pending::<()>().await;
            }
            exit(0, "a box")
        })
    }
}

struct Desk {
    state: TempDir,
    root: TempDir,
    viewer: Arc<Viewer>,
}

impl Desk {
    fn new(photo: &[u8]) -> Desk {
        let desk = Desk {
            state: TempDir::new().unwrap(),
            root: TempDir::new().unwrap(),
            viewer: Viewer::with(&[IMAGES_FLAG]),
        };
        fs::create_dir(desk.root.path().join("photos")).unwrap();
        desk.place("a.png", photo);
        desk
    }

    fn place(&self, name: &str, photo: &[u8]) {
        fs::write(self.root.path().join("photos").join(name), photo).unwrap();
    }

    fn start(&self) -> (Engine, Inbox) {
        let config = config();
        let rig = Rig {
            devices: files(&self.root),
            ..Rig::new(&config)
        };
        let (engine, inbox) = rig.start(cores_of(&config, self.viewer.clone()));
        (
            engine.with_images(ImageStore::new(self.state.path())),
            inbox,
        )
    }

    async fn run(&self, source: &str) -> Engine {
        let (mut engine, mut inbox) = self.start();
        submit(&mut engine, JOB.0, support::program_job(compile(source))).unwrap();
        drive(&mut engine, &mut inbox, &[JOB.0]).await;
        engine
    }

    async fn crash_while_looking(&self) -> Vec<LogLine> {
        self.until_it_looks(LOOK).await.0.into_lines()
    }

    async fn until_it_looks(&self, source: &str) -> (Engine, Inbox) {
        self.viewer.hangs.store(true, Ordering::SeqCst);
        let (mut engine, mut inbox) = self.start();
        submit(&mut engine, JOB.0, support::program_job(compile(source))).unwrap();
        let before = self.viewer.seen().len();
        while self.viewer.seen().len() == before {
            if let Ok(input) = time::timeout(Duration::from_millis(20), inbox.recv()).await {
                engine.step(input.unwrap()).unwrap();
            }
        }
        self.viewer.hangs.store(false, Ordering::SeqCst);
        (engine, inbox)
    }

    async fn restart(&self, log: Vec<LogLine>) -> Engine {
        let config = config();
        let devices = files(&self.root);
        let fresh = config
            .build_kernel_with_devices(&default_registry(), &devices)
            .unwrap();
        let (kernel, _) = restore(&log, fresh).unwrap();
        let open = pending(&log, &kernel);
        let last = log.iter().filter_map(LogLine::ts).max().unwrap();
        let mut journal = Journal::memory(header(&config, "run-a"));
        for line in &log[1..] {
            journal.append(line.clone(), false).unwrap();
        }
        let (engine, mut inbox) = Engine::new(
            kernel,
            cores_of(&config, self.viewer.clone()),
            journal,
            Clock::resume(0, 0, last),
            settings(OperatorMode::Pending),
            None,
        );
        let mut engine = engine
            .with_devices(devices)
            .with_images(ImageStore::new(self.state.path()));
        engine.resume(open).unwrap();
        drive(&mut engine, &mut inbox, &[JOB.0]).await;
        engine
    }
}

#[tokio::test]
async fn the_log_has_the_reference_and_the_folder_the_content() {
    let content = png(b"photo");
    let image = ImageRef::of(&content).unwrap();
    let desk = Desk::new(&content);
    let crashed = desk.crash_while_looking().await;
    assert_eq!(fs::read(kept(&desk.state, &image)).unwrap(), content);
    let engine = desk.restart(crashed).await;
    assert_eq!(engine.kernel().job_output(JOB).as_deref(), Some("a box"));
    assert_eq!(tool_outputs(&engine), [image.to_string()]);
    let log = engine.into_lines();
    assert!(!to_jsonl(&log).contains("IHDR"));
    assert_replays(&config(), &default_registry(), &files(&desk.root), &log);
}

#[tokio::test]
async fn two_lines_that_read_the_same_image_keep_one_file() {
    let desk = Desk::new(&png(b"photo"));
    desk.place("b.png", &png(b"photo"));
    let (engine, _inbox) = desk
        .until_it_looks("Program p\n\nIn parallel:\n  Read photos/a.png, as an image, into one\n  Read photos/b.png, as an image, into two\nCompare {one} and {two}, into words\nReturn words\n")
        .await;
    assert_eq!(tool_outputs(&engine).len(), 2);
    let folder = job_dir(desk.state.path(), JOB).join("images");
    assert_eq!(fs::read_dir(folder).unwrap().count(), 1);
}

#[tokio::test]
async fn the_images_of_a_job_go_when_it_ends() {
    let desk = Desk::new(&png(b"photo"));
    let folder = job_dir(desk.state.path(), JOB).join("images");
    let done = desk.run(LOOK).await;
    assert_eq!(done.kernel().job_output(JOB).as_deref(), Some("a box"));
    assert!(!folder.exists());

    let fails = LOOK.replace(
        "Return words",
        "Read photos/b.png, as an image, into more\nCompare {more} with {words}, into rest\nReturn rest",
    );
    let failed = desk.run(&fails).await;
    assert!(
        failed
            .kernel()
            .job_output(JOB)
            .unwrap()
            .contains("photos/b.png")
    );
    assert!(!folder.exists());

    let (mut killed, _inbox) = desk.until_it_looks(LOOK).await;
    assert!(folder.exists());
    killed.kill(JOB).unwrap();
    assert!(!folder.exists());
}

#[test]
fn an_image_that_comes_after_the_end_of_its_job_is_not_kept() {
    let state = TempDir::new().unwrap();
    let store = ImageStore::new(state.path());
    let photo = seen(png(b"photo"));
    store.keep(JOB, &photo).unwrap();
    store.forget(JOB).unwrap();
    assert_eq!(
        store.keep(JOB, &photo),
        Err("the job of the image ended".to_owned())
    );
    assert!(!kept(&state, &photo.image).parent().unwrap().exists());
    store.keep(JobId(4), &photo).unwrap();
}

#[test]
fn only_the_images_of_the_open_jobs_stay() {
    let state = TempDir::new().unwrap();
    let store = ImageStore::new(state.path());
    let photo = seen(png(b"photo"));
    for job in [JOB, JobId(4)] {
        store.keep(job, &photo).unwrap();
        fs::write(job_dir(state.path(), job).join("owner.json"), "{}").unwrap();
    }
    fs::create_dir(job_dir(state.path(), JobId(5))).unwrap();
    assert_eq!(
        sweep_images(state.path(), |job| job == JOB),
        [] as [String; 0]
    );
    assert!(store.load(JOB, &photo.image).is_ok());
    assert!(!job_dir(state.path(), JobId(4)).join("images").exists());
    for job in [JOB, JobId(4)] {
        assert!(job_dir(state.path(), job).join("owner.json").exists());
    }
}

#[tokio::test]
async fn a_file_that_is_not_an_image_fails_its_line() {
    let whole = png(b"photo");
    for (photo, problem) in [
        (b"hello".as_slice(), "is not a PNG, JPEG or WebP image"),
        (&whole[..whole.len() - 1], "is an image that was cut"),
        (b"", "is empty"),
    ] {
        let desk = Desk::new(photo);
        let engine = desk.run(LOOK).await;
        assert_eq!(
            engine.kernel().job_output(JOB),
            Some(format!("line 3: `photos/a.png` {problem}"))
        );
        assert!(engine.kernel().process_messages(Pid(1)).is_none());
        assert!(!job_dir(desk.state.path(), JOB).exists());
    }
}

#[tokio::test]
async fn the_driver_gets_the_content_and_the_place() {
    let content = png(b"photo");
    let desk = Desk::new(&content);
    desk.run(LOOK).await;
    let seen = desk.viewer.seen();
    let [shown] = seen[0].as_slice() else {
        panic!("{seen:?}")
    };
    assert_eq!((shown.name.as_str(), &shown.content), ("photo", &content));
}

#[tokio::test]
async fn a_driver_that_does_not_declare_images_never_gets_one() {
    let mut desk = Desk::new(&png(b"photo"));
    desk.viewer = Viewer::with(&[]);
    let engine = desk.run(LOOK).await;
    assert_eq!(
        engine.kernel().job_output(JOB).as_deref(),
        Some("line 4: the driver of the core `ollama-small` does not take images")
    );
    assert!(desk.viewer.seen().is_empty());
}

#[tokio::test]
async fn an_image_is_looked_at_again_after_a_restart() {
    let content = png(b"photo");
    let desk = Desk::new(&content);
    let log = desk.crash_while_looking().await;
    fs::remove_dir_all(desk.root.path().join("photos")).unwrap();
    let engine = desk.restart(log).await;
    assert_eq!(engine.kernel().job_output(JOB).as_deref(), Some("a box"));
    let seen = desk.viewer.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], seen[1]);
    assert_eq!(seen[1][0].content, content);
}

#[tokio::test]
async fn an_image_lost_or_changed_during_a_restart_fails_its_line() {
    for (other, problem) in [
        (None, "is missing from the folder of the job"),
        (Some(png(b"other")), "changed since it was read"),
    ] {
        let content = png(b"photo");
        let desk = Desk::new(&content);
        let log = desk.crash_while_looking().await;
        let path = kept(&desk.state, &ImageRef::of(&content).unwrap());
        match other {
            Some(other) => fs::write(path, other).unwrap(),
            None => fs::remove_file(path).unwrap(),
        }
        let engine = desk.restart(log).await;
        assert_eq!(
            engine.kernel().job_output(JOB),
            Some(format!("line 4: the image {{photo}} {problem}"))
        );
        assert_eq!(desk.viewer.seen().len(), 1);
        assert_replays(
            &config(),
            &default_registry(),
            &files(&desk.root),
            engine.lines(),
        );
    }
}

#[test]
fn a_node_that_sees_needs_a_driver_that_takes_images() {
    let node = config().nodes.remove(0);
    let blind = core_manifest("openai");
    let taking = Manifest {
        flags: vec![IMAGES_FLAG.to_owned()],
        ..blind.clone()
    };
    assert_eq!(check_images(&node, &taking), Ok(()));
    assert_eq!(
        check_images(&node, &blind),
        Err("the node has images = true and driver \"openai\" does not take images".to_owned())
    );
    assert_eq!(check_images(&support::config().nodes[0], &blind), Ok(()));
}
