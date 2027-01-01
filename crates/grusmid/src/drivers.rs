use std::collections::{BTreeMap, BTreeSet};
use std::future::ready;
use std::sync::Arc;

use grusmi_abi::registry::ProcessView;
use grusmi_abi::{CoreId, JobId, NodeManifest};
use grusmi_hal::{BoxFuture, DeviceDriver};
use grusmi_runtime::{CoreSlot, Cores, SecretStore};

use crate::berths::Berths;
use crate::registry::Package;

pub struct LinkRequest<'a> {
    pub node: &'a NodeManifest,
    pub package: Result<Package, String>,
    pub secrets: &'a Arc<SecretStore>,
    pub berths: &'a Arc<Berths>,
}

pub enum Link {
    Core(CoreSlot),
    Device(Arc<dyn DeviceDriver>),
}

pub trait Drivers: Send + 'static {
    fn link(&mut self, request: LinkRequest<'_>) -> Result<Link, String>;

    fn survey(
        &self,
        _request: LinkRequest<'_>,
    ) -> Result<BoxFuture<'static, Result<String, String>>, String> {
        Err("this daemon starts no drivers".to_owned())
    }

    fn end_job(&mut self, _job: JobId) {}

    fn retain(&mut self, _nodes: &BTreeSet<String>) -> BoxFuture<'static, ()> {
        Box::pin(ready(()))
    }

    fn views(&self) -> BTreeMap<String, ProcessView> {
        BTreeMap::new()
    }
}

fn slot_of(cores: &Cores, request: LinkRequest<'_>) -> Result<Link, String> {
    let name = &request.node.name;
    match (cores.get(&CoreId::new(name.clone())), request.package) {
        (Some(slot), _) => Ok(Link::Core(slot.clone())),
        (None, Err(reason)) => Err(reason),
        (None, Ok(_)) => Err(format!("no core `{name}` is connected")),
    }
}

impl Drivers for Cores {
    fn link(&mut self, request: LinkRequest<'_>) -> Result<Link, String> {
        slot_of(self, request)
    }
}

pub struct Connect<F>(pub F);

impl<F> Drivers for Connect<F>
where
    F: FnMut(&[NodeManifest], &SecretStore) -> Result<Cores, String> + Send + 'static,
{
    fn link(&mut self, request: LinkRequest<'_>) -> Result<Link, String> {
        let cores = (self.0)(std::slice::from_ref(request.node), request.secrets)?;
        slot_of(&cores, request)
    }
}
