use std::sync::Arc;

use grusmi_abi::device::Manifest;
use grusmi_abi::exe::Scope;
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError};
use serde_json::{Value, json};

pub struct Inside(pub Arc<dyn DeviceDriver>);

fn into_the_copy(arguments: &Value) -> Value {
    let mut arguments = arguments.clone();
    let path = arguments.get("path").and_then(Value::as_str).unwrap_or(".");
    if !path.starts_with('/') {
        arguments["path"] = json!(format!("work/{path}"));
    }
    arguments
}

fn out_of_the_copy(path: &str) -> String {
    match path.strip_prefix("work/") {
        Some(inside) => inside.to_owned(),
        None if path == "work" => ".".to_owned(),
        None if path.starts_with('/') => path.to_owned(),
        None => format!("../{path}"),
    }
}

fn said(error: DriverError) -> DriverError {
    match error {
        DriverError::OutOfScope { op, target } => DriverError::OutOfScope {
            op,
            target: out_of_the_copy(&target),
        },
        DriverError::Permanent { reason } => DriverError::Permanent {
            reason: reason.replace("`work/", "`"),
        },
        other => other,
    }
}

impl Driver for Inside {
    fn describe(&self) -> Manifest {
        self.0.describe()
    }
}

impl DeviceDriver for Inside {
    fn resolve<'a>(
        &'a self,
        op: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<Option<String>, DriverError>> {
        Box::pin(async move {
            let resolved = self.0.resolve(op, &into_the_copy(arguments)).await;
            let path = resolved.map_err(said)?;
            Ok(path.map(|path| match out_of_the_copy(&path) {
                path if path == "." => String::new(),
                path => path,
            }))
        })
    }

    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move {
            let scope = call.scope.iter().map(|scope| match scope {
                Scope::Path(path) => Scope::Path(format!("work/{path}")),
                other => other.clone(),
            });
            let inside = DeviceCall {
                arguments: into_the_copy(&call.arguments),
                scope: scope.collect(),
                resolved: call.resolved.as_ref().map(|path| format!("work/{path}")),
                ..call.clone()
            };
            let answered = self.0.call(&inside).await.map_err(said);
            answered.map(|text| text.replace(" to work/", " to "))
        })
    }
}
