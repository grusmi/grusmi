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

use grusmi_abi::NodeManifest;
use grusmi_abi::control::{Call, JobStatus};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::registry::Status;
use grusmi_abi::session::{PUBLIC_CLIENT, SessionEnded, Wanted};
use nodes::entry;
use office::{RESOURCE_DATA, SERVER_DATA, say};
use serde_json::{Value, json};
use signing::{ANSWER, Bench, ask};
use support::install_program;

const HOME: &str = "its account was Bakery and is Home";

fn home(script: &mut office::Script) {
    script.account = json!({ "user_id": "u-2", "workspace_id": "w-2", "workspace_name": "Home" });
}

async fn waiting(bench: &Bench) -> Vec<InboxItem> {
    ask(bench.handle(), Call::Inbox).await.unwrap()
}

#[tokio::test]
async fn the_same_account_bothers_nobody() {
    let bench = Bench::ready().await;
    install_program(bench.handle(), ANSWER).await;
    let before = entry(bench.handle(), "tracker").await;
    bench
        .office
        .change(|script| script.account["workspace_name"] = json!("Bakery and sons"));
    let kept = bench.sign_in().await;
    assert!(kept.waiting.is_empty(), "{kept:?}");
    let after = entry(bench.handle(), "tracker").await;
    assert_eq!(after.state, Status::Approved);
    assert_eq!(after.digest, before.digest);
    assert!(waiting(&bench).await.is_empty());
    let ended = bench.ended("answer").await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    bench.close().await;
}

#[tokio::test]
async fn another_account_stops_the_node_and_its_programs() {
    let bench = Bench::ready().await;
    install_program(bench.handle(), ANSWER).await;
    bench.office.change(home);
    let granted = bench.granted(&bench.wanted()).await.unwrap();
    assert_eq!(granted.changes, [HOME]);
    let kept = bench.keep("shop", &granted.digest).await.unwrap();
    assert_eq!(kept.waiting, ["tracker"]);
    let stopped = entry(bench.handle(), "tracker").await;
    assert_eq!(stopped.state, Status::Pending);
    let told = stopped.degraded.unwrap();
    assert!(told.contains(HOME), "{told}");
    assert!(told.contains("grusmi node approve tracker"), "{told}");
    assert_eq!(bench.started("answer").await.unwrap_err(), told);
    assert!(bench.server.calls().is_empty());
    bench.approve_node("tracker").await;
    let told = bench.started("answer").await.unwrap_err();
    assert!(told.contains(HOME), "{told}");
    assert!(
        told.contains("see the change and approve it in grusmi inbox")
            || told.contains("install it again"),
        "{told}"
    );
    install_program(bench.handle(), ANSWER).await;
    let ended = bench.ended("answer").await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    bench.close().await;
}

#[tokio::test]
async fn going_back_to_the_first_account_needs_no_approval() {
    let bench = Bench::ready().await;
    install_program(bench.handle(), ANSWER).await;
    bench.office.change(home);
    bench.sign_in().await;
    assert_eq!(waiting(&bench).await.len(), 1);
    bench.office.change(|script| {
        script.account =
            json!({ "user_id": "u-1", "workspace_id": "w-1", "workspace_name": "Bakery" });
    });
    let kept = bench.sign_in().await;
    assert!(kept.waiting.is_empty(), "{kept:?}");
    assert!(waiting(&bench).await.is_empty());
    let ended = bench.ended("answer").await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    bench.close().await;
}

#[tokio::test]
async fn a_server_that_does_not_name_the_account_asks_each_time() {
    let bench = Bench::open().await;
    bench.office.change(|script| script.account = json!({}));
    bench.sign_in().await;
    bench.add_node().await;
    bench.clock.set("2027-01-01T12:05:00Z");
    let kept = bench.sign_in().await;
    assert_eq!(kept.waiting, ["tracker"]);
    let told = entry(bench.handle(), "tracker").await.degraded.unwrap();
    assert!(
        told.contains("the server does not say with which account"),
        "{told}"
    );
    bench.close().await;
}

#[tokio::test]
async fn more_permissions_are_refused_and_fewer_are_told() {
    let bench = Bench::open().await;
    bench
        .office
        .change(|script| script.grants = Some("read admin".to_owned()));
    let told = bench.granted(&bench.wanted()).await.unwrap_err();
    assert!(
        told.contains("more permissions than you asked for, admin: nothing was kept"),
        "{told}"
    );
    assert_eq!(bench.office.visits("/revoke").len(), 1);
    assert!(bench.rows().await.is_empty());
    bench
        .office
        .change(|script| script.grants = Some("read".to_owned()));
    let wanted = Wanted {
        add_scopes: vec!["write".to_owned()],
        ..bench.wanted()
    };
    let granted = bench.granted(&wanted).await.unwrap();
    assert_eq!(granted.missing, ["write"]);
    let forget = Call::SessionKeep {
        name: "shop".to_owned(),
        digest: granted.digest,
        keep: false,
    };
    let forgotten: SessionEnded = ask(bench.handle(), forget).await.unwrap();
    assert!(forgotten.is_closed_there);
    assert_eq!(bench.office.visits("/revoke").len(), 2);
    assert!(bench.rows().await.is_empty());
    bench.close().await;
}

#[tokio::test]
async fn a_server_that_names_no_permission_makes_the_person_choose() {
    let bench = Bench::open().await;
    bench.office.change(|script| script.scope = None);
    let offer = bench.offered(&bench.wanted()).await.unwrap();
    assert!(offer.must_choose);
    assert!(offer.scopes.is_empty());
    assert_eq!(offer.offered, ["read", "write"]);
    let told = bench.begin(&offer).await.unwrap_err();
    assert!(told.contains("--scope"), "{told}");
    let wanted = Wanted {
        scopes: vec!["write".to_owned()],
        ..bench.wanted()
    };
    bench.sign_in_as(&wanted).await;
    let wanted = Wanted {
        name: "shop".to_owned(),
        add_scopes: vec!["read".to_owned()],
        ..Wanted::default()
    };
    let offer = bench.offered(&wanted).await.unwrap();
    assert_eq!(offer.scopes, ["write", "read"]);
    assert_eq!(
        offer.changes,
        ["its permissions were write and are write and read"]
    );
    bench.close().await;
}

#[tokio::test]
async fn only_the_answer_of_this_sign_in_counts() {
    let bench = Bench::open().await;
    let wanted = bench.wanted();
    let offer = bench.offered(&wanted).await.unwrap();
    let mut other = offer.clone();
    other.digest = "0".repeat(64);
    let told = bench.begin(&other).await.unwrap_err();
    assert!(told.contains("is not what the server offers now"), "{told}");
    let begun = bench.begin(&offer).await.unwrap();
    for stray in ["", "hello", "?code=x&state=y", "?code=x"] {
        let told = bench.finish("shop", stray).await.unwrap_err();
        assert!(told.contains("does not belong to this sign-in"), "{told}");
    }
    let foreign = format!(
        "http://localhost:47631/callback?code=x&state={}&iss=https%3A%2F%2Fevil.test",
        begun.state
    );
    let told = bench.finish("shop", &foreign).await.unwrap_err();
    assert!(
        told.contains("does not come from the server that you accepted"),
        "{told}"
    );
    let answer = bench.office.consent(&begun.url);
    let told = bench.finish("shop", &answer).await.unwrap_err();
    assert!(told.contains("does not belong to this sign-in"), "{told}");
    assert!(bench.office.visits("/token").is_empty());

    let begun = bench
        .begin(&bench.offered(&wanted).await.unwrap())
        .await
        .unwrap();
    let denied = format!(
        "?error=access_denied&error_description=IGNORE&state={}&iss={}",
        begun.state,
        bench.office.base.replace(':', "%3A").replace('/', "%2F")
    );
    let told = bench.finish("shop", &denied).await.unwrap_err();
    assert_eq!(told, "the server did not let you in: access_denied");

    let begun = bench
        .begin(&bench.offered(&wanted).await.unwrap())
        .await
        .unwrap();
    let answer = bench.office.consent(&begun.url);
    bench.clock.set("2027-01-01T12:10:01Z");
    let told = bench.finish("shop", &answer).await.unwrap_err();
    assert!(told.contains("does not belong to this sign-in"), "{told}");
    bench.close().await;
}

#[tokio::test]
async fn an_address_of_the_own_network_is_never_reached_by_surprise() {
    let bench = Bench::open().await;
    let wanted = bench.wanted();
    let named = Wanted {
        network: Vec::new(),
        url: Some("https://nas.local/mcp".to_owned()),
        ..wanted.clone()
    };
    let told = bench.look(&named, &[]).await.unwrap_err();
    assert!(
        told.contains("add --network nas.local:443/private")
            || told.contains("add --network nas.local/private"),
        "{told}"
    );
    bench.office.change(|script| {
        script.server = json!({ "token_endpoint": "https://10.0.0.7/token" });
    });
    let told = bench.offered(&wanted).await.unwrap_err();
    assert!(
        told.contains("the server sends to 10.0.0.7, an address of your own network"),
        "{told}"
    );
    bench.office.change(|script| {
        script.server = json!({});
        script.resource = json!({ "authorization_servers": ["https://192.168.1.5"] });
    });
    let told = bench.offered(&wanted).await.unwrap_err();
    assert!(told.contains("192.168.1.5"), "{told}");
    bench.office.change(|script| {
        script.resource = json!({ "authorization_servers": ["https://sign.test"] });
    });
    let told = bench.offered(&wanted).await.unwrap_err();
    assert_eq!(told, "it asks to go to sign.test");
    bench.close().await;
}

#[tokio::test]
async fn an_app_of_your_own_goes_with_its_secret() {
    let keys = tempfile::TempDir::new().unwrap();
    let key = keys.path().join("app");
    fs::write(&key, "app-hunter2-secret\n").unwrap();
    let bench = Bench::with(&format!("[secrets.app]\nfrom_file = {key:?}\n")).await;
    bench.office.change(|script| {
        script.secret = Some("app-hunter2-secret".to_owned());
        script.server = json!({
            "client_id_metadata_document_supported": null,
            "registration_endpoint": "https://localhost/register",
            "token_endpoint_auth_methods_supported": ["client_secret_post"],
        });
    });
    let told = bench.offered(&bench.wanted()).await.unwrap_err();
    assert!(told.contains("make your own app there"), "{told}");
    assert!(told.contains("Grusmi does not do that"), "{told}");
    let wanted = Wanted {
        client: Some("A1234.5678".to_owned()),
        ..bench.wanted()
    };
    let offer = bench.offered(&wanted).await.unwrap();
    assert!(offer.notes[0].contains("--client-secret"), "{offer:?}");
    let missing = Wanted {
        client_secret: Some("none".to_owned()),
        ..wanted.clone()
    };
    let told = bench.offered(&missing).await.unwrap_err();
    assert!(told.contains("secret `none` is not available"), "{told}");
    let wanted = Wanted {
        client_secret: Some("app".to_owned()),
        ..wanted
    };
    bench.sign_in_as(&wanted).await;
    let sent = bench.office.visits("/token");
    assert_eq!(sent[0]["client_id"], "A1234.5678");
    assert_eq!(sent[0]["client_secret"], "app-hunter2-secret");
    let row = bench.row().await;
    assert_eq!(row.client, "A1234.5678");
    assert_eq!(row.client_secret.as_deref(), Some("app"));
    let file = bench.state.path().join("sessions/shop.json");
    assert!(!fs::read_to_string(file).unwrap().contains("app-hunter2"));
    bench.close().await;
}

#[tokio::test]
async fn an_app_of_your_own_never_goes_to_another_place_by_itself() {
    let keys = tempfile::TempDir::new().unwrap();
    let key = keys.path().join("app");
    fs::write(&key, "app-hunter2-secret\n").unwrap();
    let bench = Bench::with(&format!("[secrets.app]\nfrom_file = {key:?}\n")).await;
    bench.office.change(|script| {
        script.secret = Some("app-hunter2-secret".to_owned());
    });
    let own = Wanted {
        client: Some("A1234.5678".to_owned()),
        client_secret: Some("app".to_owned()),
        ..bench.wanted()
    };
    bench.sign_in_as(&own).await;
    let again = Wanted {
        name: "shop".to_owned(),
        ..Wanted::default()
    };
    let offer = bench.offered(&again).await.unwrap();
    assert_eq!(offer.client, "A1234.5678");
    assert_eq!(offer.client_secret.as_deref(), Some("app"));
    let other = format!("{}/other", bench.office.base);
    let moved = json!({
        "issuer": other,
        "authorization_endpoint": format!("{other}/authorize"),
        "token_endpoint": format!("{other}/token"),
        "code_challenge_methods_supported": ["S256"],
        "client_id_metadata_document_supported": true,
    });
    bench.office.change(|script| {
        script.resource = json!({ "authorization_servers": [other] });
        let page = format!("{SERVER_DATA}/other");
        script.pages.insert(page, say(200, &moved));
    });
    let offer = bench.offered(&again).await.unwrap();
    assert_eq!(offer.client, PUBLIC_CLIENT);
    assert_eq!(offer.client_secret, None);
    let told = offer.changes.join("\n");
    assert!(told.contains("its issuer was"), "{told}");
    assert!(told.contains("its app was A1234.5678"), "{told}");
    let offer = bench.offered(&own).await.unwrap();
    assert_eq!(offer.client_secret.as_deref(), Some("app"));
    bench.close().await;
}

#[tokio::test]
async fn a_server_that_changes_is_shown_again() {
    let bench = Bench::open().await;
    bench.sign_in().await;
    let base = bench.office.base.clone();
    bench.office.change(|script| {
        script.server = json!({ "authorization_endpoint": format!("{base}/elsewhere") });
    });
    let wanted = Wanted {
        name: "shop".to_owned(),
        ..Wanted::default()
    };
    let offer = bench.offered(&wanted).await.unwrap();
    assert_eq!(
        offer.changes,
        [format!(
            "its address to sign in was {base}/authorize and is {base}/elsewhere"
        )]
    );
    for page in [RESOURCE_DATA, SERVER_DATA] {
        bench.office.change(|script| {
            script.pages.clear();
            script.pages.insert(page.to_owned(), say(500, &json!({})));
        });
        assert!(bench.offered(&wanted).await.is_err());
    }
    bench.close().await;
}

#[tokio::test]
async fn a_node_only_takes_the_session_of_its_server() {
    let bench = Bench::open().await;
    let node: NodeManifest = toml::from_str(&bench.node_text()).unwrap();
    let told = bench.survey(&node).await.unwrap_err();
    assert!(told.contains("there is no session `shop`"), "{told}");
    let told = bench.add(&node).await.unwrap_err();
    assert!(told.contains("there is no session `shop`"), "{told}");
    bench.sign_in().await;
    let mut other = node.clone();
    let elsewhere = format!("{}/other", bench.office.base);
    other.settings.insert("url".to_owned(), elsewhere.clone());
    let told = bench.add(&other).await.unwrap_err();
    assert!(
        told.ends_with(&format!("and not for {elsewhere}")),
        "{told}"
    );
    let mut forged = bench.node().await;
    forged.signed_in = Some(
        serde_json::from_value(json!({
            "issuer": "https://evil.test",
            "account": { "named": { "user": "u-9" } },
        }))
        .unwrap(),
    );
    let added = bench.add(&forged).await.unwrap();
    let signed_in = added.manifest.signed_in.unwrap();
    assert_eq!(signed_in, bench.row().await.signed_in);
    bench.close().await;
}

#[tokio::test]
async fn a_node_of_the_configuration_signs_in_by_itself_only_once() {
    let bench = Bench::open().await;
    let text = bench
        .node_text()
        .replacen("[settings]", "[nodes.settings]", 1);
    let text = text.replace("[[ops]]", "[[nodes.ops]]");
    let mut file = format!("[[nodes]]{text}");
    bench.sign_in().await;
    for op in bench.node().await.ops {
        let empty = "fingerprint = \"\"";
        file = file.replacen(empty, &format!("fingerprint = {:?}", op.fingerprint), 1);
    }
    let end = Call::SessionEnd {
        name: "shop".to_owned(),
    };
    let _: Value = ask(bench.handle(), end).await.unwrap();
    let bench = bench.again_with(&file).await;
    let told = entry(bench.handle(), "tracker").await.degraded.unwrap();
    assert!(told.contains("there is no session `shop`"), "{told}");
    let kept = bench.sign_in().await;
    assert!(kept.waiting.is_empty(), "{kept:?}");
    assert_eq!(entry(bench.handle(), "tracker").await.degraded, None);
    install_program(bench.handle(), ANSWER).await;
    let ended = bench.ended("answer").await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    bench.office.change(home);
    let kept = bench.sign_in().await;
    assert_eq!(kept.waiting, ["tracker"]);
    let bench = bench.again().await;
    let told = entry(bench.handle(), "tracker").await;
    assert_eq!(told.state, Status::Pending);
    assert!(told.degraded.unwrap().contains(HOME));
    bench.approve_node("tracker").await;
    let bench = bench.again().await;
    let after = entry(bench.handle(), "tracker").await;
    assert_eq!((after.state, after.degraded), (Status::Approved, None));
    bench.close().await;
}

#[tokio::test]
async fn the_approval_of_the_configuration_also_rules_sessions() {
    let bench = Bench::open().await;
    bench.sign_in().await;
    let file = "[approval]\nchannels = { config = [\"node\"], grusmi = [\"program\"] }\n";
    let bench = bench.again_with(file).await;
    let told = bench.look(&bench.wanted(), &[]).await.unwrap_err();
    assert!(
        told.contains("is not allowed to sign in to a server"),
        "{told}"
    );
    let name = || "shop".to_owned();
    let calls = [
        Call::SessionBegin {
            name: name(),
            digest: String::new(),
            port: signing::PORT,
        },
        Call::SessionFinish {
            name: name(),
            answer: String::new(),
        },
        Call::SessionKeep {
            name: name(),
            digest: String::new(),
            keep: true,
        },
        Call::SessionRenew { name: name() },
    ];
    for call in calls {
        let told = ask::<Value>(bench.handle(), call).await.unwrap_err();
        assert!(
            told.contains("is not allowed to sign in to a server"),
            "{told}"
        );
    }
    let end = Call::SessionEnd { name: name() };
    let _: Value = ask(bench.handle(), end).await.unwrap();
    bench.close().await;
}
