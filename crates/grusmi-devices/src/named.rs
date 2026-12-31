use std::collections::BTreeMap;
use std::sync::Arc;

use grusmi_abi::JobId;
use grusmi_abi::device::Manifest;
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError};
use serde_json::Value;

#[derive(Clone)]
pub struct InNode {
    driver: Arc<dyn DeviceDriver>,
    manifest: Manifest,
    names: Arc<BTreeMap<String, String>>,
}

impl InNode {
    pub fn new(prefix: &str, driver: Arc<dyn DeviceDriver>) -> Result<InNode, String> {
        let own = driver.describe();
        let manifest = own.in_node(prefix)?;
        let shown = manifest.ops.iter().map(|spec| spec.name.clone());
        let names = shown.zip(own.ops.into_iter().map(|spec| spec.name));
        let names = Arc::new(names.collect());
        Ok(InNode {
            driver,
            manifest,
            names,
        })
    }

    fn own_name<'n>(&'n self, shown: &'n str) -> &'n str {
        self.names.get(shown).map_or(shown, String::as_str)
    }

    fn own_call(&self, call: &DeviceCall) -> DeviceCall {
        DeviceCall {
            op: self.own_name(&call.op).to_owned(),
            ..call.clone()
        }
    }
}

fn told_as(shown: &str, error: DriverError) -> DriverError {
    let op = shown.to_owned();
    match error {
        DriverError::UnknownOperation { .. } => DriverError::UnknownOperation { op },
        DriverError::OutOfScope { target, .. } => DriverError::OutOfScope { op, target },
        other => other,
    }
}

impl Driver for InNode {
    fn describe(&self) -> Manifest {
        self.manifest.clone()
    }

    fn configure<'a>(
        &'a self,
        settings: &'a BTreeMap<String, String>,
        secrets: &'a BTreeMap<String, Vec<u8>>,
    ) -> BoxFuture<'a, Result<(), DriverError>> {
        self.driver.configure(settings, secrets)
    }

    fn probe(&self) -> BoxFuture<'_, bool> {
        self.driver.probe()
    }

    fn shutdown(&self) -> BoxFuture<'_, ()> {
        self.driver.shutdown()
    }
}

impl DeviceDriver for InNode {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move {
            let own = self.own_call(call);
            let answer = self.driver.call(&own).await;
            answer.map_err(|error| told_as(&call.op, error))
        })
    }

    fn look<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<Vec<u8>, DriverError>> {
        Box::pin(async move {
            let own = self.own_call(call);
            let content = self.driver.look(&own).await;
            content.map_err(|error| told_as(&call.op, error))
        })
    }

    fn ready(&self) -> BoxFuture<'_, Result<(), DriverError>> {
        self.driver.ready()
    }

    fn for_job(&self, job: JobId) -> Option<Arc<dyn DeviceDriver>> {
        let driver = self.driver.for_job(job)?;
        Some(Arc::new(InNode {
            driver,
            ..self.clone()
        }))
    }

    fn resolve<'a>(
        &'a self,
        op: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<Option<String>, DriverError>> {
        Box::pin(async move {
            let path = self.driver.resolve(self.own_name(op), arguments).await;
            path.map_err(|error| told_as(op, error))
        })
    }
}
