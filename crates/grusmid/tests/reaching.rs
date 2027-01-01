#[path = "support/nodes.rs"]
mod nodes;
mod support;

use std::collections::BTreeMap;
use std::sync::Arc;

use grusmi_abi::JobId;
use grusmi_abi::control::{Call, Installed, JobStatus, ProgramRow, ProgramState};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::review::Review;
use grusmi_abi::unvisited::Unvisited;
use grusmid::{Handle, Started, start};
use nodes::add_node;
use serde_json::{Value, from_value};
use support::{Mail, WithMail, finished, operator, run, run_installed, scripted, with_file};
use tempfile::TempDir;

const TEAM: &str = "team@example.com";
const ANA: &str = "ana@example.com";
const PATIENT: &str = "Program patient\n\nAsk the operator \"Go on?\", into go\nReturn go\n";

fn mail(name: &str, to: &str) -> String {
    format!(
        "[[nodes]]\nname = \"{name}\"\ndriver = \"mail\"\nclass = \"device\"\nmax_confidentiality = \"public\"\n[nodes.settings]\nto = \"{to}\"\nconfidential = \"false\"\n\n"
    )
}

fn notice(to: &str) -> String {
    format!("Program notice\n\nSend \"hello\" to {to}\nReturn \"done\"\n")
}

struct Office {
    daemon: Started,
    _state: TempDir,
}

impl Office {
    async fn with(nodes: &str) -> Office {
        let state = TempDir::new().unwrap();
        let (cores, _) = scripted(Vec::new());
        let drivers = WithMail(cores, Arc::new(Mail::default()));
        Office {
            daemon: start(with_file(&state, nodes), drivers).await.unwrap(),
            _state: state,
        }
    }

    fn handle(&self) -> &Handle {
        &self.daemon.handle
    }

    async fn add(&self, node: &str) {
        let node = support::parse_file(node).nodes.remove(0);
        add_node(self.handle(), &node).await;
    }

    async fn check(&self, source: &str) -> Result<Installed, String> {
        let call = Call::ProgramCheck {
            source: source.to_owned(),
            parts: BTreeMap::new(),
        };
        let checked = self.handle().registry(operator(), call).await;
        checked
            .map(|checked| from_value(checked).unwrap())
            .map_err(|error| error.message)
    }

    async fn ops(&self, source: &str) -> Vec<String> {
        self.check(source).await.unwrap().can
    }

    async fn told(&self, source: &str) -> String {
        self.check(source).await.unwrap_err()
    }

    async fn rows(&self) -> Vec<ProgramRow> {
        from_value(self.handle().call(Call::Programs).await.unwrap()).unwrap()
    }

    async fn waits(&self) -> JobId {
        let job = run(self.handle(), "patient", PATIENT).await;
        support::wait_until(self.handle(), |seen| {
            seen.jobs.iter().any(|row| row.state == "waiting")
        })
        .await;
        job
    }

    async fn says_yes(&self, job: JobId) {
        let reply = Call::Reply {
            job,
            text: "yes".to_owned(),
            question: None,
            pid: None,
            public: true,
        };
        let _: Value = self.handle().call(reply).await.unwrap();
        finished(self.handle().attach(job).await.unwrap()).await;
    }
}

#[tokio::test]
async fn the_place_of_a_line_chooses_between_two_nodes() {
    let office = Office::with(&(mail("home", ANA) + &mail("work", TEAM))).await;
    assert_eq!(office.ops(&notice(ANA)).await, ["home.send"]);
    assert_eq!(office.ops(&notice(TEAM)).await, ["work.send"]);
    assert_eq!(
        office.told(&notice("eva@example.com")).await,
        "line 3: none of these nodes goes to eva@example.com: home goes to ana@example.com; work goes to team@example.com. Write one of those places, or an operator can add eva@example.com to the setting `to` of one of them"
    );
}

#[tokio::test]
async fn an_installed_program_stays_the_same_when_another_node_has_its_phrase() {
    let office = Office::with(&mail("home", ANA)).await;
    let before = support::install_program(office.handle(), &notice(ANA)).await;

    office.add(&mail("work", TEAM)).await;
    let now = office.check(&notice(ANA)).await.unwrap();
    assert_eq!(
        (now.state, &now.digest),
        (ProgramState::Approved, &before.digest)
    );

    office.add(&mail("work", &format!("{TEAM}, {ANA}"))).await;
    assert_eq!(
        office.told(&notice(ANA)).await,
        "line 3: home and work offer this action: choose one with , using home or , using work"
    );
    let rows = office.rows().await;
    let [row] = rows.as_slice() else {
        panic!("{rows:?}");
    };
    assert_eq!((&row.digest, &row.problem), (&before.digest, &None));
    assert_eq!(row.can, ["home.send"]);
    let job = run_installed(office.handle(), "notice").await;
    let ended = finished(office.handle().attach(job).await.unwrap()).await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
}

#[tokio::test]
async fn a_node_that_changes_only_stops_the_lines_that_it_could_take() {
    let office = Office::with(&(mail("home", ANA) + &mail("work", TEAM))).await;
    let job = office.waits().await;
    let moved = mail("work", "eva@example.com").trim_end().to_owned();
    office
        .add(&format!("{moved}\nserver = \"smtp.example.com:465\"\n"))
        .await;

    assert_eq!(office.ops(&notice(ANA)).await, ["home.send"]);
    let changing = "node work is changing; try again when the running jobs end";
    for to in [TEAM, "eva@example.com"] {
        assert_eq!(office.told(&notice(to)).await, changing, "{to}");
    }
    office.says_yes(job).await;
    assert_eq!(office.ops(&notice("eva@example.com")).await, ["work.send"]);
}

#[tokio::test]
async fn the_node_that_is_changing_is_the_one_that_is_named() {
    let office = Office::with(&mail("home", ANA)).await;
    let job = office.waits().await;
    office.add(&mail("archive", "eva@example.com")).await;
    office.add(&mail("work", ANA)).await;

    assert_eq!(
        office.told(&notice(ANA)).await,
        "node work is changing; try again when the running jobs end"
    );
    office.says_yes(job).await;
    assert_eq!(
        office.told(&notice(ANA)).await,
        "line 3: home and work offer this action: choose one with , using home or , using work"
    );
}

#[tokio::test]
async fn a_line_that_fetches_finds_the_node_of_its_site() {
    let sites =
        nodes::web("metrics", "metrics.example.com") + &nodes::web("web", "www.example.com");
    let office = Office::with(&sites).await;
    let fetch = |url: &str| format!("Program daily\n\nFetch {url}, into data\nReturn data\n");
    assert_eq!(
        office
            .ops(&fetch("https://metrics.example.com/daily"))
            .await,
        ["metrics.get on metrics.example.com"]
    );
    assert_eq!(
        office.told(&fetch("https://other.example/")).await,
        "line 3: none of these nodes goes to other.example: metrics goes to metrics.example.com; web goes to www.example.com. Write one of those places, or an operator can add other.example to the setting `hosts` of one of them"
    );
}

const ASKS: &str = "Program asks\n\nWrite a greeting for ana@example.com, into it\nReturn it\n";

fn told(row: Option<&Review>) -> Vec<String> {
    let unvisited = &row.unwrap().unvisited;
    unvisited.iter().map(Unvisited::told).collect()
}

#[tokio::test]
async fn a_line_that_names_a_place_is_told_and_stays_approved() {
    let office = Office::with("").await;
    let before = support::install_program(office.handle(), ASKS).await;
    assert_eq!(told(before.review.as_ref()), Vec::<String>::new());

    office.add(&mail("home", ANA)).await;
    let warning = "a model does this line, and it does not go to ana@example.com. home goes there: write Send <content> to ana@example.com";
    let now = office.check(ASKS).await.unwrap();
    assert_eq!(
        (now.state, &now.digest),
        (ProgramState::Approved, &before.digest)
    );
    assert_eq!(told(now.review.as_ref()), [warning]);
    let rows = office.rows().await;
    assert_eq!(rows[0].state, ProgramState::Approved);
    assert_eq!(rows[0].problem, None);
    assert_eq!(told(rows[0].review.as_ref()), [warning]);
}

#[tokio::test]
async fn a_program_that_waits_is_told_in_the_inbox() {
    let office = Office::with(&mail("home", ANA)).await;
    let call = Call::ProgramInstall {
        source: ASKS.to_owned(),
        approve: None,
        parts: BTreeMap::new(),
    };
    office.handle().registry(operator(), call).await.unwrap();
    let items = office.handle().registry(operator(), Call::Inbox).await;
    let items: Vec<InboxItem> = from_value(items.unwrap()).unwrap();
    let [InboxItem::Install { review, .. }] = items.as_slice() else {
        panic!("{items:?}");
    };
    assert_eq!(told(review.as_deref()).len(), 1);
}
