#[path = "../../grusmi-egress/tests/support/mod.rs"]
mod egress;
#[path = "support/nodes.rs"]
mod nodes;
#[path = "../../grusmi-driver-mail/tests/support/postbox.rs"]
mod postbox;
mod support;

use std::collections::BTreeMap;
use std::fs;

use grusmi_abi::control::{Call, JobStatus, REJECTED, RpcError};
use grusmi_abi::registry::DriverState;
use nodes::{launch, stopped, view};
use postbox::Postbox;
use support::{finished, install_driver, operator, packaged, run};
use tempfile::TempDir;

const PASSWORD: &str = "hunter2-hunter2";
const WARN: &str = "Program warn\n\nSend \"It rains.\" to team@example.com about \"Rain\"\nSend \"It still rains.\" to team@example.com\nReturn \"done\"\n";

fn node(postbox: &Postbox, key: &str) -> String {
    let (server, root) = (postbox.address, postbox.root());
    format!(
        "[[nodes]]\nname = \"mail\"\ndriver = \"mail\"\nclass = \"device\"\nmax_confidentiality = \"public\"\nsecrets = [\"smtp\"]\npaths = [\"{root}\"]\n[nodes.settings]\nserver = \"{server}\"\nfrom = \"kernel@example.com\"\nto = \"team@example.com, ana@Example.com\"\nca_file = \"{root}\"\n\n[secrets.smtp]\nfrom_file = \"{key}\"\n"
    )
}

fn identifier(data: &str) -> &str {
    data.lines()
        .find(|line| line.starts_with("Message-ID: "))
        .unwrap()
}

#[tokio::test]
async fn a_program_that_writes_to_someone_the_node_does_not_admit_is_not_installed() {
    let (state, keys) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let key = keys.path().join("smtp");
    fs::write(&key, format!("{PASSWORD}\n")).unwrap();
    let postbox = Postbox::open().await;
    let daemon = launch(&state, &node(&postbox, key.to_str().unwrap())).await;
    let handle = &daemon.handle;
    install_driver(handle, packaged("grusmi-driver-mail", "mail")).await;

    let source = WARN.replace(
        "rains.\" to team@example.com\n",
        "rains.\" to eva@example.com\n",
    );
    let refusal = RpcError::new(
        REJECTED,
        "line 4: mail does not go to eva@example.com, only to team@example.com and ana@Example.com: write one of those places, or its operator can add eva@example.com to its setting `to`",
    );
    let calls = [
        Call::ProgramCheck {
            source: source.clone(),
            parts: BTreeMap::new(),
        },
        Call::ProgramInstall {
            source: source.clone(),
            approve: None,
            parts: BTreeMap::new(),
        },
    ];
    for call in calls {
        let answer = handle.registry(operator(), call).await;
        assert_eq!(answer.unwrap_err(), refusal);
    }
    let admitted = Call::ProgramCheck {
        source: source.replace("eva@example.com", "ana@example.com"),
        parts: BTreeMap::new(),
    };
    assert!(handle.registry(operator(), admitted).await.is_ok());
    assert_eq!(postbox.visits().len(), 0);
    stopped(daemon).await;
}

#[tokio::test]
async fn a_program_sends_each_of_its_messages_once_through_the_confined_driver() {
    let (state, keys) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let key = keys.path().join("smtp");
    fs::write(&key, format!("{PASSWORD}\n")).unwrap();
    let postbox = Postbox::open().await;
    let daemon = launch(&state, &node(&postbox, key.to_str().unwrap())).await;
    let handle = &daemon.handle;
    install_driver(handle, packaged("grusmi-driver-mail", "mail")).await;

    let job = run(handle, "warn", WARN).await;

    let ended = finished(handle.attach(job).await.unwrap()).await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    assert_eq!(view(handle, "mail").await.state, DriverState::Ready);
    let visits = postbox.visits();
    let [first, second] = visits.as_slice() else {
        panic!("{visits:?}");
    };
    assert!(first.data.contains("Subject: Rain\r\n"), "{first:?}");
    assert!(first.data.contains("It rains."), "{first:?}");
    assert!(second.data.contains("It still rains."), "{second:?}");
    assert!(second.data.contains("Subject: warn\r\n"), "{second:?}");
    assert_ne!(identifier(&first.data), identifier(&second.data));
    stopped(daemon).await;
}
