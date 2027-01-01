use std::collections::BTreeMap;

use grusmi_driver::Secrets;
use grusmi_hal::BoxFuture;

use crate::registry::Package;

pub struct Errand {
    pub name: String,
    pub package: Package,
    pub settings: BTreeMap<String, String>,
    pub network: Vec<String>,
    pub paths: Vec<String>,
    pub secrets: Secrets,
}

pub trait Messenger: Send {
    fn ask(self: Box<Self>, op: &'static str) -> BoxFuture<'static, Result<String, String>>;
}

pub trait Errands: Send + Sync {
    fn prepare(&self, errand: Errand) -> BoxFuture<'static, Result<Box<dyn Messenger>, String>>;
}

pub struct Nobody;

impl Errands for Nobody {
    fn prepare(&self, _errand: Errand) -> BoxFuture<'static, Result<Box<dyn Messenger>, String>> {
        Box::pin(async { Err("this daemon starts no drivers".to_owned()) })
    }
}
