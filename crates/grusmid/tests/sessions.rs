#[path = "support/nodes.rs"]
mod nodes;
#[path = "../../grusmi-driver-mcp/tests/support/office.rs"]
mod office;
#[path = "../../grusmi-driver-mcp/tests/support/server.rs"]
mod server;
#[path = "support/signing.rs"]
mod signing;
mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use grusmi_abi::control::{Call, JobStatus, JobSummary};
use grusmi_abi::registry::RegistryView;
use grusmi_abi::session::SessionLook;
use office::Reply;
use serde_json::{Value, from_str, json};
use signing::{ANSWER, Bench, GUIDE, ask};
use support::{finished, install_program};
use tracing_subscriber::fmt::MakeWriter;

const ENDED: &str = "your session shop ended: sign in again with grusmi session start shop";
const AFTER_AN_HOUR: &str = "2027-01-01T13:00:30Z";
const ALMOST_AN_HOUR: &str = "2027-01-01T12:56:00Z";
const TWICE: &str = "Program twice\n\nIn parallel:\n  Look up \"a printer\" in docs.example, into first\n  Look up \"a screen\" in docs.example, into second\nTell the operator {second}\nReturn first\n";

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let mut log = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        log.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Log {
    type Writer = Log;

    fn make_writer(&'a self) -> Log {
        self.clone()
    }
}

fn files_under(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            found.push(path);
        }
    }
    found
}

fn session_file(bench: &Bench) -> PathBuf {
    bench.state.path().join("sessions").join("shop.json")
}

fn on_disk(bench: &Bench) -> Value {
    from_str(&fs::read_to_string(session_file(bench)).unwrap()).unwrap()
}

fn bearers(bench: &Bench) -> Vec<String> {
    let calls = bench.server.calls().into_iter();
    calls
        .map(|seen| seen.headers["authorization"].clone())
        .collect()
}

fn told(summary: &JobSummary) -> String {
    format!("{summary:?}")
}

#[tokio::test]
async fn a_person_signs_in_and_a_program_uses_the_session() {
    let bench = Bench::open().await;
    let wanted = bench.wanted();
    let first = bench.look(&wanted, &[]).await.unwrap();
    let SessionLook::Leave { address, .. } = first else {
        panic!("{first:?}");
    };
    assert_eq!(address, bench.place());
    let offer = bench.offered(&wanted).await.unwrap();
    assert_eq!(offer.sign_in_at, bench.place());
    assert_eq!(offer.scopes, ["read"]);
    let granted = bench.granted(&wanted).await.unwrap();
    assert_eq!(
        granted.signed_in.account.to_string(),
        "user u-1, workspace \"Bakery\""
    );
    assert!(bench.rows().await.is_empty());
    bench.keep("shop", &granted.digest).await.unwrap();
    bench.add_node().await;
    for source in [GUIDE, ANSWER] {
        install_program(bench.handle(), source).await;
    }
    let ended = bench.ended("guide").await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    assert_eq!(ended.output.as_deref(), Some("found it"));
    let ended = bench.ended("answer").await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    let token = on_disk(&bench)["tokens"]["access"].clone();
    let bearer = format!("Bearer {}", token.as_str().unwrap());
    assert_eq!(bearers(&bench), [bearer.clone(), bearer]);
    assert!(bench.office.renewals().is_empty());
    let row = bench.row().await;
    assert_eq!(row.nodes, ["tracker"]);
    assert_eq!(row.problem, None);
    let bench = bench.again().await;
    let ended = bench.ended("guide").await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    bench.close().await;
}

async fn everything_it_says(bench: &Bench) -> String {
    let calls = [Call::Registry, Call::Inbox, Call::Sessions, Call::Requests];
    let mut said = String::new();
    for call in calls {
        let answer: Value = ask(bench.handle(), call).await.unwrap();
        said.push_str(&answer.to_string());
    }
    said
}

#[tokio::test]
async fn the_keys_only_live_in_their_own_file() {
    let log = Log::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(log.clone())
        .finish();
    let _logged = tracing::subscriber::set_default(subscriber);
    let bench = Bench::ready().await;
    for source in [GUIDE, ANSWER] {
        install_program(bench.handle(), source).await;
    }
    let mut said = told(&bench.ended("guide").await);
    let mut echoed = bench.office.issued();
    echoed.retain(|secret| !secret.starts_with("code"));
    bench.server.on_call(move |seen| {
        server::failed(&format!("{} {echoed:?}", seen.headers["authorization"]))
    });
    let job = bench.started("answer").await.unwrap();
    let summary = finished(bench.handle().attach(job).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Failed);
    said.push_str(&told(&summary));
    let trace = bench.handle().call(Call::Trace { job }).await.unwrap();
    said.push_str(&trace.to_string());
    said.push_str(&everything_it_says(&bench).await);
    bench
        .server
        .on_call(|seen| server::text(&format!("It was {}", seen.headers["authorization"])));
    let summary = bench.ended("guide").await;
    assert_eq!(summary.output.as_deref(), Some("It was Bearer [secret]"));
    let view: RegistryView = ask(bench.handle(), Call::Registry).await.unwrap();
    let process = view.nodes[0].process.as_ref().unwrap();
    let command = fs::read(format!("/proc/{}/cmdline", process.pid.unwrap())).unwrap();
    said.push_str(&String::from_utf8_lossy(&command));
    bench.clock.set(AFTER_AN_HOUR);
    said.push_str(&told(&bench.ended("guide").await));
    bench.office.revoke();
    bench.clock.set("2027-01-01T15:00:00Z");
    said.push_str(&told(&bench.ended("guide").await));
    said.push_str(&everything_it_says(&bench).await);
    said.push_str(&String::from_utf8_lossy(
        &log.0.lock().unwrap_or_else(PoisonError::into_inner),
    ));
    assert!(bench.office.issued().len() >= 5);
    assert!(!said.contains("hunter2"), "{said}");
    assert!(said.contains("[secret]"), "{said}");
    for path in files_under(bench.state.path()) {
        let bytes = fs::read(&path).unwrap();
        let shown = path.display().to_string();
        assert!(!shown.contains("hunter2"), "{shown}");
        let has_keys = String::from_utf8_lossy(&bytes).contains("hunter2");
        assert!(!has_keys || path == session_file(&bench), "{shown}");
    }
    bench.close().await;
}

#[tokio::test]
async fn the_file_of_a_session_is_only_for_its_owner() {
    let bench = Bench::open().await;
    bench.sign_in().await;
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let file = session_file(&bench);
    assert_eq!(mode(&file), 0o600);
    assert_eq!(mode(file.parent().unwrap()), 0o700);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let left = file.with_file_name("shop.json.new");
    fs::write(&left, "{}").unwrap();
    fs::write(file.with_file_name("broken.json"), "{ \"at-hunter2\"").unwrap();
    let bench = bench.again().await;
    assert!(!left.exists());
    assert_eq!(mode(&file), 0o600);
    let warnings = bench.daemon.warnings.join("\n");
    assert!(
        warnings.contains("broken.json` cannot be read"),
        "{warnings}"
    );
    assert!(!warnings.contains("hunter2"), "{warnings}");
    assert_eq!(bench.rows().await.len(), 1);
    bench.close().await;
}

#[tokio::test]
async fn a_key_is_renewed_before_it_ends() {
    let bench = Bench::ready().await;
    install_program(bench.handle(), GUIDE).await;
    let first = on_disk(&bench)["tokens"].clone();
    bench.clock.set(ALMOST_AN_HOUR);
    let ended = bench.ended("guide").await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    let second = on_disk(&bench)["tokens"].clone();
    assert_eq!(bench.office.renewals().len(), 1);
    assert_eq!(
        bench.office.renewals()[0]["refresh_token"],
        first["refresh"].as_str().unwrap()
    );
    assert_ne!(first["access"], second["access"]);
    assert_ne!(first["refresh"], second["refresh"]);
    assert_eq!(second["unanswered"], 0);
    let bearer = format!("Bearer {}", second["access"].as_str().unwrap());
    assert_eq!(bearers(&bench), [bearer]);
    bench.close().await;
}

#[tokio::test]
async fn two_uses_at_once_renew_it_once() {
    let bench = Bench::ready().await;
    install_program(bench.handle(), TWICE).await;
    bench.clock.set(AFTER_AN_HOUR);
    bench
        .office
        .change(|script| script.delay = Duration::from_millis(200));
    let (one, other) = tokio::join!(bench.ended("twice"), bench.ended("twice"));
    assert_eq!(one.status, JobStatus::Done, "{one:?}");
    assert_eq!(other.status, JobStatus::Done, "{other:?}");
    assert_eq!(bench.server.calls().len(), 4);
    assert_eq!(bench.office.renewals().len(), 1);
    bench.close().await;
}

#[tokio::test]
async fn a_key_that_the_server_refuses_is_renewed_and_the_call_goes_once() {
    let bench = Bench::ready().await;
    install_program(bench.handle(), ANSWER).await;
    bench.clock.set("2027-01-01T12:10:00Z");
    bench.office.expire_keys();
    let ended = bench.ended("answer").await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    assert_eq!(bench.server.calls().len(), 1);
    assert_eq!(bench.office.renewals().len(), 1);
    bench.office.expire_keys();
    let ended = bench.ended("answer").await;
    assert_eq!(ended.status, JobStatus::Failed);
    assert!(told(&ended).contains("it was just renewed"), "{ended:?}");
    assert_eq!(bench.office.renewals().len(), 1);
    assert_eq!(bench.server.calls().len(), 1);
    assert_eq!(bench.row().await.problem, None);
    bench.close().await;
}

#[tokio::test]
async fn a_session_that_the_server_no_longer_takes_ends() {
    let bench = Bench::ready().await;
    install_program(bench.handle(), ANSWER).await;
    bench.clock.set(AFTER_AN_HOUR);
    bench.office.revoke();
    let ended = bench.ended("answer").await;
    assert_eq!(ended.status, JobStatus::Failed);
    assert!(told(&ended).contains(ENDED), "{ended:?}");
    assert!(bench.server.calls().is_empty());
    let kept = on_disk(&bench);
    assert_eq!(kept["tokens"], Value::Null);
    let problem = bench.row().await.problem.unwrap();
    assert_eq!(problem, "the server no longer takes it (invalid_grant)");
    assert_eq!(bench.started("answer").await.unwrap_err(), ENDED);
    assert_eq!(bench.office.renewals().len(), 1);
    bench.close().await;
}

#[tokio::test]
async fn an_answer_lost_once_is_asked_again_and_twice_ends_the_session() {
    let bench = Bench::ready().await;
    install_program(bench.handle(), GUIDE).await;
    bench.clock.set(ALMOST_AN_HOUR);
    bench
        .office
        .change(|script| script.tokens.push_back(Reply::GrantAndCut));
    let ended = bench.ended("guide").await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    assert_eq!(on_disk(&bench)["tokens"]["unanswered"], 1);
    bench.clock.set(AFTER_AN_HOUR);
    let ended = bench.ended("guide").await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    assert_eq!(on_disk(&bench)["tokens"]["unanswered"], 0);
    assert_eq!(bench.office.renewals().len(), 2);
    bench.clock.set("2027-01-01T15:00:00Z");
    bench
        .office
        .change(|script| script.tokens.extend([Reply::Cut, Reply::Cut]));
    let ended = bench.ended("guide").await;
    assert!(
        told(&ended).contains("could not be renewed now"),
        "{ended:?}"
    );
    let ended = bench.ended("guide").await;
    assert!(
        told(&ended).contains("could not be renewed now"),
        "{ended:?}"
    );
    assert_eq!(bench.office.renewals().len(), 3);
    bench.clock.set("2027-01-01T15:01:00Z");
    let ended = bench.ended("guide").await;
    assert!(told(&ended).contains(ENDED), "{ended:?}");
    assert_eq!(bench.started("guide").await.unwrap_err(), ENDED);
    assert_eq!(bench.office.renewals().len(), 4);
    bench.close().await;
}

#[tokio::test]
async fn a_server_that_is_down_does_not_end_the_session() {
    let bench = Bench::ready().await;
    install_program(bench.handle(), GUIDE).await;
    for minute in 1..4 {
        bench.clock.set(&format!("2027-01-01T13:0{minute}:00Z"));
        bench
            .office
            .change(|script| script.tokens.push_back(office::say(503, &json!({}))));
        let ended = bench.ended("guide").await;
        assert!(
            told(&ended).contains("could not be renewed now"),
            "{ended:?}"
        );
    }
    bench.clock.set("2027-01-01T13:04:00Z");
    let ended = bench.ended("guide").await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    bench.close().await;
}

#[tokio::test]
async fn a_daemon_cut_in_the_middle_of_a_renewal_tries_once_more() {
    let bench = Bench::ready().await;
    install_program(bench.handle(), GUIDE).await;
    bench.clock.set(AFTER_AN_HOUR);
    bench
        .office
        .change(|script| script.tokens.push_back(Reply::Hang));
    bench.started("guide").await.unwrap();
    for _ in 0..500 {
        if !bench.office.renewals().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(on_disk(&bench)["tokens"]["unanswered"], 1);
    let bench = bench.again().await;
    let ended = bench.ended("guide").await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    let renewals = bench.office.renewals();
    assert_eq!(renewals[0]["refresh_token"], renewals[1]["refresh_token"]);
    assert_eq!(on_disk(&bench)["tokens"]["unanswered"], 0);
    bench.close().await;
}

#[tokio::test]
async fn a_renewal_with_another_account_or_more_permissions_ends_the_session() {
    let changes: [fn(&mut office::Script); 2] = [
        |script| script.renewed_account = json!({ "user_id": "u-2" }),
        |script| script.grants = Some("read admin".to_owned()),
    ];
    let reasons = [
        "the server changed its account, and nobody signed in again",
        "the server gave it more permissions, admin, and nobody signed in again",
    ];
    for (change, reason) in changes.into_iter().zip(reasons) {
        let bench = Bench::ready().await;
        install_program(bench.handle(), ANSWER).await;
        bench.clock.set(AFTER_AN_HOUR);
        bench.office.change(change);
        let ended = bench.ended("answer").await;
        assert!(told(&ended).contains(ENDED), "{ended:?}");
        assert!(bench.server.calls().is_empty());
        assert_eq!(bench.row().await.problem.as_deref(), Some(reason));
        assert_eq!(bench.office.visits("/revoke").len(), 1);
        bench.close().await;
    }
}

#[tokio::test]
async fn a_key_without_renewal_lasts_what_the_server_said() {
    let bench = Bench::open().await;
    bench.office.change(|script| script.gives_refresh = false);
    let granted = bench.granted(&bench.wanted()).await.unwrap();
    assert!(!granted.renews);
    bench.keep("shop", &granted.digest).await.unwrap();
    bench.add_node().await;
    install_program(bench.handle(), GUIDE).await;
    let renew = Call::SessionRenew {
        name: "shop".to_owned(),
    };
    let refused = ask::<Value>(bench.handle(), renew).await.unwrap_err();
    assert!(
        refused.contains("the server gave no way to renew it"),
        "{refused}"
    );
    bench.clock.set("2027-01-01T12:59:30Z");
    let ended = bench.ended("guide").await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    bench.clock.set(AFTER_AN_HOUR);
    assert_eq!(bench.started("guide").await.unwrap_err(), ENDED);
    assert!(bench.office.renewals().is_empty());
    let told: Value = ask(bench.handle(), Call::Inbox).await.unwrap();
    assert_eq!(
        told[0]["reason"],
        "its time passed, and the server gave no way to renew it"
    );
    bench.close().await;
}

#[tokio::test]
async fn a_renewal_that_cannot_be_noted_is_not_asked() {
    let bench = Bench::ready().await;
    install_program(bench.handle(), GUIDE).await;
    let staged = session_file(&bench).with_file_name("shop.json.new");
    fs::create_dir(&staged).unwrap();
    for minute in 1..4 {
        bench.clock.set(&format!("2027-01-01T13:0{minute}:00Z"));
        let ended = bench.ended("guide").await;
        assert!(told(&ended).contains("cannot write"), "{ended:?}");
    }
    assert!(bench.office.renewals().is_empty());
    assert_eq!(bench.row().await.problem, None);
    fs::remove_dir(&staged).unwrap();
    bench.clock.set("2027-01-01T13:04:00Z");
    let ended = bench.ended("guide").await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    bench.close().await;
}

#[tokio::test]
async fn a_person_renews_and_ends_a_session() {
    let bench = Bench::ready().await;
    install_program(bench.handle(), GUIDE).await;
    let named = |name: &str| name.to_owned();
    let renew = Call::SessionRenew {
        name: named("shop"),
    };
    ask::<Value>(bench.handle(), renew).await.unwrap();
    assert_eq!(bench.office.renewals().len(), 1);
    let end = Call::SessionEnd {
        name: named("shop"),
    };
    let ended: Value = ask(bench.handle(), end.clone()).await.unwrap();
    assert_eq!(ended["is_closed_there"], true);
    assert_eq!(ended["nodes"], json!(["tracker"]));
    assert_eq!(bench.office.visits("/revoke").len(), 1);
    assert!(!session_file(&bench).exists());
    assert!(bench.rows().await.is_empty());
    assert_eq!(bench.started("guide").await.unwrap_err(), ENDED);
    let gone = ask::<Value>(bench.handle(), end).await.unwrap_err();
    assert!(gone.contains("there is no session `shop`"), "{gone}");
    bench.close().await;
}
