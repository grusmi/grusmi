use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use grusmi_abi::copies::COPY_NODE;
use grusmi_abi::destinations::HOSTS;
use grusmi_abi::exe::Scope;
use grusmi_abi::{Confidentiality, Executable};
use grusmi_devices::{
    CommandDriver, Copies, CopyDriver, DeviceTable, Fetch, Fetched, FileDriver, HttpDriver, InNode,
    RUN_DRIVER,
};
use grusmi_hal::{BoxFuture, DeviceDriver, DriverError};
use grusmi_runtime::CopiesFile;
use tempfile::TempDir;
use url::Url;

use crate::casefile::{Case, HttpAnswer, NodeSection};
use crate::check::{Nodes, file_prefixes, is_inside, sites, web_url};
use crate::commands::Answers as CommandAnswers;
use crate::images::decode;
use crate::simulated::{Simulated, manifest};

pub struct Bench {
    pub table: DeviceTable,
    folder: TempDir,
    answers: Arc<Answers>,
    simulated: Vec<Arc<Simulated>>,
    commands: Arc<CommandAnswers>,
}

#[derive(Default)]
struct Answers {
    pages: BTreeMap<Url, Fetched>,
    asked: Mutex<BTreeSet<Url>>,
}

impl Fetch for Answers {
    fn fetch<'a>(&'a self, url: Url, _: usize) -> BoxFuture<'a, Result<Fetched, DriverError>> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(url.clone());
        let answer = self
            .pages
            .get(&url)
            .cloned()
            .ok_or_else(|| DriverError::Permanent {
                reason: "request failed: error sending request".to_owned(),
            });
        Box::pin(async move { answer })
    }
}

fn host_entry(url: &Url) -> Option<String> {
    let host = url.host_str()?;
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    })
}

fn answers_and_hosts(
    executable: &Executable,
    answers: &[HttpAnswer],
) -> Result<(Arc<Answers>, BTreeSet<String>), String> {
    let mut hosts: BTreeSet<String> = executable
        .can
        .iter()
        .filter_map(|capability| match &capability.scope {
            Some(Scope::Host(host)) => Some(host.clone()),
            _ => None,
        })
        .collect();
    let mut pages = BTreeMap::new();
    for answer in answers {
        let url = web_url(&answer.url)?;
        hosts.extend(host_entry(&url));
        pages.insert(
            url,
            Fetched {
                status: answer.status,
                body: answer.body.clone().into_bytes(),
            },
        );
    }
    let answers = Arc::new(Answers {
        pages,
        ..Answers::default()
    });
    Ok((answers, hosts))
}

fn write_file(root: &Path, path: &str, content: &[u8]) -> Result<(), String> {
    if !is_inside(path) {
        return Err(format!("\"{path}\" leaves its node"));
    }
    let target = root.join(path);
    target
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| fs::write(&target, content))
        .map_err(|error| format!("cannot write \"{path}\" of the case: {error}"))
}

impl Bench {
    pub fn new(executable: &Executable, nodes: &Nodes, case: &Case) -> Result<Bench, String> {
        let folder = tempfile::tempdir()
            .map_err(|error| format!("cannot create the folder of the case: {error}"))?;
        let limits = CopiesFile::default().limits();
        let copies = Arc::new(Copies::new(&folder.path().join(COPY_NODE), limits));
        let mut table = DeviceTable::new();
        for prefix in file_prefixes(executable, nodes) {
            let root = folder.path().join(prefix);
            fs::create_dir(&root)
                .map_err(|error| format!("cannot create the folder of `{prefix}`: {error}"))?;
            for (path, content) in case.files.get(prefix).into_iter().flatten() {
                write_file(&root, path, content.as_bytes())?;
            }
            for (path, text) in case.images.get(prefix).into_iter().flatten() {
                write_file(&root, path, &decode(path, text)?)?;
            }
            let section = nodes.get(prefix).cloned().unwrap_or_default();
            let driver = FileDriver::new(&root, section.confidential)?
                .with_prefix(prefix)
                .with_copies(copies.clone());
            table.register_as(prefix, Arc::new(driver), section.confidentiality())?;
        }
        table.register_as(
            COPY_NODE,
            Arc::new(CopyDriver::new(Some(copies.clone()))),
            Confidentiality::Confidential,
        )?;
        let mut simulated = Vec::new();
        for (node, section) in nodes.iter().filter(|(_, section)| section.is_simulated()) {
            let driver = Arc::new(Simulated::new(manifest(node, section)?, &case.answers));
            table.register_as(node, driver.clone(), section.confidentiality())?;
            table.let_commit(node, &driver.commits())?;
            simulated.push(driver);
        }
        let (answers, hosts) = answers_and_hosts(executable, &case.http)?;
        for node in sites(nodes) {
            let section = nodes.get(node).filter(|section| section.reaches_sites());
            let ceiling = section.map_or(Confidentiality::Public, NodeSection::confidentiality);
            let listed = section.and_then(|section| section.settings.get(HOSTS));
            let listed = listed.map(|hosts| hosts.split(',').collect());
            let hosts: Vec<&str> =
                listed.unwrap_or_else(|| hosts.iter().map(String::as_str).collect());
            let http: Arc<dyn DeviceDriver> =
                Arc::new(HttpDriver::with_fetch(hosts, answers.clone())?);
            let driver = InNode::new(node, http)?;
            table.register_as(node, Arc::new(driver), ceiling)?;
        }
        let commands = Arc::new(CommandAnswers::new(&executable.commands, &case.commands));
        if !executable.commands.is_empty() {
            let driver = CommandDriver::new(executable.commands.clone(), commands.clone())
                .with_copies(copies.clone());
            table.register_as(RUN_DRIVER, Arc::new(driver), Confidentiality::Confidential)?;
        }
        Ok(Bench {
            table,
            folder,
            answers,
            simulated,
            commands,
        })
    }

    pub(crate) fn unanswered(&self) -> Option<String> {
        self.simulated.iter().find_map(|node| node.unanswered())
    }

    pub(crate) fn unused_answers(&self) -> Vec<(String, usize)> {
        self.simulated
            .iter()
            .flat_map(|node| node.unused())
            .collect()
    }

    pub(crate) fn unused_commands(&self) -> Vec<String> {
        self.commands.unused()
    }

    pub(crate) fn unasked(&self) -> Vec<String> {
        let asked = self
            .answers
            .asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.answers
            .pages
            .keys()
            .filter(|url| !asked.contains(url))
            .map(ToString::to_string)
            .collect()
    }

    pub fn root(&self, prefix: &str) -> Option<PathBuf> {
        Some(self.folder.path().join(prefix)).filter(|root| root.is_dir())
    }

    pub fn file(&self, prefix: &str, path: &str) -> Option<String> {
        if !is_inside(path) {
            return None;
        }
        let mut target = self.root(prefix)?;
        for segment in path.split('/') {
            target.push(segment);
            if target.symlink_metadata().ok()?.is_symlink() {
                return None;
            }
        }
        fs::read_to_string(target).ok()
    }
}
