use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use grusmi_abi::{Confidentiality, JobId};
use grusmi_devices::{Answer, Copies, CopyDriver, CopyLimits, DeviceTable, FileDriver};
use grusmi_hal::DeviceCall;
use serde_json::json;
use tempfile::TempDir;

use super::{ROOMY, scoped_call};

pub struct Bench {
    pub dir: TempDir,
    pub copies: Arc<Copies>,
    pub table: DeviceTable,
}

impl Bench {
    pub fn new() -> Bench {
        Bench::with(ROOMY)
    }

    pub fn with(limits: CopyLimits) -> Bench {
        let dir = TempDir::new().unwrap();
        let project = dir.path().join("project");
        fs::create_dir_all(project.join("src/tests")).unwrap();
        fs::write(project.join("src/run.sh"), "echo 1\n").unwrap();
        fs::set_permissions(project.join("src/run.sh"), PermissionsExt::from_mode(0o755)).unwrap();
        fs::write(project.join("src/tests/one"), "1\n").unwrap();
        symlink("run.sh", project.join("src/start")).unwrap();
        let copies = Arc::new(Copies::new(&dir.path().join("copies"), limits));
        let files = FileDriver::new(&project, true)
            .unwrap()
            .with_copies(copies.clone());
        let mut table = DeviceTable::new();
        table
            .register_as("files", Arc::new(files), Confidentiality::Confidential)
            .unwrap();
        table
            .register_as(
                "copies",
                Arc::new(CopyDriver::new(Some(copies.clone()))),
                Confidentiality::Confidential,
            )
            .unwrap();
        Bench { dir, copies, table }
    }

    pub fn project(&self, path: &str) -> PathBuf {
        self.dir.path().join("project").join(path)
    }

    pub fn copy(&self, path: &str) -> PathBuf {
        self.dir.path().join("copies").join(path)
    }

    pub async fn answer(&self, job: u64, call: &DeviceCall) -> Answer {
        self.table.of_job(JobId(job)).answer(call).await
    }

    pub async fn make(&self, job: u64) -> Answer {
        self.answer(job, &copying("src/")).await
    }

    pub async fn problem(&self) -> String {
        match self.make(7).await {
            Answer::Failed(problem) => problem,
            other => panic!("{other:?}"),
        }
    }

    pub fn left(&self) -> Vec<String> {
        listed(&self.copy(""))
    }
}

pub fn listed(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

pub fn copying(path: &str) -> DeviceCall {
    scoped_call(
        "fs.copy",
        &json!({ "path": path, "into": "work" }),
        &["in src/"],
    )
}
