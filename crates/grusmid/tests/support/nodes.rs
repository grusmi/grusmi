#![allow(dead_code)]

use std::path::Path;

use grusmi_abi::control::{Call, Client, JobStatus};
use grusmi_abi::registry::{NodeEntry, ProcessView, RegistryView};
use grusmi_abi::{JobId, NodeManifest, PackageContents};
use grusmi_runtime::DaemonFile;
use grusmid::{Handle, Started, start};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;
use tempfile::TempDir;

use crate::support::{driver_pool, finished, options, run_task};

pub fn core(name: &str, port: u16) -> String {
    format!(
        "[[nodes]]\nname = \"{name}\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nbase_url = \"http://127.0.0.1:{port}/v1\"\nmodel = \"m\"\n[nodes.core]\nconcurrency = 1\n\n"
    )
}

pub fn operator() -> Client {
    Client {
        uid: 1000,
        exe: Some("/usr/bin/grusmi".to_owned()),
    }
}

pub async fn ask(handle: &Handle, call: Call) -> Value {
    handle.registry(operator(), call).await.unwrap()
}

pub async fn launch(state: &TempDir, file: &str) -> Started {
    let mut options = options(state.path());
    options.file = DaemonFile::parse(file).unwrap();
    start(options, driver_pool(state)).await.unwrap()
}

pub async fn entry(handle: &Handle, name: &str) -> NodeEntry {
    let view = ask(handle, Call::Registry).await;
    let view: RegistryView = serde_json::from_value(view).unwrap();
    view.nodes
        .into_iter()
        .find(|entry| entry.manifest.name == name)
        .unwrap()
}

pub async fn view(handle: &Handle, name: &str) -> ProcessView {
    entry(handle, name).await.process.unwrap()
}

pub async fn done(handle: &Handle, job: JobId) -> String {
    let summary = finished(handle.attach(job).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    summary.output.unwrap()
}

pub async fn answers(handle: &Handle, name: &str) -> String {
    let job = run_task(handle, name, "", "Say it").await;
    done(handle, job).await
}

pub async fn stopped(daemon: Started) {
    daemon.handle.stop();
    daemon.task.await.unwrap().unwrap();
}

pub fn alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

pub async fn add_node(handle: &Handle, manifest: &NodeManifest) {
    let call = Call::NodeAdd {
        manifest: Box::new(manifest.clone()),
        approve: Some(manifest.digest()),
    };
    ask(handle, call).await;
}

pub fn manifest(text: &str) -> NodeManifest {
    DaemonFile::parse(text).unwrap().nodes.remove(0)
}

pub fn next_version(package: &PackageContents) -> PackageContents {
    let listing = str::from_utf8(package.get("driver.toml").unwrap()).unwrap();
    let mut next = package.clone();
    next.add("driver.toml", format!("files = [\"v2\"]\n{listing}").into())
        .unwrap();
    next.add("v2", b"2".to_vec()).unwrap();
    next
}

pub fn web(name: &str, hosts: &str) -> String {
    format!(
        "[[nodes]]\nname = \"{name}\"\ndriver = \"http\"\nclass = \"device\"\nmax_confidentiality = \"public\"\n[nodes.settings]\nhosts = \"{hosts}\"\n\n"
    )
}

pub fn freeze(pid: u32) {
    kill_process(Pid::from_raw(pid as i32).unwrap(), Signal::STOP).unwrap();
}
