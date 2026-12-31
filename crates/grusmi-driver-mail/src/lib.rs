#![deny(clippy::print_stdout)]

mod letter;
mod session;
mod settings;
mod wire;

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};

use grusmi_abi::Confidentiality;
use grusmi_abi::device::{DriverClass, Manifest, OpClass, OpSpec, PROGRAM_NAME};
use grusmi_egress::EgressSlot;
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError};
use serde_json::json;
use tokio::net::UnixStream;

use crate::letter::SUBJECT_LIMIT;
use crate::session::Session;
use crate::settings::Settings;

pub(crate) const SEND: &str = "mail.send";

pub struct Mail {
    egress: EgressSlot,
    session: RwLock<Option<Arc<Session>>>,
}

pub(crate) fn permanent(reason: impl Into<String>) -> DriverError {
    DriverError::Permanent {
        reason: reason.into(),
    }
}

pub fn mail_manifest() -> Manifest {
    Manifest {
        driver: "mail".to_owned(),
        version: 1,
        class: DriverClass::Device,
        abi: vec![1],
        flags: Vec::new(),
        ops: vec![OpSpec {
            name: SEND.to_owned(),
            description: "Send a plain text email to an address the operator allowed".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "to": { "type": "string" },
                    "subject": {
                        "type": "string",
                        "maxLength": SUBJECT_LIMIT,
                        "default": PROGRAM_NAME
                    }
                },
                "required": ["text", "to"]
            }),
            confidentiality: Confidentiality::Public,
            exports: true,
            effects: true,
            class: OpClass::Emit,
            mode: Some("send".to_owned()),
            destinations: vec!["to".to_owned()],
            phrases: vec![
                "Send {text} to {to}".to_owned(),
                "Send {text} to {to} about {subject}".to_owned(),
            ],
            returns: None,
        }],
    }
}

impl Mail {
    pub fn new(egress: UnixStream) -> Mail {
        Mail {
            egress: EgressSlot::new(egress),
            session: RwLock::default(),
        }
    }

    async fn prepare(
        &self,
        settings: &BTreeMap<String, String>,
        secrets: &BTreeMap<String, Vec<u8>>,
    ) -> Result<(), DriverError> {
        let settings = Settings::read(settings, secrets).map_err(permanent)?;
        let egress = self.egress.open().await.map_err(permanent)?;
        let session = Session::new(settings, egress).map_err(permanent)?;
        *self.session.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(session));
        Ok(())
    }

    fn session(&self) -> Result<Arc<Session>, DriverError> {
        self.session
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| permanent("the driver is not configured"))
    }
}

impl Driver for Mail {
    fn describe(&self) -> Manifest {
        mail_manifest()
    }

    fn configure<'a>(
        &'a self,
        settings: &'a BTreeMap<String, String>,
        secrets: &'a BTreeMap<String, Vec<u8>>,
    ) -> BoxFuture<'a, Result<(), DriverError>> {
        Box::pin(self.prepare(settings, secrets))
    }
}

impl DeviceDriver for Mail {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move {
            if call.op != SEND {
                return Err(DriverError::UnknownOperation {
                    op: call.op.clone(),
                });
            }
            self.session()?.send(call).await
        })
    }
}
