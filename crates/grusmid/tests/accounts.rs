#[path = "../../grusmi-egress/tests/support/mod.rs"]
mod egress;
#[path = "support/nodes.rs"]
mod nodes;
#[path = "../../grusmi-driver-mail/tests/support/postbox.rs"]
mod postbox;
mod support;

use std::fs;

use grusmi_abi::control::{Access, Call, Client, JobStatus, JobSummary, REJECTED, RpcError};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::{JobId, NodeManifest};
use grusmid::{ApiError, Handle, Started};
use nodes::{add_node, ask, launch, stopped};
use postbox::Postbox;
use serde_json::{Value, from_value};
use support::{finished, install_driver, install_program, operator, packaged, run, wait_until};
use tempfile::TempDir;

const WORK: &str = "me@work.example.com";
const HOME: &str = "me@home.example.com";
const WARN: &str = "Program warn\n\nSend \"It rains.\" to team@example.com\nReturn \"done\"\n";
const LATER: &str = "Program later\n\nAsk the operator \"Go on?\", into answer\nSend \"It rains.\" to team@example.com\nReturn answer\n";

struct Office {
    daemon: Started,
    work: Postbox,
    home: Postbox,
    _state: TempDir,
    _keys: TempDir,
}

fn mail(name: &str, from: &str, postbox: &Postbox) -> NodeManifest {
    let (server, root) = (postbox.address, postbox.root());
    toml::from_str(&format!(
        "name = \"{name}\"\ndriver = \"mail\"\nclass = \"device\"\nmax_confidentiality = \"public\"\nsecrets = [\"smtp\"]\npaths = [\"{root}\"]\n[settings]\nserver = \"{server}\"\nfrom = \"{from}\"\nto = \"team@example.com\"\nca_file = \"{root}\"\n"
    ))
    .unwrap()
}

impl Office {
    async fn open() -> Office {
        let (state, keys) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let key = keys.path().join("smtp");
        fs::write(&key, "hunter2-hunter2\n").unwrap();
        let secrets = format!("[secrets.smtp]\nfrom_file = {key:?}\n");
        let office = Office {
            daemon: launch(&state, &secrets).await,
            work: Postbox::open().await,
            home: Postbox::open().await,
            _state: state,
            _keys: keys,
        };
        install_driver(office.handle(), packaged("grusmi-driver-mail", "mail")).await;
        add_node(office.handle(), &office.at_work("work")).await;
        office
    }

    fn handle(&self) -> &Handle {
        &self.daemon.handle
    }

    fn at_work(&self, name: &str) -> NodeManifest {
        mail(name, WORK, &self.work)
    }

    fn at_home(&self, name: &str) -> NodeManifest {
        mail(name, HOME, &self.home)
    }

    fn sent(&self) -> (usize, usize) {
        (self.work.visits().len(), self.home.visits().len())
    }
}

async fn start(handle: &Handle, name: &str) -> Result<JobId, RpcError> {
    let call = Call::RunProgram {
        name: name.to_owned(),
        digest: None,
        arguments: [].into(),
        confidential: Vec::new(),
        request_id: None,
    };
    let launched = handle.registry(operator(), call).await?;
    Ok(from_value(launched["job"].clone()).unwrap())
}

async fn ended(handle: &Handle, job: JobId) -> JobSummary {
    finished(handle.attach(job).await.unwrap()).await
}

async fn removed(handle: &Handle, node: &str) {
    let name = node.to_owned();
    ask(handle, Call::NodeRemove { name }).await;
}

async fn asked(handle: &Handle) -> Vec<(String, String)> {
    let inbox: Vec<InboxItem> = from_value(ask(handle, Call::Inbox).await).unwrap();
    let installs = inbox.into_iter().filter_map(|item| match item {
        InboxItem::Install { id, digest, .. } => Some((id, digest)),
        _ => None,
    });
    installs.collect()
}

async fn approve_the_change(handle: &Handle) -> Value {
    let waiting = asked(handle).await;
    let [(id, digest)] = waiting.as_slice() else {
        panic!("{waiting:?}");
    };
    let (id, digest) = (id.clone(), digest.clone());
    ask(handle, Call::RequestApprove { id, digest }).await
}

async fn waits(handle: &Handle, job: JobId) {
    wait_until(handle, |result| {
        let mut rows = result.jobs.iter();
        rows.any(|row| row.job == job && row.state == "waiting")
    })
    .await;
}

async fn reply(handle: &Handle, job: JobId) {
    let reply = Call::Reply {
        job,
        text: "yes".to_owned(),
        question: None,
        pid: None,
        public: true,
    };
    handle.call(reply).await.unwrap();
}

#[tokio::test]
async fn an_approved_program_never_sends_from_the_node_that_takes_the_place_of_its_own() {
    let office = Office::open().await;
    let handle = office.handle();
    install_program(handle, WARN).await;
    removed(handle, "work").await;
    add_node(handle, &office.at_home("home")).await;

    let refused = start(handle, "warn").await.unwrap_err();

    assert_eq!(refused.code, REJECTED, "{refused:?}");
    assert!(
        refused
            .message
            .contains("goes through a node that changed since the program was approved"),
        "{refused:?}"
    );
    assert_eq!(office.sent(), (0, 0));
    stopped(office.daemon).await;
}

#[tokio::test]
async fn another_account_with_the_same_name_waits_for_an_approval_that_shows_it() {
    let office = Office::open().await;
    let handle = office.handle();
    let job = run(handle, "warn", WARN).await;
    assert_eq!(ended(handle, job).await.status, JobStatus::Done);
    assert_eq!(office.sent(), (1, 0));
    add_node(handle, &office.at_home("work")).await;

    let refused = start(handle, "warn").await.unwrap_err();

    let accounts = format!("from was {WORK} and is {HOME}");
    assert!(refused.message.contains(&accounts), "{refused:?}");
    assert!(
        refused
            .message
            .ends_with("; see the change and approve it in grusmi inbox"),
        "{refused:?}"
    );
    assert_eq!(office.sent(), (1, 0));

    approve_the_change(handle).await;
    let job = start(handle, "warn").await.unwrap();
    assert_eq!(ended(handle, job).await.status, JobStatus::Done);
    assert_eq!(office.sent(), (1, 1));
    stopped(office.daemon).await;
}

#[tokio::test]
async fn a_job_that_waits_never_sends_from_an_account_that_changed_meanwhile() {
    let office = Office::open().await;
    let handle = office.handle();
    let job = run(handle, "later", LATER).await;
    waits(handle, job).await;
    add_node(handle, &office.at_home("work")).await;

    reply(handle, job).await;

    let summary = ended(handle, job).await;
    assert_eq!(summary.status, JobStatus::Failed, "{summary:?}");
    assert_eq!(office.sent(), (0, 0));
    stopped(office.daemon).await;
}

#[tokio::test]
async fn admitting_someone_else_or_waiting_longer_asks_for_nothing() {
    let office = Office::open().await;
    let handle = office.handle();
    install_program(handle, LATER).await;
    let job = start(handle, "later").await.unwrap();
    waits(handle, job).await;
    let mut wider = office.at_work("work");
    let settings = [
        ("to", "team@example.com, ana@example.com"),
        ("timeout_secs", "20"),
    ];
    wider
        .settings
        .extend(settings.map(|(name, value)| (name.to_owned(), value.to_owned())));
    add_node(handle, &wider).await;

    reply(handle, job).await;

    assert_eq!(ended(handle, job).await.status, JobStatus::Done);
    assert_eq!(asked(handle).await, []);
    let again = start(handle, "later").await.unwrap();
    waits(handle, again).await;
    reply(handle, again).await;
    assert_eq!(ended(handle, again).await.status, JobStatus::Done);
    assert_eq!(office.sent(), (2, 0));
    stopped(office.daemon).await;
}

#[tokio::test]
async fn a_client_is_told_that_the_node_changed_but_not_its_settings() {
    let office = Office::open().await;
    let handle = office.handle();
    install_program(handle, WARN).await;
    let client = Client {
        uid: 4242,
        exe: None,
    };
    let allow = Call::Allow {
        program: "warn".to_owned(),
        uid: client.uid,
        exe: None,
        access: Access::Launch,
    };
    handle.call(allow).await.unwrap();
    add_node(handle, &office.at_home("work")).await;

    let refused = handle.describe(client, "warn".to_owned()).await;

    let Err(ApiError::FailedPrecondition(told)) = refused else {
        panic!("{refused:?}");
    };
    assert!(told.contains("goes through a node that changed"), "{told}");
    assert!(!told.contains("example.com"), "{told}");
    stopped(office.daemon).await;
}
