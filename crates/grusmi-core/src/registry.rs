use std::collections::BTreeMap;

use crate::policy::{Admission, Dispatch, DomainSelect, Placement, Swapper};

pub type Params = BTreeMap<String, String>;

type Ctor<T> = Box<dyn Fn(&Params) -> Result<Box<T>, String> + Send + Sync>;

#[derive(Default)]
pub struct Registry {
    admission: BTreeMap<String, Ctor<dyn Admission>>,
    swapper: BTreeMap<String, Ctor<dyn Swapper>>,
    domain_select: BTreeMap<String, Ctor<dyn DomainSelect>>,
    dispatch: BTreeMap<String, Ctor<dyn Dispatch>>,
    placement: BTreeMap<String, Ctor<dyn Placement>>,
}

fn build<T: ?Sized>(
    table: &BTreeMap<String, Ctor<T>>,
    kind: &str,
    name: &str,
    params: &Params,
) -> Result<Box<T>, String> {
    let ctor = table
        .get(name)
        .ok_or_else(|| format!("unknown {kind} policy `{name}`"))?;
    ctor(params)
}

impl Registry {
    pub fn register_admission<F>(&mut self, name: &str, ctor: F)
    where
        F: Fn(&Params) -> Result<Box<dyn Admission>, String> + Send + Sync + 'static,
    {
        self.admission.insert(name.to_owned(), Box::new(ctor));
    }

    pub fn register_swapper<F>(&mut self, name: &str, ctor: F)
    where
        F: Fn(&Params) -> Result<Box<dyn Swapper>, String> + Send + Sync + 'static,
    {
        self.swapper.insert(name.to_owned(), Box::new(ctor));
    }

    pub fn register_domain_select<F>(&mut self, name: &str, ctor: F)
    where
        F: Fn(&Params) -> Result<Box<dyn DomainSelect>, String> + Send + Sync + 'static,
    {
        self.domain_select.insert(name.to_owned(), Box::new(ctor));
    }

    pub fn register_dispatch<F>(&mut self, name: &str, ctor: F)
    where
        F: Fn(&Params) -> Result<Box<dyn Dispatch>, String> + Send + Sync + 'static,
    {
        self.dispatch.insert(name.to_owned(), Box::new(ctor));
    }

    pub fn register_placement<F>(&mut self, name: &str, ctor: F)
    where
        F: Fn(&Params) -> Result<Box<dyn Placement>, String> + Send + Sync + 'static,
    {
        self.placement.insert(name.to_owned(), Box::new(ctor));
    }

    pub fn admission(&self, name: &str, params: &Params) -> Result<Box<dyn Admission>, String> {
        build(&self.admission, "admission", name, params)
    }

    pub fn swapper(&self, name: &str, params: &Params) -> Result<Box<dyn Swapper>, String> {
        build(&self.swapper, "swapper", name, params)
    }

    pub fn domain_select(
        &self,
        name: &str,
        params: &Params,
    ) -> Result<Box<dyn DomainSelect>, String> {
        build(&self.domain_select, "domain", name, params)
    }

    pub fn dispatch(&self, name: &str, params: &Params) -> Result<Box<dyn Dispatch>, String> {
        build(&self.dispatch, "dispatch", name, params)
    }

    pub fn placement(&self, name: &str, params: &Params) -> Result<Box<dyn Placement>, String> {
        build(&self.placement, "placement", name, params)
    }
}
