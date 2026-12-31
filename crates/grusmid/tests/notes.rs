mod support;

use std::fs;
use std::path::Path;

use grusmi_abi::JobId;
use grusmi_abi::control::{Call, Client, Launched, NoteRow};
use grusmi_core::data_frame;
use grusmi_runtime::DaemonFile;
use grusmid::{Handle, start};
use serde_json::json;
use support::{
    CORE, assert_replays, call, configured, crash, exit, files_node, files_root, finished,
    install_program, pool, run_task, scripted, titled, wait_until, with_file, with_files,
};
use tempfile::TempDir;

async fn notes(handle: &Handle) -> Vec<NoteRow> {
    serde_json::from_value(handle.call(Call::Notes).await.unwrap()).unwrap()
}

const KEEPER: &str = "Program keeper\nCan sys_mem_read, sys_mem_write\nInput topic (public): a topic\n\nStudy {topic}, into result\nReturn result\n";

fn noted(step: usize, text: &str) -> support::Reply {
    call(step, "sys_mem_write", json!({ "text": text }))
}

fn recall(step: usize, address: &str) -> support::Reply {
    call(step, "sys_mem_read", json!({ "address": address }))
}

fn topic(program: &str, topic: &str) -> Call {
    Call::RunProgram {
        name: program.to_owned(),
        digest: None,
        arguments: [("topic".to_owned(), topic.to_owned())].into(),
        confidential: Vec::new(),
        request_id: None,
    }
}

async fn launch(handle: &Handle, program: &str, about: &str) -> JobId {
    launch_as(1000, handle, program, about).await
}

async fn launch_as(uid: u32, handle: &Handle, program: &str, about: &str) -> JobId {
    let person = Client { uid, exe: None };
    let launched = handle
        .registry(person, topic(program, about))
        .await
        .unwrap();
    serde_json::from_value::<Launched>(launched).unwrap().job
}

async fn study(handle: &Handle, program: &str, about: &str) {
    let job = launch(handle, program, about).await;
    finished(handle.attach(job).await.unwrap()).await;
}

fn studying(prompt: &str, _: usize, step: usize, _: &[String]) -> support::Reply {
    let writes = ["write one", "write two"]
        .into_iter()
        .find(|text| prompt.contains(text));
    if let Some(text) = writes
        && step == 0
    {
        return noted(step, text);
    }
    if prompt.contains("read the first") && step == 0 {
        return recall(step, "note:1-0");
    }
    exit(step, "studied")
}

fn prompt_of(actor: &support::Actor, about: &str) -> String {
    actor
        .prompts()
        .into_iter()
        .rfind(|prompt| prompt.contains(about))
        .unwrap()
}

#[tokio::test]
async fn a_program_reads_what_an_earlier_job_wrote() {
    let state = TempDir::new().unwrap();
    let (cores, actor, _) = titled(studying);
    let daemon = start(with_file(&state, ""), cores).await.unwrap();
    install_program(&daemon.handle, KEEPER).await;
    study(&daemon.handle, "keeper", "write one").await;
    study(&daemon.handle, "keeper", "read the first").await;
    let listed = notes(&daemon.handle).await;
    assert_eq!(
        (listed[0].id.as_str(), listed[0].program.as_str()),
        ("1-0", "keeper")
    );
    let prompt = prompt_of(&actor, "read the first");
    assert!(prompt.contains("Notes you can read with sys_mem_read: note:1-0"));
    assert_eq!(actor.last(0), [data_frame("note:1-0", "write one")]);
    crash(daemon).await;
    assert_replays(&state);
}

#[tokio::test]
async fn a_program_never_sees_the_notes_of_another() {
    let state = TempDir::new().unwrap();
    let (cores, actor, _) = titled(studying);
    let daemon = start(with_file(&state, ""), cores).await.unwrap();
    install_program(&daemon.handle, KEEPER).await;
    install_program(&daemon.handle, &KEEPER.replace("keeper", "nosy")).await;
    study(&daemon.handle, "keeper", "write one").await;
    study(&daemon.handle, "nosy", "read the first").await;
    assert!(!prompt_of(&actor, "read the first").contains("note:1-0"));
    assert_eq!(
        actor.last(0),
        ["error: EINVAL: no page at address `note:1-0`"]
    );
}

fn instruction_about(topic: &str) -> String {
    format!("Variable topic: {topic}\n[end of data")
}

fn late(prompt: &str, depth: usize, step: usize, answers: &[String]) -> support::Reply {
    if prompt.contains("read the last") && step == 0 {
        return recall(step, "note:2-0");
    }
    if prompt.contains("read the last") {
        return exit(step, &answers[0]);
    }
    studying(prompt, depth, step, answers)
}

#[tokio::test]
async fn a_job_does_not_see_a_note_written_after_its_launch() {
    let state = TempDir::new().unwrap();
    let (cores, pool) = pool(CORE, late);
    let daemon = start(configured(&state, ""), cores).await.unwrap();
    install_program(&daemon.handle, KEEPER).await;
    let reader = instruction_about("read the last");
    pool.hold(&reader);
    let waiting = launch(&daemon.handle, "keeper", "read the last").await;
    study(&daemon.handle, "keeper", "write one").await;
    assert_eq!(notes(&daemon.handle).await[0].id, "2-0");
    pool.release(&reader);
    let summary = finished(daemon.handle.attach(waiting).await.unwrap()).await;
    assert_eq!(
        summary.output.as_deref(),
        Some("error: EINVAL: no page at address `note:2-0`")
    );
}

#[tokio::test]
async fn two_jobs_of_a_program_write_without_losing_a_note() {
    let state = TempDir::new().unwrap();
    let (cores, actor, _) = titled(studying);
    let daemon = start(with_file(&state, ""), cores).await.unwrap();
    install_program(&daemon.handle, KEEPER).await;
    let jobs = [
        launch(&daemon.handle, "keeper", "write one").await,
        launch(&daemon.handle, "keeper", "write two").await,
    ];
    for job in jobs {
        finished(daemon.handle.attach(job).await.unwrap()).await;
    }
    study(&daemon.handle, "keeper", "nothing").await;
    let prompt = prompt_of(&actor, "nothing");
    assert!(
        prompt.ends_with("sys_mem_read: note:1-0, note:2-0"),
        "{prompt}"
    );
}

#[tokio::test]
async fn the_store_survives_a_rotated_log() {
    let state = TempDir::new().unwrap();
    let (cores, _, _) = titled(studying);
    let daemon = start(with_file(&state, ""), cores).await.unwrap();
    install_program(&daemon.handle, KEEPER).await;
    study(&daemon.handle, "keeper", "write one").await;
    crash(daemon).await;
    let mut small = with_file(&state, "");
    small.rotate_at = 1_024;
    let (cores, actor, _) = titled(studying);
    let daemon = start(small, cores).await.unwrap();
    assert!(
        daemon
            .warnings
            .iter()
            .any(|warning| warning.contains("the previous log is now")),
        "{:?}",
        daemon.warnings
    );
    study(&daemon.handle, "keeper", "read the first").await;
    assert_eq!(actor.last(0), [data_frame("note:1-0", "write one")]);
}

#[tokio::test]
async fn a_new_version_keeps_the_store() {
    let state = TempDir::new().unwrap();
    let (cores, actor, _) = titled(studying);
    let daemon = start(with_file(&state, ""), cores).await.unwrap();
    install_program(&daemon.handle, KEEPER).await;
    study(&daemon.handle, "keeper", "write one").await;
    install_program(&daemon.handle, &KEEPER.replace("Study", "Research")).await;
    study(&daemon.handle, "keeper", "nothing").await;
    let prompt = prompt_of(&actor, "nothing");
    assert!(prompt.contains("Research (variable topic)"));
    assert!(prompt.ends_with("sys_mem_read: note:1-0"), "{prompt}");
}

#[tokio::test]
async fn a_program_that_does_not_use_the_store_launches_without_notes() {
    let state = TempDir::new().unwrap();
    let (cores, actor, _) = titled(studying);
    let daemon = start(with_file(&state, ""), cores).await.unwrap();
    install_program(&daemon.handle, KEEPER).await;
    study(&daemon.handle, "keeper", "write one").await;
    let plain = KEEPER.replace("Can sys_mem_read, sys_mem_write\n", "");
    install_program(&daemon.handle, &plain).await;
    study(&daemon.handle, "keeper", "nothing").await;
    assert!(!prompt_of(&actor, "nothing").contains("note:"));
    crash(daemon).await;
    let log = fs::read_to_string(state.path().join("wal.jsonl")).unwrap();
    assert_eq!(log.matches("\"notes\":[").count(), 0);
}

#[tokio::test]
async fn a_lost_notes_index_is_rebuilt_from_the_log() {
    let state = TempDir::new().unwrap();
    let (cores, _, _) = titled(studying);
    let daemon = start(with_file(&state, ""), cores).await.unwrap();
    install_program(&daemon.handle, KEEPER).await;
    study(&daemon.handle, "keeper", "write one").await;
    let before = notes(&daemon.handle).await;
    crash(daemon).await;
    fs::remove_file(state.path().join("notes.sqlite")).unwrap();
    let (cores, _) = scripted(Vec::new());
    let daemon = start(with_file(&state, ""), cores).await.unwrap();
    assert!(
        daemon
            .warnings
            .iter()
            .any(|warning| warning.contains("the notes index was rebuilt")),
        "{:?}",
        daemon.warnings
    );
    assert_eq!(before.len(), 1);
    assert_eq!(notes(&daemon.handle).await, before);
}

#[tokio::test]
async fn a_confidential_note_taints_the_job_that_reads_it() {
    let state = TempDir::new().unwrap();
    let public = TempDir::new().unwrap();
    let site = files_node(public.path())
        .replace("\"files\"\ndriver", "\"site\"\ndriver")
        .replace("root = ", "confidential = \"false\"\nroot = ");
    let publish = json!({ "path": "out.txt", "content": "hunter2" });
    let give_up = json!({ "outcome": "failed", "reason": "blocked" });
    let (cores, script) = scripted(vec![
        (
            "Learn",
            vec![
                call(0, "fs.read", json!({ "path": "a.txt" })),
                noted(1, "add lives in calc.py"),
                exit(2, "done"),
            ],
        ),
        (
            "Publish",
            vec![
                recall(0, "note:1-0"),
                call(1, "site.write", publish),
                call(2, "sys_exit", give_up),
            ],
        ),
    ]);
    let daemon = start(with_files(&state, &site), cores).await.unwrap();
    fs::write(files_root(&state).join("a.txt"), "hunter2").unwrap();
    let can = "fs.read, site.write, sys_mem_read, sys_mem_write";
    for instruction in ["Learn", "Publish"] {
        let job = run_task(&daemon.handle, "keeper", can, instruction).await;
        finished(daemon.handle.attach(job).await.unwrap()).await;
    }
    let answers = script.answers("Publish");
    assert!(answers[0].contains("add lives in calc.py"), "{answers:?}");
    assert_eq!(
        answers[1],
        "error: EPERM: confidential data cannot leave through `site.write`"
    );
    assert!(!public.path().join("out.txt").exists());
}

fn folder(name: &str, root: &Path, confidential: bool) -> String {
    files_node(root)
        .replace("\"files\"\ndriver", &format!("\"{name}\"\ndriver"))
        .replace(
            "root = ",
            &format!("confidential = \"{confidential}\"\nroot = "),
        )
}

fn learner(op: &str) -> Vec<(&'static str, Vec<support::Reply>)> {
    let publish = json!({ "path": "out.txt", "content": "the price is 5" });
    let give_up = json!({ "outcome": "failed", "reason": "blocked" });
    vec![
        (
            "Learn",
            vec![
                call(0, op, json!({ "path": "a.txt" })),
                noted(1, "the price is 5"),
                exit(2, "done"),
            ],
        ),
        (
            "Publish",
            vec![
                recall(0, "note:1-0"),
                call(1, "site.write", publish),
                call(2, "sys_exit", give_up),
            ],
        ),
    ]
}

const PUBLISHES: &str = "site.write, sys_mem_read, sys_mem_write";
const CANNOT_LEAVE: &str = "error: EPERM: confidential data cannot leave through `site.write`";

struct Shelf {
    state: TempDir,
    public: TempDir,
    docs: TempDir,
}

impl Shelf {
    fn new() -> Shelf {
        let docs = TempDir::new().unwrap();
        fs::write(docs.path().join("a.txt"), "5").unwrap();
        Shelf {
            state: TempDir::new().unwrap(),
            public: TempDir::new().unwrap(),
            docs,
        }
    }

    async fn learns_from(&self, nodes: &str) {
        let (cores, _) = scripted(learner("docs.read"));
        let site = folder("site", self.public.path(), false);
        let options = with_file(&self.state, &format!("{site}{nodes}"));
        let daemon = start(options, cores).await.unwrap();
        let can = "docs.read, sys_mem_write";
        let job = run_task(&daemon.handle, "keeper", can, "Learn").await;
        finished(daemon.handle.attach(job).await.unwrap()).await;
        daemon.handle.stop();
        daemon.task.await.unwrap().unwrap();
    }

    async fn publishes_with(&self, nodes: &str) -> String {
        let (cores, script) = scripted(learner("docs.read"));
        let site = folder("site", self.public.path(), false);
        let options = with_file(&self.state, &format!("{site}{nodes}"));
        let daemon = start(options, cores).await.unwrap();
        let job = run_task(&daemon.handle, "keeper", PUBLISHES, "Publish").await;
        finished(daemon.handle.attach(job).await.unwrap()).await;
        let answers = script.answers("Publish");
        assert!(answers[0].contains("the price is 5"), "{answers:?}");
        crash(daemon).await;
        assert_replays(&self.state);
        answers[1].clone()
    }

    fn was_published(&self) -> bool {
        self.public.path().join("out.txt").exists()
    }
}

#[tokio::test]
async fn a_note_keeps_the_level_of_its_node_when_the_node_changes_its_name() {
    let shelf = Shelf::new();
    let docs = shelf.docs.path();
    shelf.learns_from(&folder("docs", docs, false)).await;

    let renamed = shelf.publishes_with(&folder("vault", docs, true)).await;

    assert_eq!(renamed, CANNOT_LEAVE);
    assert!(!shelf.was_published());
}

#[tokio::test]
async fn a_note_of_a_folder_is_not_one_of_the_folder_that_takes_its_name() {
    let shelf = Shelf::new();
    let (docs, other) = (shelf.docs.path(), TempDir::new().unwrap());
    shelf.learns_from(&folder("docs", docs, false)).await;

    let taken = folder("docs", other.path(), false);
    let taken = shelf.publishes_with(&taken).await;

    assert_eq!(taken, CANNOT_LEAVE);
    assert!(!shelf.was_published());
}

#[tokio::test]
async fn a_public_note_stays_public_when_its_node_only_changes_its_name() {
    let shelf = Shelf::new();
    let docs = shelf.docs.path();
    shelf.learns_from(&folder("docs", docs, false)).await;

    let renamed = shelf.publishes_with(&folder("shelf", docs, false)).await;

    assert_ne!(renamed, CANNOT_LEAVE);
    assert!(shelf.was_published(), "{renamed}");
}

async fn study_as(uid: u32, handle: &Handle, about: &str) -> String {
    let job = launch_as(uid, handle, "keeper", about).await;
    let summary = finished(handle.attach(job).await.unwrap()).await;
    summary.output.unwrap_or_default()
}

const ANA: u32 = 1001;
const BETO: u32 = 1002;

fn two_people(prompt: &str, _: usize, step: usize, answers: &[String]) -> support::Reply {
    match step {
        0 if prompt.contains("ana writes") => noted(step, "secret of ana"),
        0 if prompt.contains("ana reads") => recall(step, "note:1-0"),
        0 if prompt.contains("beto steals") => recall(step, "note:1-0"),
        1 if prompt.contains("beto steals") => call(
            step,
            "sys_mem_write",
            json!({ "text": "poison", "replaces": "note:1-0" }),
        ),
        2 if prompt.contains("beto steals") => noted(step, "of beto"),
        _ => exit(step, &answers.join("\n")),
    }
}

#[tokio::test]
async fn two_people_never_share_the_notes_of_a_program() {
    let state = TempDir::new().unwrap();
    let (cores, actor, _) = titled(two_people);
    let daemon = start(with_file(&state, ""), cores).await.unwrap();
    let handle = &daemon.handle;
    install_program(handle, KEEPER).await;
    study_as(ANA, handle, "ana writes").await;
    let stolen = study_as(BETO, handle, "beto steals").await;
    assert!(!prompt_of(&actor, "beto steals").contains("note:1-0"));
    assert!(!stolen.contains("secret of ana"), "{stolen}");
    assert!(stolen.contains("there is no note `1-0` to replace"));
    let read = study_as(ANA, handle, "ana reads").await;
    assert!(read.contains("secret of ana"), "{read}");
    assert!(prompt_of(&actor, "ana reads").ends_with("sys_mem_read: note:1-0"));
    let owners: Vec<(String, Option<u32>)> = notes(handle)
        .await
        .into_iter()
        .map(|note| (note.text, note.owner))
        .collect();
    assert_eq!(
        owners,
        [
            ("secret of ana".to_owned(), Some(ANA)),
            ("of beto".to_owned(), Some(BETO))
        ]
    );
    crash(daemon).await;
    assert_replays(&state);
}

fn archived(state: &TempDir) -> usize {
    fs::read_dir(state.path())
        .unwrap()
        .filter(|entry| {
            let name = entry.as_ref().unwrap().file_name();
            name.to_string_lossy().starts_with("wal-")
        })
        .count()
}

async fn reload(state: &TempDir, handle: &Handle) {
    let folder = files_root(state);
    fs::create_dir_all(&folder).unwrap();
    let node = DaemonFile::parse(&files_node(&folder))
        .unwrap()
        .nodes
        .remove(0);
    let call = Call::NodeAdd {
        approve: Some(node.digest()),
        manifest: Box::new(node),
    };
    let person = Client {
        uid: 1000,
        exe: None,
    };
    handle.registry(person, call).await.unwrap();
    wait_until(handle, |_| archived(state) == 1).await;
}

#[tokio::test]
async fn a_reload_keeps_the_notes_of_each_person_apart() {
    let state = TempDir::new().unwrap();
    let (cores, actor, _) = titled(two_people);
    let daemon = start(with_file(&state, ""), cores).await.unwrap();
    let handle = &daemon.handle;
    install_program(handle, KEEPER).await;
    study_as(ANA, handle, "ana writes").await;

    reload(&state, handle).await;

    let stolen = study_as(BETO, handle, "beto steals").await;
    assert!(!prompt_of(&actor, "beto steals").contains("note:1-0"));
    assert!(!stolen.contains("secret of ana"), "{stolen}");
    let read = study_as(ANA, handle, "ana reads").await;
    assert!(read.contains("secret of ana"), "{read}");
    let before = notes(handle).await;
    assert_eq!(owners_of(&before), [Some(ANA), Some(BETO)]);
    crash(daemon).await;

    fs::remove_file(state.path().join("notes.sqlite")).unwrap();
    let (cores, _, _) = titled(two_people);
    let daemon = start(with_file(&state, ""), cores).await.unwrap();
    assert_eq!(notes(&daemon.handle).await, before);
}

#[tokio::test]
async fn two_programs_of_one_person_share_the_notes_of_the_program_they_run() {
    let state = TempDir::new().unwrap();
    let (cores, actor, _) = titled(studying);
    let daemon = start(with_file(&state, ""), cores).await.unwrap();
    let handle = &daemon.handle;
    install_program(handle, KEEPER).await;
    for (exe, about) in [
        ("/usr/bin/a", "write one"),
        ("/usr/bin/b", "read the first"),
    ] {
        let client = Client {
            uid: ANA,
            exe: Some(exe.to_owned()),
        };
        let launched = handle.registry(client, topic("keeper", about)).await;
        let job = serde_json::from_value::<Launched>(launched.unwrap()).unwrap();
        finished(handle.attach(job.job).await.unwrap()).await;
    }
    assert!(prompt_of(&actor, "read the first").contains("note:1-0"));
    assert_eq!(actor.last(0), [data_frame("note:1-0", "write one")]);
}

fn older_note(job: u64, text: &str) -> String {
    json!({
        "line": "trace",
        "ts": 1,
        "event": {
            "event": "note_saved",
            "job": job,
            "pid": 0,
            "program": "keeper",
            "note": format!("{job}-0"),
            "text": text,
            "confidentiality": "public",
        },
    })
    .to_string()
        + "\n"
}

fn older_state(notes: &[(u64, &str, Option<u32>)]) -> TempDir {
    let state = TempDir::new().unwrap();
    let lines: String = notes
        .iter()
        .map(|(job, text, _)| older_note(*job, text))
        .collect();
    fs::write(state.path().join("wal-1000.jsonl"), lines).unwrap();
    for (job, _, owner) in notes {
        let dir = state.path().join("jobs").join(job.to_string());
        fs::create_dir_all(&dir).unwrap();
        if let Some(uid) = owner {
            let owner = json!({ "client": { "uid": uid }, "request_id": "" });
            fs::write(dir.join("owner.json"), owner.to_string()).unwrap();
        }
    }
    state
}

fn owners_of(rows: &[NoteRow]) -> Vec<Option<u32>> {
    rows.iter().map(|row| row.owner).collect()
}

fn warns_of_lost_owners(daemon: &grusmid::Started) -> bool {
    daemon
        .warnings
        .iter()
        .any(|warning| warning.contains("have no known owner"))
}

#[tokio::test]
async fn an_older_note_belongs_to_whoever_ran_its_job() {
    let state = older_state(&[
        (1, "of ana", Some(ANA)),
        (2, "of beto", Some(BETO)),
        (3, "of nobody", None),
    ]);
    let (cores, actor, _) = titled(studying);
    let daemon = start(with_file(&state, ""), cores).await.unwrap();
    let handle = &daemon.handle;
    assert_eq!(
        owners_of(&notes(handle).await),
        [Some(ANA), Some(BETO), None]
    );
    assert!(warns_of_lost_owners(&daemon), "{:?}", daemon.warnings);
    install_program(handle, KEEPER).await;
    for (uid, seen) in [(ANA, "note:1-0"), (BETO, "note:2-0")] {
        let about = format!("as {uid}");
        study_as(uid, handle, &about).await;
        let prompt = prompt_of(&actor, &about);
        assert!(
            prompt.ends_with(&format!("sys_mem_read: {seen}")),
            "{prompt}"
        );
    }
}

fn own_uid() -> u32 {
    std::os::unix::fs::MetadataExt::uid(&fs::metadata("/proc/self").unwrap())
}

#[tokio::test]
async fn the_daemon_of_one_person_keeps_its_notes_without_an_owner() {
    let state = older_state(&[(1, "known", Some(own_uid())), (2, "unknown", None)]);
    let (cores, _, _) = titled(studying);
    let daemon = start(with_file(&state, ""), cores).await.unwrap();
    assert_eq!(
        owners_of(&notes(&daemon.handle).await),
        [Some(own_uid()), Some(own_uid())]
    );
    assert!(!warns_of_lost_owners(&daemon), "{:?}", daemon.warnings);
}

#[tokio::test]
async fn a_shared_daemon_gives_a_note_without_an_owner_to_nobody() {
    let state = older_state(&[(1, "unknown", None)]);
    let (cores, _, _) = titled(studying);
    let file = format!("[operators]\nuids = [{}]\n", own_uid());
    let daemon = start(with_file(&state, &file), cores).await.unwrap();
    assert_eq!(owners_of(&notes(&daemon.handle).await), [None]);
    assert!(
        daemon.warnings.iter().any(|warning| warning
            == "1 notes have no known owner and no program receives them; see them with: grusmi memory list"),
        "{:?}",
        daemon.warnings
    );
}

#[tokio::test]
async fn an_owner_that_cannot_be_read_leaves_the_note_without_one() {
    let state = older_state(&[(1, "unknown", None)]);
    fs::write(state.path().join("jobs/1/owner.json"), "{").unwrap();
    let (cores, _, _) = titled(studying);
    let daemon = start(with_file(&state, ""), cores).await.unwrap();
    assert_eq!(owners_of(&notes(&daemon.handle).await), [None]);
}
