#![allow(dead_code)]

pub mod inside;
pub mod jobs;
pub mod trees;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use grusmi_abi::exe::Scope;
use grusmi_abi::{Confidentiality, JobId};
use grusmi_devices::{Copies, CopyDriver, CopyLimits, FileDriver};
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, DriverError};
use inside::Inside;
use serde_json::Value;
use tempfile::TempDir;

pub const ROOMY: CopyLimits = CopyLimits {
    max_bytes: 1 << 30,
    max_files: 100_000,
};

pub struct Place {
    pub driver: Arc<dyn DeviceDriver>,
    root: PathBuf,
    prefix: &'static str,
    _dir: TempDir,
}

impl Place {
    pub fn node() -> Place {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        Place {
            driver: Arc::new(FileDriver::new(&root, true).unwrap()),
            root,
            prefix: "fs",
            _dir: dir,
        }
    }

    pub fn copy() -> Place {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap().join("7/work");
        std::fs::create_dir_all(&root).unwrap();
        let copies = Arc::new(Copies::new(dir.path(), ROOMY));
        let driver = CopyDriver::new(Some(copies)).for_job(JobId(7)).unwrap();
        Place {
            driver: Arc::new(Inside(driver)),
            root,
            prefix: "copy",
            _dir: dir,
        }
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    pub fn op(&self, action: &str) -> String {
        format!("{}.{action}", self.prefix)
    }
}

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
