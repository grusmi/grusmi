#[path = "../../grusmi-egress/tests/support/mod.rs"]
mod egress;
#[path = "../../grusmi-driver-mail/tests/support/postbox.rs"]
mod postbox;
mod support;

use std::collections::BTreeMap;
use std::fs;
use std::time::Duration;

use egress::Capture;
use grusmi_abi::control::{Call, JobStatus, ProgramRow, REJECTED, RpcError};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::{Item, JobId};
use grusmi_runtime::Cores;
use grusmid::{DriverPool, Drivers, Handle, Link, LinkRequest, Started, start};
use postbox::{Moment, Postbox, Received};
use serde_json::{Value, from_value, json};
use support::{
    Reply, call, crash, decide, driver_pool, exit, finished, install_driver, install_program,
    operator, packaged, run, run_installed, scripted, with_file,
};
use tempfile::TempDir;

const KEY: &str = "hunter2-hunter2";
const BODY: &str = "Heavy rain today";
const SUBJECT: &str = "Move the work";
const NOTICE: &str = "Program notice\n\nSend \"Heavy rain today\" to team@example.com about \"Move the work\"\nReturn \"told\"\n";
const HERALD: &str = "Program herald\n\nAgent using mail to send to team@example.com, up to 20 actions and 2 messages, into notes:\n  Tell the team.\nReturn notes\n";

struct WithMail(Cores, DriverPool);

impl Drivers for WithMail {
    fn link(&mut self, request: LinkRequest<'_>) -> Result<Link, String> {
        if request.node.driver == "mail" {
            self.1.link(request)
        } else {
            self.0.link(request)
        }
    }
}

fn node(postbox: &Postbox, root: &str, to: &str) -> String {
    let server = postbox.address;
    format!(
        "[[nodes]]\nname = \"mail\"\ndriver = \"mail\"\nclass = \"device\"\nmax_confidentiality = \"public\"\nsecrets = [\"smtp\"]\npaths = [{root:?}]\n[nodes.settings]\nserver = \"{server}\"\nfrom = \"kernel@example.com\"\nca_file = {root:?}\nto = {to:?}\n"
    )
}

const TEAM: &str = "team@example.com";

async fn daemon(state: &TempDir, nodes: &str, replies: Vec<Reply>) -> Started {
    let key = state.path().join("smtp");
    fs::write(&key, KEY).unwrap();
    let file = format!("{nodes}\n[secrets.smtp]\nfrom_file = {key:?}\n");
    let drivers = WithMail(scripted(vec![("herald", replies)]).0, driver_pool(state));
    start(with_file(state, &file), drivers).await.unwrap()
}

async fn equipped(state: &TempDir, nodes: &str, replies: Vec<Reply>) -> Started {
    let daemon = daemon(state, nodes, replies).await;
    install_driver(&daemon.handle, packaged("grusmi-driver-mail", "mail")).await;
    daemon
}

async fn ask(handle: &Handle, call: Call) -> Result<Value, RpcError> {
    handle.registry(operator(), call).await
}

async fn until_the_message_is_written(postbox: &Postbox) {
    for _ in 0..500 {
        if postbox
            .visits()
            .first()
            .is_some_and(|visit| visit.data.contains("\r\n\r\n"))
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no message came: {:?}", postbox.visits());
}

fn identifier(visit: &Received) -> &str {
    let mut lines = visit.data.lines();
    lines
        .find(|line| line.starts_with("Message-ID: "))
        .unwrap_or_else(|| panic!("{visit:?}"))
}

async fn asked(handle: &Handle) -> Vec<String> {
    let items: Vec<InboxItem> = from_value(ask(handle, Call::Inbox).await.unwrap()).unwrap();
    items
        .into_iter()
        .filter_map(|item| match item {
            InboxItem::Approval { request, .. } => Some(request),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_restart_in_the_middle_of_a_message_asks_before_it_is_sent_again() {
    let state = TempDir::new().unwrap();
    let postbox = Postbox::answering_first(Moment::Message, postbox::Reply::Silence).await;
    let file = node(&postbox, &postbox.root(), TEAM);
    let send = |step, text: &str| call(step, "mail.send", json!({ "text": text }));
    let first = equipped(&state, &file, vec![send(0, "one")]).await;
    let job = run(&first.handle, "herald", HERALD).await;
    until_the_message_is_written(&postbox).await;
    crash(first).await;

    let replies = vec![send(1, "two"), send(2, "three"), exit(3, "told")];
    let second = daemon(&state, &file, replies).await;
    assert_eq!(
        asked(&second.handle).await,
        [
            "repeat mail.send team@example.com, subject herald, text of 3 bytes, which a restart interrupted: it may have arrived already"
        ]
    );
    assert_eq!(postbox.visits().len(), 1);
    decide(&second.handle, job, false).await;
    let summary = finished(second.handle.attach(job).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");

    let visits = postbox.visits();
    let [cut, again, other] = visits.as_slice() else {
        panic!("{visits:?}");
    };
    assert_eq!(identifier(cut), identifier(again));
    assert_ne!(identifier(cut), identifier(other));
    for (visit, text) in [(cut, "one"), (again, "one"), (other, "two")] {
        assert!(visit.data.trim_end().ends_with(text), "{visit:?}");
    }
}

#[tokio::test]
async fn the_log_of_the_daemon_has_neither_the_secret_nor_the_message() {
    let (log, _guard) = Capture::start();
    let refused = postbox::Reply::text("535 5.7.8 hunter2-hunter2 is not a key\r\n");
    let stranger = Postbox::open().await;
    for (postbox, root, is_sent) in [
        (Postbox::open().await, None, true),
        (
            Postbox::answering(Moment::Login, refused).await,
            None,
            false,
        ),
        (Postbox::open().await, Some(stranger.root()), false),
    ] {
        let state = TempDir::new().unwrap();
        let root = root.unwrap_or_else(|| postbox.root());
        let daemon = equipped(&state, &node(&postbox, &root, TEAM), Vec::new()).await;
        let job = run(&daemon.handle, "notice", NOTICE).await;
        let summary = finished(daemon.handle.attach(job).await.unwrap()).await;
        assert_eq!(summary.status == JobStatus::Done, is_sent, "{summary:?}");
        daemon.handle.stop();
        daemon.task.await.unwrap().unwrap();
    }
    let text = log.text();
    assert!(text.contains("tool started"), "{text}");
    for hidden in [KEY, "AUTH PLAIN", BODY, SUBJECT] {
        assert!(!text.contains(hidden), "{hidden}");
    }
}

async fn add(handle: &Handle, node: &str, to: &str) -> Result<Value, RpcError> {
    let file = format!("{node}\n[secrets.smtp]\nfrom_env = \"SMTP\"\n");
    let mut manifest = support::parse_file(&file).nodes.remove(0);
    manifest.settings.insert("to".to_owned(), to.to_owned());
    let approve = Some(manifest.digest());
    let call = Call::NodeAdd {
        manifest: Box::new(manifest),
        approve,
    };
    ask(handle, call).await
}

#[tokio::test]
async fn a_node_that_sends_needs_to_say_to_whom() {
    let state = TempDir::new().unwrap();
    let postbox = Postbox::open().await;
    let daemon = equipped(&state, "", Vec::new()).await;
    let node = node(&postbox, &postbox.root(), "");
    for (to, problem) in [
        (
            "",
            "node `mail` needs the setting `to`: to whom `mail.send` may send, with commas between them",
        ),
        (
            " ",
            "node `mail` needs the setting `to`: to whom `mail.send` may send, with commas between them",
        ),
        (
            "team@example.com,",
            "node `mail`: the setting `to` has \"\", which is not an email address",
        ),
        (
            "team@example.com, ana",
            "node `mail`: the setting `to` has \"ana\", which is not an email address",
        ),
    ] {
        let refused = add(&daemon.handle, &node, to).await.unwrap_err();
        assert_eq!(refused, RpcError::new(REJECTED, problem));
    }
    let install = Call::ProgramInstall {
        source: NOTICE.to_owned(),
        approve: None,
        parts: BTreeMap::new(),
    };
    assert!(ask(&daemon.handle, install).await.is_err());
    add(&daemon.handle, &node, TEAM).await.unwrap();
    install_program(&daemon.handle, NOTICE).await;
}

#[tokio::test]
async fn a_program_stops_when_the_node_no_longer_admits_its_destination() {
    let state = TempDir::new().unwrap();
    let postbox = Postbox::open().await;
    let node = node(&postbox, &postbox.root(), TEAM);
    let daemon = equipped(&state, &node, Vec::new()).await;
    let handle = &daemon.handle;
    install_program(handle, NOTICE).await;

    add(handle, &node, "ana@example.com").await.unwrap();
    let problem = "program `notice`: line 3: the node `mail` does not admit team@example.com for `mail.send`: its operator can add it to the setting `to`";
    let rows: Vec<ProgramRow> = from_value(handle.call(Call::Programs).await.unwrap()).unwrap();
    assert_eq!(rows[0].problem.as_deref(), Some(problem));
    let launch = Call::RunProgram {
        name: "notice".to_owned(),
        digest: None,
        arguments: Default::default(),
        confidential: Vec::new(),
        request_id: None,
    };
    let refused = ask(handle, launch).await.unwrap_err();
    assert_eq!(refused, RpcError::new(REJECTED, problem));
    assert!(postbox.visits().is_empty());

    add(handle, &node, "team@EXAMPLE.com").await.unwrap();
    let job = run_installed(handle, "notice").await;
    let summary = finished(handle.attach(job).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert_eq!(postbox.visits().len(), 1);
}

const TOUR: &str = "Program tour\nInput cities (public): x, as a list of text\n\nFor each city in {cities}, up to 2 messages:\n  Send \"Heavy rain today\" to team@example.com about {city}\nReturn \"told\"\n";
const ASKING: &str = "[profiles.guarded]\n[[profiles.guarded.rules]]\nname = \"messages\"\nop = \"mail.send\"\naction = \"ask\"\ntimeout = \"10m\"\n\n[users.cli]\ncapabilities = [\"tool:*\", \"resource:*\"]\nprofile = \"guarded\"\n\n";

async fn asked_by_item(handle: &Handle) -> Vec<(Option<Item>, String)> {
    for _ in 0..500 {
        let items = ask(handle, Call::Inbox).await.unwrap();
        let items: Vec<InboxItem> = from_value(items).unwrap();
        if !items.is_empty() {
            let asked = items.into_iter().map(|item| match item {
                InboxItem::Approval { item, request, .. } => (item, request),
                other => panic!("{other:?}"),
            });
            return asked.collect();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("nothing was asked");
}

fn asking_about(number: u32, city: &str) -> Vec<(Option<Item>, String)> {
    let request =
        format!("mail.send team@example.com, subject {city}, text of 16 bytes (rule messages)");
    vec![(Some(Item { number, total: 2 }), request)]
}

#[tokio::test]
async fn the_approval_of_a_message_says_which_item_sends_it_also_after_a_restart() {
    let state = TempDir::new().unwrap();
    let postbox = Postbox::open().await;
    let file = format!("{ASKING}{}", node(&postbox, &postbox.root(), TEAM));
    let first = equipped(&state, &file, Vec::new()).await;
    install_program(&first.handle, TOUR).await;
    let launching = Call::RunProgram {
        name: "tour".to_owned(),
        digest: None,
        arguments: [("cities".to_owned(), r#"["Lima","Quito"]"#.to_owned())].into(),
        confidential: Vec::new(),
        request_id: None,
    };
    ask(&first.handle, launching).await.unwrap();
    assert_eq!(asked_by_item(&first.handle).await, asking_about(1, "Lima"));
    decide(&first.handle, JobId(1), false).await;
    until_the_message_is_written(&postbox).await;
    assert_eq!(asked_by_item(&first.handle).await, asking_about(2, "Quito"));
    crash(first).await;

    let second = daemon(&state, &file, Vec::new()).await;
    assert_eq!(
        asked_by_item(&second.handle).await,
        asking_about(2, "Quito")
    );
    decide(&second.handle, JobId(1), false).await;
    let summary = finished(second.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    let subjects: Vec<String> = postbox
        .visits()
        .iter()
        .filter_map(|visit| visit.data.lines().find(|line| line.starts_with("Subject:")))
        .map(str::to_owned)
        .collect();
    assert_eq!(subjects, ["Subject: Lima", "Subject: Quito"]);
}
