use std::fs;

use grusmi_abi::control::NoteRow;
use grusmi_abi::flows::{Mark, Source, Taint};
use grusmi_abi::{
    Confidentiality, JobId, LogLine, MAX_PROGRAM_NOTES, NodeManifest, Note, Pid, TraceEvent, Trust,
    Ts, to_jsonl,
};
use grusmi_store::{Store, open_or_rebuild, wal_files};
use serde::Serialize;
use tempfile::TempDir;

const KEEPER: &str = "keeper";
const ANA: u32 = 1001;
const BETO: u32 = 1002;

fn saved(job: u64, n: u32, text: &str, replaces: Option<&str>) -> TraceEvent {
    saved_by(KEEPER, job, n, text, replaces)
}

fn saved_by(program: &str, job: u64, n: u32, text: &str, replaces: Option<&str>) -> TraceEvent {
    TraceEvent::NoteSaved {
        job: JobId(job),
        pid: Pid(job),
        program: program.to_owned(),
        owner: Some(ANA),
        note: format!("{job}-{n}"),
        text: text.to_owned(),
        confidentiality: Confidentiality::Public,
        origins: Taint::default(),
        replaces: replaces.map(str::to_owned),
    }
}

fn row(id: &str, job: u64, text: &str) -> NoteRow {
    NoteRow {
        id: id.to_owned(),
        job: JobId(job),
        pid: Pid(job),
        program: KEEPER.to_owned(),
        owner: Some(ANA),
        text: text.to_owned(),
        replaces: None,
    }
}

fn nobody(_: JobId) -> Option<u32> {
    None
}

fn same_name(node: &NodeManifest) -> Option<String> {
    Some(node.prefix().to_owned())
}

fn wal(events: Vec<TraceEvent>) -> String {
    wal_of("", events)
}

fn wal_of(workload: &str, events: Vec<TraceEvent>) -> String {
    let mut lines = vec![LogLine::Header {
        version: 1,
        run: String::new(),
        kind: Default::default(),
        seed: 0,
        workload: workload.to_owned(),
    }];
    lines.extend(
        events
            .into_iter()
            .map(|event| LogLine::Trace { ts: Ts(1), event }),
    );
    to_jsonl(&lines)
}

#[test]
fn saved_notes_are_listed_in_order() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(&dir.path().join("notes.sqlite")).unwrap();
    store.apply(&saved(10, 0, "ten", None), &[]).unwrap();
    store.apply(&saved(2, 1, "two-one", None), &[]).unwrap();
    store.apply(&saved(2, 0, "two-zero", None), &[]).unwrap();
    let ids: Vec<String> = store
        .notes()
        .unwrap()
        .into_iter()
        .map(|note| note.id)
        .collect();
    assert_eq!(ids, ["2-0", "2-1", "10-0"]);
    assert_eq!(store.note("10-0").unwrap(), Some(row("10-0", 10, "ten")));
    assert_eq!(store.note("9-9").unwrap(), None);
}

#[test]
fn applying_the_same_event_twice_changes_nothing() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(&dir.path().join("notes.sqlite")).unwrap();
    store
        .apply(&saved(1, 0, "advice", Some("0-3")), &[])
        .unwrap();
    store
        .apply(&saved(1, 0, "advice", Some("0-3")), &[])
        .unwrap();
    let notes = store.notes().unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].replaces.as_deref(), Some("0-3"));
}

#[test]
fn a_missing_store_is_rebuilt_from_the_wals_in_order() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("wal-100.jsonl"),
        wal(vec![saved(0, 0, "first", None)]),
    )
    .unwrap();
    fs::write(
        dir.path().join("wal.jsonl"),
        wal(vec![saved(1, 0, "second", None)]),
    )
    .unwrap();
    let path = dir.path().join("notes.sqlite");
    let (store, warning) = open_or_rebuild(&path, dir.path(), &nobody).unwrap();
    assert_eq!(
        warning.as_deref(),
        Some("the notes index was rebuilt from 2 logs")
    );
    assert_eq!(
        store.notes().unwrap(),
        [row("0-0", 0, "first"), row("1-0", 1, "second")]
    );
    drop(store);
    let (_, warning) = open_or_rebuild(&path, dir.path(), &nobody).unwrap();
    assert_eq!(warning, None);
}

#[test]
fn a_corrupt_store_is_replaced_by_a_rebuilt_one() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("wal.jsonl"),
        wal(vec![saved(4, 0, "kept", None)]),
    )
    .unwrap();
    let path = dir.path().join("notes.sqlite");
    fs::write(&path, "this is not a database").unwrap();
    let (store, warning) = open_or_rebuild(&path, dir.path(), &nobody).unwrap();
    assert!(warning.is_some());
    assert_eq!(store.notes().unwrap().len(), 1);
}

#[test]
fn a_fresh_state_creates_the_index_without_a_warning() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("wal.jsonl"), wal(Vec::new())).unwrap();
    let (store, warning) =
        open_or_rebuild(&dir.path().join("notes.sqlite"), dir.path(), &nobody).unwrap();
    assert_eq!(warning, None);
    assert!(store.notes().unwrap().is_empty());
}

#[test]
fn an_index_behind_its_logs_catches_up_at_open() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("notes.sqlite");
    Store::open(&path).unwrap();
    fs::write(
        dir.path().join("wal.jsonl"),
        wal(vec![saved(1, 0, "missed by the index", None)]),
    )
    .unwrap();
    let (store, warning) = open_or_rebuild(&path, dir.path(), &nobody).unwrap();
    assert_eq!(warning, None);
    assert_eq!(
        store.note("1-0").unwrap().unwrap().text,
        "missed by the index"
    );
}

#[test]
fn an_index_with_another_schema_is_rebuilt() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("notes.sqlite");
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch("CREATE TABLE notes (x TEXT)")
        .unwrap();
    drop(connection);
    fs::write(
        dir.path().join("wal.jsonl"),
        wal(vec![saved(2, 0, "kept", None)]),
    )
    .unwrap();
    let (store, _) = open_or_rebuild(&path, dir.path(), &nobody).unwrap();
    assert_eq!(store.notes().unwrap().len(), 1);
}

#[test]
fn a_recalled_note_keeps_its_label_across_a_rebuild() {
    let state = TempDir::new().unwrap();
    let mut secret = saved(1, 1, "hunter2", None);
    if let TraceEvent::NoteSaved {
        confidentiality, ..
    } = &mut secret
    {
        *confidentiality = Confidentiality::Confidential;
    }
    let text = wal(vec![
        saved(1, 0, "open", None),
        secret,
        saved(1, 2, "unlabelled", None),
    ]);
    let old = text
        .lines()
        .map(|line| {
            if line.contains("unlabelled") {
                line.replace(",\"confidentiality\":\"public\"", "")
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(old.matches("confidentiality").count(), 2, "{old}");
    fs::write(state.path().join("wal.jsonl"), old).unwrap();
    let (store, _) =
        open_or_rebuild(&state.path().join("notes.sqlite"), state.path(), &nobody).unwrap();
    let live = store.live(KEEPER, ANA, &same_name).unwrap();
    let label = |id: &str| {
        let note = live.iter().find(|note| note.id == id).unwrap();
        note.confidentiality
    };
    assert_eq!(label("1-0"), Confidentiality::Public);
    assert_eq!(label("1-1"), Confidentiality::Confidential);
    assert_eq!(label("1-2"), Confidentiality::Confidential);
}

fn live(store: &Store, program: &str) -> Vec<String> {
    let notes = store.live(program, ANA, &same_name).unwrap();
    notes.into_iter().map(|note| note.id).collect()
}

fn fresh(dir: &TempDir) -> Store {
    Store::open(&dir.path().join("notes.sqlite")).unwrap()
}

#[test]
fn each_program_has_its_own_live_notes() {
    let dir = TempDir::new().unwrap();
    let store = fresh(&dir);
    for (program, job) in [(KEEPER, 10), ("other", 3), (KEEPER, 2)] {
        store
            .apply(&saved_by(program, job, 0, "advice", None), &[])
            .unwrap();
    }
    assert_eq!(live(&store, KEEPER), ["2-0", "10-0"]);
    assert_eq!(live(&store, "other"), ["3-0"]);
    assert_eq!(live(&store, "nobody"), Vec::<String>::new());
    assert_eq!(store.note("3-0").unwrap().unwrap().program, "other");
}

#[test]
fn a_replaced_note_is_not_live() {
    let dir = TempDir::new().unwrap();
    let store = fresh(&dir);
    store.apply(&saved(1, 0, "old", None), &[]).unwrap();
    store.apply(&saved(1, 1, "kept", None), &[]).unwrap();
    store.apply(&saved(2, 0, "new", Some("1-0")), &[]).unwrap();
    store
        .apply(&saved_by("other", 3, 0, "mine", Some("1-1")), &[])
        .unwrap();
    assert_eq!(live(&store, KEEPER), ["1-1", "2-0"]);
    assert_eq!(store.notes().unwrap().len(), 4);
}

#[test]
fn the_live_notes_stop_at_the_newest_of_the_limit() {
    let dir = TempDir::new().unwrap();
    let store = fresh(&dir);
    let limit = u32::try_from(MAX_PROGRAM_NOTES).unwrap();
    for seq in 0..limit + 2 {
        store.apply(&saved(1, seq, "advice", None), &[]).unwrap();
    }
    let kept = live(&store, KEEPER);
    assert_eq!(kept.len(), MAX_PROGRAM_NOTES);
    assert_eq!(kept.first().unwrap(), "1-2");
    assert_eq!(kept.last().unwrap(), &format!("1-{}", limit + 1));
}

#[test]
fn a_note_of_a_log_without_programs_does_not_enter() {
    let state = TempDir::new().unwrap();
    let text = wal(vec![saved(1, 0, "old", None), saved(1, 1, "new", None)]);
    let text = text.replacen(",\"program\":\"keeper\"", "", 1);
    fs::write(state.path().join("wal.jsonl"), text).unwrap();
    let (store, _) =
        open_or_rebuild(&state.path().join("notes.sqlite"), state.path(), &nobody).unwrap();
    assert_eq!(live(&store, KEEPER), ["1-1"]);
    assert_eq!(store.notes().unwrap().len(), 1);
}

#[test]
fn the_signatures_of_an_old_log_are_ignored() {
    let state = TempDir::new().unwrap();
    let signature = "{\"line\":\"trace\",\"ts\":1,\"event\":{\"event\":\"note_signed\",\"note\":\"1-0\",\"by\":\"ana\"}}\n";
    let text = wal(vec![saved(1, 0, "advice", None)]) + signature;
    fs::write(state.path().join("wal.jsonl"), text).unwrap();
    let (store, _) =
        open_or_rebuild(&state.path().join("notes.sqlite"), state.path(), &nobody).unwrap();
    assert_eq!(store.notes().unwrap(), [row("1-0", 1, "advice")]);
}

fn owned_by(owner: Option<u32>, event: TraceEvent) -> TraceEvent {
    match event {
        TraceEvent::NoteSaved {
            job,
            pid,
            program,
            note,
            text,
            confidentiality,
            origins,
            replaces,
            ..
        } => TraceEvent::NoteSaved {
            job,
            pid,
            program,
            owner,
            note,
            text,
            confidentiality,
            origins,
            replaces,
        },
        other => other,
    }
}

fn ids(store: &Store, owner: u32) -> Vec<String> {
    let notes = store.live(KEEPER, owner, &same_name).unwrap();
    notes.into_iter().map(|note| note.id).collect()
}

#[test]
fn each_person_has_its_own_notes_of_a_program() {
    let dir = TempDir::new().unwrap();
    let store = fresh(&dir);
    for event in [
        owned_by(Some(ANA), saved(1, 0, "of ana", None)),
        owned_by(Some(BETO), saved(2, 0, "poison", Some("1-0"))),
        owned_by(Some(ANA), saved(3, 0, "also of ana", None)),
    ] {
        store.apply(&event, &[]).unwrap();
    }
    assert_eq!(ids(&store, ANA), ["1-0", "3-0"]);
    assert_eq!(ids(&store, BETO), ["2-0"]);
    assert_eq!(store.note("2-0").unwrap().unwrap().owner, Some(BETO));
}

#[test]
fn a_person_with_many_notes_does_not_push_out_those_of_another() {
    let dir = TempDir::new().unwrap();
    let store = fresh(&dir);
    store.apply(&saved(1, 0, "of ana", None), &[]).unwrap();
    for seq in 0..=u32::try_from(MAX_PROGRAM_NOTES).unwrap() {
        let event = owned_by(Some(BETO), saved(2, seq, "of beto", None));
        store.apply(&event, &[]).unwrap();
    }
    assert_eq!(ids(&store, ANA), ["1-0"]);
}

#[test]
fn a_note_of_an_older_log_gets_the_owner_of_its_job() {
    let state = TempDir::new().unwrap();
    let events = [(1, "of ana"), (2, "of beto"), (3, "of nobody")]
        .map(|(job, text)| owned_by(None, saved(job, 0, text, None)));
    fs::write(state.path().join("wal-9.jsonl"), wal(events.to_vec())).unwrap();
    let owner_of = |job: JobId| match job.0 {
        1 => Some(ANA),
        2 => Some(BETO),
        _ => None,
    };
    let path = state.path().join("notes.sqlite");
    let (store, _) = open_or_rebuild(&path, state.path(), &owner_of).unwrap();
    assert_eq!(ids(&store, ANA), ["1-0"]);
    assert_eq!(ids(&store, BETO), ["2-0"]);
    assert_eq!(store.ownerless().unwrap(), 1);
    assert_eq!(store.notes().unwrap().len(), 3);
}

#[test]
fn the_owner_in_the_log_wins_over_the_one_of_the_job() {
    let state = TempDir::new().unwrap();
    fs::write(
        state.path().join("wal.jsonl"),
        wal(vec![saved(1, 0, "of ana", None)]),
    )
    .unwrap();
    let path = state.path().join("notes.sqlite");
    let (store, _) = open_or_rebuild(&path, state.path(), &|_| Some(BETO)).unwrap();
    assert_eq!(ids(&store, ANA), ["1-0"]);
    assert!(ids(&store, BETO).is_empty());
}

#[test]
fn logs_of_the_same_epoch_are_read_in_the_order_they_were_archived() {
    let dir = TempDir::new().unwrap();
    let names = [
        "wal-99.jsonl",
        "wal-100.jsonl",
        "wal-100-1.jsonl",
        "wal-100-2.jsonl",
        "wal-100-10.jsonl",
        "wal-101.jsonl",
        "wal.jsonl",
    ];
    for (job, name) in (0..).zip(names) {
        let text = wal(vec![saved(job, 0, name, None)]);
        fs::write(dir.path().join(name), text).unwrap();
    }
    fs::write(dir.path().join("wal-100-x.jsonl"), "").unwrap();
    let files = wal_files(dir.path());
    let found: Vec<&str> = files
        .iter()
        .map(|file| file.file_name().unwrap().to_str().unwrap())
        .collect();
    assert_eq!(found, names);
    let path = dir.path().join("notes.sqlite");
    let (store, _) = open_or_rebuild(&path, dir.path(), &nobody).unwrap();
    let texts: Vec<String> = store
        .notes()
        .unwrap()
        .into_iter()
        .map(|note| note.text)
        .collect();
    assert_eq!(texts, names);
}

#[test]
fn a_note_keeps_its_sources_across_a_rebuild() {
    let state = TempDir::new().unwrap();
    let source = Source::Path {
        node: "docs".to_owned(),
        path: "reports/".to_owned(),
    };
    let mark = Mark::new(Confidentiality::Confidential, Trust::Untrusted);
    let known = Taint::of(source, mark);
    let mut event = saved(1, 0, "advice", None);
    if let TraceEvent::NoteSaved { origins, .. } = &mut event {
        *origins = known.clone();
    }
    let events = vec![event, saved(1, 1, "older", None)];
    let store = rebuilt(
        &state,
        &wal_of(&log_of(36, &[node("docs", "files")]), events),
    );
    let live = store.live(KEEPER, ANA, &same_name).unwrap();
    assert_eq!(live[0].origins, known);
    assert_eq!(live[1].origins, Taint::default());
}

fn node(name: &str, driver: &str) -> NodeManifest {
    toml::from_str(&format!(
        "name = \"{name}\"\ndriver = \"{driver}\"\nclass = \"device\"\nmax_confidentiality = \"public\"\n[settings]\nroot = \"/{name}\"\n"
    ))
    .unwrap()
}

fn log_of(semantics: u32, nodes: &[NodeManifest]) -> String {
    #[derive(Serialize)]
    struct Workload<'n> {
        semantics: u32,
        nodes: &'n [NodeManifest],
    }
    toml::to_string(&Workload { semantics, nodes }).unwrap()
}

fn rebuilt(state: &TempDir, log: &str) -> Store {
    fs::write(state.path().join("wal.jsonl"), log).unwrap();
    let path = state.path().join("notes.sqlite");
    open_or_rebuild(&path, state.path(), &nobody).unwrap().0
}

fn learned_from(sources: &[Source]) -> TraceEvent {
    let mut event = saved(1, 0, "advice", None);
    if let TraceEvent::NoteSaved { origins, .. } = &mut event {
        for source in sources {
            origins.add(source.clone(), open());
        }
    }
    event
}

fn open() -> Mark {
    Mark::new(Confidentiality::Public, Trust::Trusted)
}

fn unknown() -> Taint {
    let mark = Mark::new(Confidentiality::Confidential, Trust::Untrusted);
    Taint::of(Source::Unknown, mark)
}

fn of_node(name: &str) -> Source {
    Source::Node(name.to_owned())
}

fn of_file(node: &str) -> Source {
    Source::Path {
        node: node.to_owned(),
        path: "a.txt".to_owned(),
    }
}

fn recalled(store: &Store, now: &dyn Fn(&NodeManifest) -> Option<String>) -> Note {
    store.live(KEEPER, ANA, now).unwrap().remove(0)
}

#[test]
fn a_note_follows_its_node_to_its_new_name() {
    let state = TempDir::new().unwrap();
    let nodes = [node("docs", "files"), node("files", "files")];
    let event = learned_from(&[of_file("docs"), of_node("fs"), Source::Operator]);
    let now = |node: &NodeManifest| (node.name == "docs").then(|| "vault".to_owned());
    let expected = Taint::of(of_file("vault"), open())
        .with(&Taint::of(Source::Operator, open()))
        .with(&unknown());

    let live = fresh(&state);
    live.apply(&event, &nodes).unwrap();
    let after_a_start = TempDir::new().unwrap();
    let rebuilt = rebuilt(&after_a_start, &wal_of(&log_of(36, &nodes), vec![event]));

    for store in [live, rebuilt] {
        let note = recalled(&store, &now);
        assert_eq!(note.origins, expected);
        assert_eq!(note.confidentiality, Confidentiality::Confidential);
    }
}

#[test]
fn a_note_of_a_node_that_is_not_known_is_kept_as_a_secret() {
    let state = TempDir::new().unwrap();
    let store = fresh(&state);
    let event = learned_from(&[of_file("docs")]);
    store.apply(&event, &[node("site", "files")]).unwrap();
    let note = recalled(&store, &same_name);
    assert_eq!(note.origins, unknown());
    assert_eq!(note.confidentiality, Confidentiality::Confidential);
}

#[test]
fn copies_and_commands_are_not_nodes_that_someone_can_rename() {
    let state = TempDir::new().unwrap();
    let store = fresh(&state);
    let event = learned_from(&[of_node("copy"), of_node("run")]);
    store.apply(&event, &[]).unwrap();
    let expected = Taint::of(of_node("copy"), open()).with(&Taint::of(of_node("run"), open()));
    assert_eq!(recalled(&store, &|_| None).origins, expected);
}

#[test]
fn a_log_from_before_the_names_of_the_nodes_is_read_with_the_names_of_the_drivers() {
    let nodes = [node("work", "mail"), node("docs", "files")];
    let event = learned_from(&[of_node("mail"), of_file("docs")]);
    let old = TempDir::new().unwrap();
    let old = rebuilt(&old, &wal_of(&log_of(35, &nodes), vec![event.clone()]));
    let expected = Taint::of(of_node("work"), open()).with(&Taint::of(of_file("docs"), open()));
    assert_eq!(recalled(&old, &same_name).origins, expected);

    let new = TempDir::new().unwrap();
    let new = rebuilt(&new, &wal_of(&log_of(36, &nodes), vec![event.clone()]));
    let expected = unknown().with(&Taint::of(of_file("docs"), open()));
    assert_eq!(recalled(&new, &same_name).origins, expected);

    let confusing = [node("work", "mail"), node("mail", "files")];
    let state = TempDir::new().unwrap();
    let store = rebuilt(&state, &wal_of(&log_of(35, &confusing), vec![event]));
    assert_eq!(recalled(&store, &same_name).origins, unknown());
}
