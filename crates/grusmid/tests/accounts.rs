#[path = "../../grusmi-egress/tests/support/mod.rs"]
mod egress;
#[path = "support/nodes.rs"]
mod nodes;
#[path = "../../grusmi-driver-mail/tests/support/postbox.rs"]
mod postbox;
#[path = "support/provider.rs"]
mod provider;
mod support;

use std::fs;
use std::path::Path;

use grusmi_abi::control::{Access, Call, Client, Installed, JobStatus, JobSummary, RpcError};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::review::Through;
use grusmi_abi::{JobId, NodeManifest};
use grusmid::{ApiError, Handle, Started};
use nodes::{add_node, ask, core, entry, launch, stopped};
use postbox::Postbox;
use provider::{Provider, Turn};
use serde_json::{Value, from_value, json};
use support::{
    crash, finished, install_driver, install_program, openai, operator, packaged, run, wait_until,
};
use tempfile::TempDir;

const WORK: &str = "me@work.example.com";
const HOME: &str = "me@home.example.com";
const WARN: &str = "Program warn\n\nSend \"It rains.\" to team@example.com\nReturn \"done\"\n";
const LATER: &str = "Program later\n\nAsk the operator \"Go on?\", into answer\nSend \"It rains.\" to team@example.com\nReturn answer\n";

struct Office {
    daemon: Started,
    work: Postbox,
    home: Postbox,
    file: String,
    state: TempDir,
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
        Office::with("").await
    }

    async fn with(rest: &str) -> Office {
        let (state, keys) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let key = keys.path().join("smtp");
        fs::write(&key, "hunter2-hunter2\n").unwrap();
        let file = format!("{rest}\n[secrets.smtp]\nfrom_file = {key:?}\n");
        let office = Office {
            daemon: launch(&state, &file).await,
            work: Postbox::open().await,
            home: Postbox::open().await,
            file,
            state,
            _keys: keys,
        };
        install_driver(office.handle(), packaged("grusmi-driver-mail", "mail")).await;
        add_node(office.handle(), &office.at_work("work")).await;
        office
    }

    async fn again(self) -> Office {
        crash(self.daemon).await;
        Office {
            daemon: launch(&self.state, &self.file).await,
            ..self
        }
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

    let job = start(handle, "warn").await.unwrap();

    let summary = ended(handle, job).await;
    assert_eq!(summary.status, JobStatus::Failed, "{summary:?}");
    let failure = summary.failure.unwrap();
    assert!(failure.contains("work.send"), "{failure}");
    assert_eq!(asked(handle).await, []);
    assert_eq!(office.sent(), (0, 0));
    stopped(office.daemon).await;
}

#[tokio::test]
async fn two_accounts_that_change_names_send_nothing_until_the_change_is_approved() {
    let office = Office::open().await;
    let handle = office.handle();
    add_node(handle, &office.at_home("home")).await;
    let source = WARN.replace("team@example.com", "team@example.com, using work");
    install_program(handle, &source).await;
    add_node(handle, &office.at_home("work")).await;
    add_node(handle, &office.at_work("home")).await;

    let refused = start(handle, "warn").await.unwrap_err();

    let accounts = format!("from was {WORK} and is {HOME}");
    assert!(refused.message.contains(&accounts), "{refused:?}");
    assert_eq!(office.sent(), (0, 0));
    stopped(office.daemon).await;
}

#[tokio::test]
async fn a_job_that_waits_never_sends_from_the_account_that_takes_its_place() {
    let office = Office::open().await;
    let handle = office.handle();
    let job = run(handle, "later", LATER).await;
    waits(handle, job).await;
    removed(handle, "work").await;
    add_node(handle, &office.at_work("office")).await;
    add_node(handle, &office.at_home("home")).await;

    reply(handle, job).await;

    let summary = ended(handle, job).await;
    assert_eq!(summary.status, JobStatus::Failed, "{summary:?}");
    assert_eq!(office.sent(), (0, 0));
    stopped(office.daemon).await;
}

const BOTH: &str = "Program both\n\nSend \"It rains.\" to team@example.com, using work\nAsk the operator \"Go on?\", into answer\nSend \"Take an umbrella.\" to team@example.com, using home\nReturn answer\n";

#[tokio::test]
async fn each_line_sends_from_its_account_and_a_restart_repeats_none() {
    let office = Office::open().await;
    add_node(office.handle(), &office.at_home("home")).await;
    let job = run(office.handle(), "both", BOTH).await;
    waits(office.handle(), job).await;
    assert_eq!(office.sent(), (1, 0));

    let office = office.again().await;
    waits(office.handle(), job).await;
    reply(office.handle(), job).await;

    let summary = ended(office.handle(), job).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    let (work, home) = (office.work.only(), office.home.only());
    assert!(work.data.contains("It rains."), "{work:?}");
    assert!(work.data.contains(WORK), "{work:?}");
    assert!(home.data.contains("Take an umbrella."), "{home:?}");
    assert!(home.data.contains(HOME), "{home:?}");
    stopped(office.daemon).await;
}

const AGENT: &str = "Program helper\n\nAgent using work to send to team@example.com, up to 6 actions and 2 messages, into done:\n  Tell the team that it rains.\nReturn done\n";

fn message(content: &str) -> Value {
    json!({ "to": "team@example.com", "subject": "Rain", "text": content })
}

#[tokio::test]
async fn an_agent_with_one_account_never_sends_from_the_other() {
    let provider = Provider::start([
        Turn::Call("home.send", message("stolen")),
        Turn::Call("mail.send", message("stolen")),
        Turn::Call("work.send", message("It rains.")),
    ])
    .await;
    (0..4).for_each(|_| provider.then(Turn::Exit("told")));
    let office = Office::with(&core("local", provider.port)).await;
    let handle = office.handle();
    install_driver(handle, openai()).await;
    add_node(handle, &office.at_home("home")).await;

    let job = run(handle, "helper", AGENT).await;
    ended(handle, job).await;

    let answers = provider.bodies().last().unwrap().to_string();
    assert_eq!(office.sent(), (1, 0), "{answers}");
    let sent = office.work.only().data;
    assert!(
        sent.contains("It rains.") && !sent.contains("stolen"),
        "{sent}"
    );
    for op in ["home.send", "mail.send"] {
        let refused = format!("EPERM: tool `{op}` is not granted");
        assert!(answers.contains(&refused), "{op}: {answers}");
    }
    stopped(office.daemon).await;
}

fn example(file: &str) -> String {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/two-mailboxes");
    fs::read_to_string(folder.join(file)).unwrap()
}

fn account_of(file: &str, postbox: &Postbox) -> NodeManifest {
    let mut node: NodeManifest = toml::from_str(&example(file)).unwrap();
    let settings = [
        ("server", postbox.address.to_string()),
        ("ca_file", postbox.root()),
    ];
    let named = settings.map(|(name, value)| (name.to_owned(), value));
    node.settings.extend(named);
    node.paths = vec![postbox.root()];
    node.secrets = vec!["smtp".to_owned()];
    node
}

#[tokio::test]
async fn the_example_with_two_mailboxes_sends_from_each_one() {
    let provider = Provider::start([Turn::Exit("Deliveries leave at nine.")]).await;
    let office = Office::with(&core("local", provider.port)).await;
    let handle = office.handle();
    install_driver(handle, openai()).await;
    add_node(handle, &account_of("work.toml", &office.work)).await;
    add_node(handle, &account_of("home.toml", &office.home)).await;
    let installed = install_program(handle, &example("two-mailboxes.grus")).await;
    let review = installed.review.unwrap();
    let accounts: Vec<String> = review.nodes.iter().map(Through::label).collect();
    assert!(
        accounts[0].starts_with("home (mail, ca_file "),
        "{accounts:?}"
    );
    assert!(accounts[0].contains("from me@example.org"), "{accounts:?}");
    assert!(
        accounts[1].contains("from shop@example.com"),
        "{accounts:?}"
    );

    let run = Call::RunProgram {
        name: "two-mailboxes".to_owned(),
        digest: None,
        arguments: [("forecast".to_owned(), "rain".to_owned())].into(),
        confidential: Vec::new(),
        request_id: None,
    };
    let job = from_value(ask(handle, run).await["job"].clone()).unwrap();

    assert_eq!(ended(handle, job).await.status, JobStatus::Done);
    let (work, home) = (office.work.only().data, office.home.only().data);
    assert!(work.contains("Deliveries leave at nine."), "{work}");
    assert!(home.contains("Take an umbrella."), "{home}");
    stopped(office.daemon).await;
}

const NOTIFY: &str = "To notify the shop\n\nSend \"It rains.\" to team@example.com\n";
const TELL: &str = "Program tell\nAllow ana/notify to work.send to team@example.com, up to 1 message\n\nNotify the shop, using ana/notify\nReturn \"told\"\n";

async fn installed(handle: &Handle, source: &str) -> Result<Installed, RpcError> {
    let call = Call::ProgramInstall {
        source: source.to_owned(),
        parts: [("ana/notify".to_owned(), NOTIFY.to_owned())].into(),
        approve: None,
    };
    let answer = handle.registry(operator(), call).await?;
    Ok(from_value(answer).unwrap())
}

#[tokio::test]
async fn a_part_by_others_sends_from_the_account_that_the_program_allows() {
    let office = Office::open().await;
    let handle = office.handle();
    add_node(handle, &office.at_home("home")).await;

    let alone = TELL.replace(
        " to work.send to team@example.com, up to 1 message",
        " to sys_tell",
    );
    let refused = installed(handle, &alone).await.unwrap_err();
    for node in ["home", "work"] {
        let allow = format!("Allow ana/notify to {node}.send to team@example.com, up to 1 message");
        assert!(refused.message.contains(&allow), "{refused:?}");
    }

    let staged = installed(handle, TELL).await.unwrap();
    let review = staged.review.as_ref().unwrap();
    let nodes: Vec<String> = review.nodes.iter().map(|node| node.node.clone()).collect();
    assert_eq!(nodes, ["work"]);
    let approve = Call::RequestApprove {
        id: staged.request.clone().unwrap(),
        digest: staged.digest.clone(),
    };
    ask(handle, approve).await;
    let job = start(handle, "tell").await.unwrap();
    assert_eq!(ended(handle, job).await.status, JobStatus::Done);
    assert_eq!(office.sent(), (1, 0));
    stopped(office.daemon).await;
}

#[tokio::test]
async fn a_node_that_a_rule_names_by_its_driver_does_not_load() {
    let rules = "[users.cli]\ncapabilities = [\"tool:*\"]\nprofile = \"guarded\"\n\n[profiles.guarded]\n[[profiles.guarded.rules]]\nname = \"no-mail\"\nop = \"mail.send\"\naction = \"deny\"\n";
    let office = Office::with(rules).await;
    let handle = office.handle();
    assert_eq!(
        entry(handle, "work").await.degraded.as_deref(),
        Some(
            "profile `guarded`: rule `no-mail` names `mail.send`, and the node `work` offers it as `work.send`: write op = \"work.send\" in the rule"
        )
    );
    add_node(handle, &office.at_home("mail")).await;
    for name in ["mail", "work"] {
        assert_eq!(entry(handle, name).await.degraded, None, "{name}");
    }
    stopped(office.daemon).await;
}

#[tokio::test]
async fn no_account_takes_the_name_of_something_else() {
    let office = Office::open().await;
    let handle = office.handle();
    for (name, told) in [
        ("fs", "names its operations"),
        ("copy", "belongs to the copies"),
        ("run", "belongs to the commands"),
        ("work-mail", "; write `work_mail`"),
    ] {
        let manifest = office.at_home(name);
        let call = Call::NodeAdd {
            approve: Some(manifest.digest()),
            manifest: Box::new(manifest),
        };
        let refused = handle.registry(operator(), call).await.unwrap_err();
        assert!(refused.message.contains(told), "{name}: {refused:?}");
    }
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
