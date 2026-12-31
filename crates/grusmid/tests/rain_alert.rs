#[path = "../../grusmi-egress/tests/support/mod.rs"]
mod egress;
#[path = "../../grusmi-driver-mail/tests/support/postbox.rs"]
mod postbox;
mod support;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use grusmi_abi::control::{Call, JobStatus, JobSummary, Launched};
use grusmi_runtime::Cores;
use grusmid::{DriverPool, Drivers, Handle, Link, LinkRequest, Started, start};
use postbox::Postbox;
use serde_json::{from_value, json};
use support::{
    driver_pool, exit, finished, install_driver, install_program, operator, packaged, scripted,
    with_file,
};
use tempfile::TempDir;

const WARNING: &str = "Heavy rain today: move the work indoors.";

fn example(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/rain-alert")
        .join(path)
}

fn text(path: &str) -> String {
    fs::read_to_string(example(path)).unwrap()
}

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

fn box_that_runs_the_script(folder: &Path) -> PathBuf {
    let podman = folder.join("podman");
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = run ] || exit 0\nexec {:?} {:?}\n",
        example("image/forecast"),
        example("image/forecasts.csv")
    );
    fs::write(&podman, script).unwrap();
    fs::set_permissions(&podman, fs::Permissions::from_mode(0o755)).unwrap();
    podman
}

fn node_of_the_example(postbox: &Postbox) -> String {
    let root = postbox.root();
    let (properties, settings) = text("mail.toml")
        .replace("smtp.example.com:465", &postbox.address.to_string())
        .split_once("[settings]")
        .map(|(properties, settings)| (properties.to_owned(), settings.to_owned()))
        .unwrap();
    format!(
        "[[nodes]]\n{properties}paths = [{root:?}]\n[nodes.settings]{settings}ca_file = {root:?}\n"
    )
}

async fn started(state: &TempDir, tools: &TempDir, postbox: &Postbox) -> Started {
    let key = tools.path().join("smtp");
    fs::write(&key, "a key\n").unwrap();
    let file = format!(
        "[boxes]\npodman = {:?}\n{}\n{}\n[secrets.smtp]\nfrom_file = {key:?}\n",
        box_that_runs_the_script(tools.path()),
        text("commands.toml").replace("<image>", &"a".repeat(64)),
        node_of_the_example(postbox),
    );
    let replies = vec![("Write a short warning", vec![exit(0, WARNING)])];
    let drivers = WithMail(scripted(replies).0, driver_pool(state));
    let daemon = start(with_file(state, &file), drivers).await.unwrap();
    install_driver(&daemon.handle, packaged("grusmi-driver-mail", "mail")).await;
    install_program(&daemon.handle, &text("rain-alert.grus")).await;
    daemon
}

async fn ran(handle: &Handle, city: &str) -> JobSummary {
    let call = Call::RunProgram {
        name: "rain-alert".to_owned(),
        digest: None,
        arguments: BTreeMap::from([("city".to_owned(), city.to_owned())]),
        confidential: Vec::new(),
        request_id: None,
    };
    let launched = handle.registry(operator(), call).await.unwrap();
    let job = from_value::<Launched>(launched).unwrap().job;
    finished(handle.attach(job).await.unwrap()).await
}

#[tokio::test]
async fn the_team_receives_one_warning_only_when_it_rains() {
    let (state, tools) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let postbox = Postbox::open().await;
    let daemon = started(&state, &tools, &postbox).await;

    let dry = ran(&daemon.handle, "lima").await;
    assert_eq!(dry.value, Some(json!({ "rain": 5, "wind": 11 })), "{dry:?}");
    assert_eq!(postbox.visits().len(), 0);

    let wet = ran(&daemon.handle, "caracas").await;
    assert_eq!(wet.status, JobStatus::Done, "{wet:?}");
    assert_eq!(wet.value, Some(json!({ "rain": 80, "wind": 24.5 })));
    let visits = postbox.visits();
    let [letter] = visits.as_slice() else {
        panic!("{visits:?}");
    };
    for line in ["To: team@example.com", "Subject: rain-alert", WARNING] {
        assert!(letter.data.contains(line), "{line}: {letter:?}");
    }
}
