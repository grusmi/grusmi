#![allow(dead_code)]

#[path = "../../../grusmi-egress/tests/support/mod.rs"]
pub mod egress;
pub mod postbox;

use std::collections::BTreeMap;
use std::sync::Arc;

use egress::{FakeNetwork, PUBLIC, serve};
use grusmi_abi::Confidentiality;
use grusmi_driver_mail::Mail;
use grusmi_egress::{Limits, ProxyHandle};
use grusmi_hal::{DeviceCall, DeviceDriver, Driver, DriverError};
use postbox::Postbox;
use serde_json::{Value, json};

pub const SERVER: &str = "secure.test:465";
pub const FROM: &str = "kernel@example.com";
pub const TEAM: &str = "team@example.com";
pub const PASSWORD: &str = "hunter2-hunter2";
pub const KEY: &str = "run-7:1:2:3";

pub type Settings = BTreeMap<String, String>;
pub type Secrets = BTreeMap<String, Vec<u8>>;

pub fn settings(changes: &[(&str, &str)]) -> Settings {
    [("server", SERVER), ("from", FROM), ("to", TEAM)]
        .iter()
        .chain(changes)
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

pub fn password() -> Secrets {
    [("smtp".to_owned(), PASSWORD.as_bytes().to_vec())].into()
}

pub fn call(arguments: Value) -> DeviceCall {
    DeviceCall {
        op: "mail.send".to_owned(),
        arguments,
        idempotency_key: Some(KEY.to_owned()),
        confidentiality: Confidentiality::Public,
        scope: Vec::new(),
        resolved: None,
    }
}

pub fn letter(text: &str, subject: &str) -> DeviceCall {
    call(json!({ "text": text, "to": TEAM, "subject": subject }))
}

pub fn reason(answer: Result<String, DriverError>) -> String {
    match answer {
        Err(DriverError::Permanent { reason }) => reason,
        other => panic!("not a permanent failure: {other:?}"),
    }
}

pub struct Desk {
    pub mail: Arc<Mail>,
    pub network: Arc<FakeNetwork>,
    _proxy: ProxyHandle,
}

impl Desk {
    pub fn closed(network: FakeNetwork, rules: &[&str]) -> Desk {
        let network = Arc::new(network);
        let (stream, proxy) = serve(rules, Limits::default(), &network);
        Desk {
            mail: Arc::new(Mail::new(stream)),
            network,
            _proxy: proxy,
        }
    }

    pub fn nowhere() -> Desk {
        let network = FakeNetwork::to("127.0.0.1:9".parse().unwrap()).answering(&[PUBLIC]);
        Desk::closed(network, &[SERVER])
    }

    pub async fn towards(postbox: &Postbox, changes: &[(&str, &str)], secrets: Secrets) -> Desk {
        let network = FakeNetwork::to(postbox.address).answering(&[PUBLIC]);
        let desk = Desk::closed(network, &[SERVER]);
        let mut settings = settings(changes);
        settings
            .entry("ca_file".to_owned())
            .or_insert_with(|| postbox.root());
        desk.mail.configure(&settings, &secrets).await.unwrap();
        desk
    }

    pub async fn open(postbox: &Postbox) -> Desk {
        Desk::towards(postbox, &[], password()).await
    }

    pub async fn hurried(postbox: &Postbox) -> Desk {
        Desk::towards(postbox, &[("timeout_secs", "1")], password()).await
    }

    pub async fn send(&self, call: &DeviceCall) -> Result<String, DriverError> {
        self.mail.call(call).await
    }

    pub fn stayed_home(&self) -> bool {
        self.network.queries().is_empty() && self.network.dialed().is_empty()
    }
}
