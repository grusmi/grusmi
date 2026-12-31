#![allow(dead_code)]

#[path = "../../../grusmi-egress/tests/support/mod.rs"]
pub mod egress;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use egress::{FakeNetwork, PUBLIC, serve};
use grusmi_abi::Confidentiality;
use grusmi_abi::exe::Scope;
use grusmi_driver_http::Http;
use grusmi_egress::{Limits, ProxyHandle};
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError};
use serde_json::Value;

pub fn reason(error: DriverError) -> String {
    match error {
        DriverError::Permanent { reason } => reason,
        other => format!("{other:?}"),
    }
}

pub fn call(op: &str, arguments: &Value) -> DeviceCall {
    DeviceCall {
        op: op.to_owned(),
        arguments: arguments.clone(),
        idempotency_key: None,
        confidentiality: Confidentiality::Confidential,
        scope: Vec::new(),
        resolved: None,
    }
}

pub fn scoped_call(op: &str, arguments: &Value, scope: &[&str]) -> DeviceCall {
    DeviceCall {
        scope: scope
            .iter()
            .map(|text| text.parse::<Scope>().unwrap())
            .collect(),
        ..call(op, arguments)
    }
}

pub trait Invoke {
    fn invoke<'a>(
        &'a self,
        op: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<String, String>>;
}

impl<T: DeviceDriver + ?Sized> Invoke for T {
    fn invoke<'a>(
        &'a self,
        op: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move { self.call(&call(op, arguments)).await.map_err(reason) })
    }
}

pub fn settings(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    entries
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

pub fn secrets() -> BTreeMap<String, Vec<u8>> {
    BTreeMap::new()
}

fn rules(hosts: &[&str]) -> Vec<String> {
    hosts
        .iter()
        .flat_map(|host| match host.contains(':') {
            true => vec![(*host).to_owned()],
            false => vec![format!("{host}:80"), format!("{host}:443")],
        })
        .collect()
}

pub fn unconfigured_with(network: FakeNetwork, hosts: &[&str]) -> (Arc<Http>, ProxyHandle) {
    let rules = rules(hosts);
    let rules: Vec<&str> = rules.iter().map(String::as_str).collect();
    let (stream, proxy) = serve(&rules, Limits::default(), &Arc::new(network));
    (Arc::new(Http::new(stream)), proxy)
}

pub fn unconfigured(server: SocketAddr, hosts: &[&str]) -> (Arc<Http>, ProxyHandle) {
    unconfigured_with(FakeNetwork::to(server).answering(&[PUBLIC]), hosts)
}

pub async fn towards(network: FakeNetwork, hosts: &[&str]) -> (Arc<Http>, ProxyHandle) {
    let (http, proxy) = unconfigured_with(network, hosts);
    let listed = hosts.join(",");
    let entries: &[(&str, &str)] = match hosts {
        [] => &[],
        _ => &[("hosts", &listed)],
    };
    http.configure(&settings(entries), &secrets())
        .await
        .unwrap();
    (http, proxy)
}

pub async fn driver(hosts: &[&str]) -> (Arc<Http>, ProxyHandle) {
    let port = hosts.iter().find_map(|host| host.split_once(':'));
    let server = format!("127.0.0.1:{}", port.map_or("9", |(_, port)| port));
    let network = FakeNetwork::to(server.parse().unwrap()).answering(&[PUBLIC]);
    towards(network, hosts).await
}
