#![deny(clippy::print_stdout)]

mod answer;
mod challenge;
mod keys;
mod line;
mod link;
mod schema;
mod session;
mod settings;
mod sign_in;
mod tools;
mod wire;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use grusmi_abi::bridge::{
    NODE_OPS_FLAG, NodeOp, OPS_PREFIX, SURVEY_OP, filled, holes_of, split_by,
};
use grusmi_abi::destinations::{admits, listed};
use grusmi_abi::device::{DriverClass, Manifest, OpClass};
use grusmi_abi::network::MCP_DRIVER;
use grusmi_abi::session::{ASK_OP, LOOK_OP};
use grusmi_driver::redact::Redactor;
use grusmi_egress::EgressSlot;
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError};
use serde_json::{Map, Value};
use tokio::net::UnixStream;
use tokio::time::timeout;

use crate::answer::Unusable;
use crate::keys::Keys;
use crate::link::Source;
use crate::schema::{header_value, headers, required, typed};
use crate::session::{Known, Session};
use crate::settings::Settings;
use crate::sign_in::SignIn;
use crate::tools::Tool;
use crate::wire::{HEADER_MISMATCH, Trouble, Wire};

const IN_DOUBT: &str = "it may have taken effect";
const NOT_FOUND: u16 = 404;

pub fn mcp_manifest() -> Manifest {
    Manifest {
        driver: MCP_DRIVER.to_owned(),
        version: 1,
        class: DriverClass::Device,
        abi: vec![1],
        flags: vec![NODE_OPS_FLAG.to_owned()],
        ops: Vec::new(),
    }
}

pub struct Mcp {
    egress: EgressSlot,
    bridge: RwLock<Option<Arc<Bridge>>>,
    sign_in: RwLock<Option<Arc<SignIn>>>,
}

struct Bridge {
    session: Session,
    ops: BTreeMap<String, NodeOp>,
    admitted: BTreeMap<String, Vec<String>>,
    timeout: Duration,
    redactor: Option<Redactor>,
}

type Values = BTreeMap<String, String>;

struct Prepared {
    arguments: Value,
    mirrored: Vec<(String, String)>,
}

fn permanent(reason: impl Into<String>) -> DriverError {
    DriverError::Permanent {
        reason: reason.into(),
    }
}

fn in_doubt(reason: &str) -> DriverError {
    permanent(format!("EINTR: {reason}; {IN_DOUBT}"))
}

fn values(op: &NodeOp, call: &DeviceCall, admitted: &[String]) -> Result<Values, DriverError> {
    let mut values = Values::new();
    for hole in holes_of(&op.phrase) {
        let text = call.arguments.get(hole).and_then(Value::as_str);
        let text = text.ok_or_else(|| permanent(format!("missing argument `{hole}`")))?;
        values.insert(hole.to_owned(), text.to_owned());
    }
    if op.to.is_empty() {
        return Ok(values);
    }
    let target = values.get(&op.to).cloned().unwrap_or_default();
    if !admits(admitted, &target) {
        return Err(DriverError::OutOfScope {
            op: call.op.clone(),
            target,
        });
    }
    if let Some(pattern) = op.split.get(&op.to) {
        let parts = split_by(pattern, &target)
            .ok_or_else(|| permanent(format!("`{target}` does not read as `{pattern}`")))?;
        values.extend(parts);
    }
    Ok(values)
}

fn checked<'l>(op: &NodeOp, known: &'l Known) -> Result<&'l Tool, String> {
    let shown = op.name.as_str();
    let tool = known.listing.tool(&op.tool).ok_or_else(|| {
        format!(
            "the operation `{shown}` is blocked: the server no longer has `{}`",
            op.tool
        )
    })?;
    if let Some(problem) = &tool.problem {
        return Err(format!(
            "the operation `{shown}` is blocked: `{}` cannot be used, {problem}",
            op.tool
        ));
    }
    if tool.fingerprint != op.fingerprint {
        return Err(format!(
            "the operation `{shown}` is blocked: the server changed `{}` after this node was approved; see the change with grusmi node draft <node> --compare",
            op.tool
        ));
    }
    Ok(tool)
}

fn prepared(op: &NodeOp, tool: &Tool, values: &Values) -> Result<Prepared, String> {
    let mut arguments = Map::new();
    let known = tool.input.get("properties").and_then(Value::as_object);
    for (name, template) in &op.arguments {
        if known.is_some_and(|known| !known.contains_key(name)) {
            return Err(format!("`{}` takes no argument `{name}`", op.tool));
        }
        let text = filled(template, values)
            .ok_or_else(|| format!("the argument `{name}` cannot be filled"))?;
        let is_fixed = holes_of(template).is_empty();
        arguments.insert(name.clone(), typed(&tool.input, name, &text, is_fixed)?);
    }
    let missing = required(&tool.input)
        .into_iter()
        .find(|name| !arguments.contains_key(*name));
    if let Some(name) = missing {
        let name: String = name.chars().take(60).collect();
        return Err(format!(
            "`{}` requires an argument that the node does not send: {}",
            op.tool,
            Value::String(name)
        ));
    }
    let arguments = Value::Object(arguments);
    let mut mirrored = Vec::new();
    for (header, path) in headers(&tool.input)? {
        let value = header_value(&arguments, &path)?;
        mirrored.extend(value.map(|value| (header, value)));
    }
    Ok(Prepared {
        arguments,
        mirrored,
    })
}

impl Bridge {
    fn told(&self, trouble: &Trouble, has_effects: bool) -> DriverError {
        match trouble {
            Trouble::Lost(reason) if has_effects => in_doubt(reason),
            trouble => permanent(trouble.reason()),
        }
    }

    fn hide(&self, error: DriverError) -> DriverError {
        match &self.redactor {
            Some(redactor) => redactor.error(error),
            None => error,
        }
    }

    fn hidden(&self, text: String) -> String {
        match &self.redactor {
            Some(redactor) => redactor.snippet(&text, text.len()),
            None => text,
        }
    }

    async fn after(&self, trouble: &Trouble) {
        match trouble {
            Trouble::Refused {
                status: NOT_FOUND, ..
            } => self.session.forget().await,
            Trouble::Refused {
                code: Some(HEADER_MISMATCH),
                ..
            } => self.session.doubt_the_list().await,
            _ => {}
        }
    }

    async fn attempt(
        &self,
        op: &NodeOp,
        values: &Values,
        is_sent: &AtomicBool,
    ) -> Result<Result<Value, Trouble>, DriverError> {
        let known = match self.session.known().await {
            Ok(known) => known,
            Err(trouble) => return Err(self.hide(self.told(&trouble, false))),
        };
        let tool = match checked(op, &known) {
            Ok(tool) => tool,
            Err(reason) => {
                self.session.doubt_the_list().await;
                return Err(permanent(reason));
            }
        };
        let ready = prepared(op, tool, values).map_err(permanent)?;
        is_sent.store(true, Ordering::SeqCst);
        let called = self
            .session
            .call(&known, &op.tool, &ready.arguments, ready.mirrored)
            .await;
        Ok(called)
    }

    async fn perform(
        &self,
        op: &NodeOp,
        values: &Values,
        is_sent: &AtomicBool,
    ) -> Result<String, DriverError> {
        let has_effects = op.class != OpClass::Observe;
        let mut called = self.attempt(op, values, is_sent).await?;
        if let Err(trouble) = &called {
            self.after(trouble).await;
            let is_worth_repeating = matches!(
                trouble,
                Trouble::Lost(_)
                    | Trouble::Refused {
                        status: NOT_FOUND,
                        ..
                    }
            );
            let never_ran = matches!(trouble, Trouble::Ended);
            if never_ran || (!has_effects && is_worth_repeating) {
                called = self.attempt(op, values, is_sent).await?;
            }
        }
        let result = called.map_err(|trouble| self.hide(self.told(&trouble, has_effects)))?;
        match answer::text(&result) {
            Ok(text) => Ok(self.hidden(text)),
            Err(Unusable::Unclear(reason)) if has_effects => Err(self.hide(in_doubt(&reason))),
            Err(Unusable::Failed(reason) | Unusable::Unclear(reason)) => {
                Err(self.hide(permanent(reason)))
            }
        }
    }

    async fn call(&self, call: &DeviceCall) -> Result<String, DriverError> {
        let op = self
            .ops
            .get(&call.op)
            .ok_or_else(|| DriverError::UnknownOperation {
                op: call.op.clone(),
            })?;
        let admitted = self.admitted.get(&op.to).map_or(&[][..], Vec::as_slice);
        let values = values(op, call, admitted)?;
        let is_sent = AtomicBool::new(false);
        let performed = self.perform(op, &values, &is_sent);
        timeout(self.timeout, performed).await.unwrap_or_else(|_| {
            let has_doubt = op.class != OpClass::Observe && is_sent.load(Ordering::SeqCst);
            let doubt = if has_doubt {
                format!("; {IN_DOUBT}")
            } else {
                String::new()
            };
            Err(permanent(format!(
                "ETIMEDOUT: the server did not answer in {} s{doubt}",
                self.timeout.as_secs()
            )))
        })
    }

    async fn survey(&self) -> Result<String, DriverError> {
        let survey = timeout(self.timeout, self.session.survey())
            .await
            .map_err(|_| permanent("the server did not answer in time"))?
            .map_err(|trouble| self.hide(self.told(&trouble, false)))?;
        let survey = serde_json::to_string(&survey);
        survey
            .map(|survey| self.hidden(survey))
            .map_err(|error| permanent(error.to_string()))
    }
}

impl Mcp {
    pub fn new(egress: UnixStream) -> Mcp {
        Mcp {
            egress: EgressSlot::new(egress),
            bridge: RwLock::default(),
            sign_in: RwLock::default(),
        }
    }

    async fn signs_in(&self, op: &str) -> Result<String, DriverError> {
        let sign_in = self
            .sign_in
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| permanent("the driver has no session to start"))?;
        sign_in.perform(op).await.map_err(permanent)
    }

    fn bridge(&self) -> Result<Arc<Bridge>, DriverError> {
        self.bridge
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| permanent("the driver is not configured"))
    }

    async fn prepare(
        &self,
        settings: &BTreeMap<String, String>,
        secrets: &BTreeMap<String, Vec<u8>>,
    ) -> Result<(), DriverError> {
        let egress = self.egress.open().await.map_err(permanent)?;
        let sign_in = SignIn::read(settings, secrets, egress.clone()).map_err(permanent)?;
        if let Some(sign_in) = sign_in {
            *self.sign_in.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(sign_in));
            return Ok(());
        }
        let read = Settings::read(settings, secrets).map_err(permanent)?;
        let keys = read.session.map(|name| Keys::new(name, egress.clone()));
        let late = keys.as_ref().map(|keys| keys.late.clone());
        let has_secrets = !secrets.is_empty() || late.is_some();
        let source = match read.url {
            Some(url) => {
                let wire = Wire::new(url, read.headers, egress, read.roots.as_deref(), keys);
                Source::Remote(Arc::new(wire.map_err(permanent)?))
            }
            None => Source::Local(egress),
        };
        let admitted = read.ops.iter().filter_map(|op| {
            let setting = settings.get(&op.to)?;
            Some((op.to.clone(), listed(setting)))
        });
        let bridge = Bridge {
            session: Session::new(source),
            admitted: admitted.collect(),
            timeout: read.timeout,
            redactor: has_secrets
                .then(|| Redactor::new(secrets).with_late(late.unwrap_or_default())),
            ops: read
                .ops
                .into_iter()
                .map(|op| (format!("{OPS_PREFIX}.{}", op.name), op))
                .collect(),
        };
        *self.bridge.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(bridge));
        Ok(())
    }
}

impl Driver for Mcp {
    fn describe(&self) -> Manifest {
        mcp_manifest()
    }

    fn configure<'a>(
        &'a self,
        settings: &'a BTreeMap<String, String>,
        secrets: &'a BTreeMap<String, Vec<u8>>,
    ) -> BoxFuture<'a, Result<(), DriverError>> {
        Box::pin(self.prepare(settings, secrets))
    }

    fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            *self.bridge.write().unwrap_or_else(PoisonError::into_inner) = None;
            *self.sign_in.write().unwrap_or_else(PoisonError::into_inner) = None;
        })
    }
}

impl DeviceDriver for Mcp {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move {
            if [LOOK_OP, ASK_OP].contains(&call.op.as_str()) {
                return self.signs_in(&call.op).await;
            }
            let bridge = self.bridge()?;
            if call.op == SURVEY_OP {
                return bridge.survey().await;
            }
            bridge.call(call).await
        })
    }
}
