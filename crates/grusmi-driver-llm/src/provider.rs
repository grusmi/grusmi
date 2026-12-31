use std::collections::BTreeMap;

use grusmi_abi::device::Manifest;
use grusmi_abi::{CpuError, CpuRequest};
use grusmi_driver::redact::Redactor;
use grusmi_hal::{CoreEvent, DriverError, IMAGES_FLAG, core_manifest};
use http::header::AUTHORIZATION;
use http::{HeaderName, HeaderValue};
use serde_json::Value;

pub type Settings = BTreeMap<String, String>;

pub struct Outgoing {
    pub body: Value,
    pub headers: Vec<(HeaderName, HeaderValue)>,
}

impl From<Value> for Outgoing {
    fn from(body: Value) -> Outgoing {
        Outgoing {
            body,
            headers: Vec::new(),
        }
    }
}

pub struct Refused {
    pub status: u16,
    pub body: String,
}

impl Refused {
    pub fn param(&self) -> Option<String> {
        let body: Value = serde_json::from_str(&self.body).ok()?;
        body["error"]["param"].as_str().map(str::to_owned)
    }
}

pub fn permanent(reason: impl Into<String>) -> CpuError {
    CpuError::Permanent {
        reason: reason.into(),
    }
}

pub fn permanent_driver(reason: impl Into<String>) -> DriverError {
    permanent(reason).into()
}

pub trait Provider: Sized + Send + Sync + 'static {
    const NAME: &'static str;
    const ROUTE: &'static str;
    type Answer: Answer;

    fn configure(base_url: &str, model: &str, settings: &Settings) -> Result<Self, String>;

    fn credential(secret: &[u8]) -> Result<(HeaderName, HeaderValue), http::Error> {
        let value = HeaderValue::from_bytes(&[b"Bearer ", secret].concat())?;
        Ok((AUTHORIZATION, value))
    }

    fn headers(&self) -> Vec<(HeaderName, HeaderValue)> {
        Vec::new()
    }

    fn request(&self, request: &CpuRequest) -> Result<Outgoing, CpuError>;

    fn adapts(&self, _refused: &Refused, _sent: &Value) -> bool {
        false
    }

    fn answer(&self, request: &CpuRequest, redactor: &Redactor) -> Self::Answer;

    fn manifest() -> Manifest {
        Manifest {
            flags: vec![IMAGES_FLAG.to_owned()],
            ..core_manifest(Self::NAME)
        }
    }
}

pub trait Answer: Send {
    fn apply(&mut self, chunk: &Value) -> Result<Vec<CoreEvent>, DriverError>;

    fn apply_whole(&mut self, body: &Value) -> Result<Vec<CoreEvent>, DriverError>;

    fn shows_progress(chunk: &Value) -> bool;

    fn done(&mut self);

    fn is_done(&self) -> bool;

    fn is_finished(&self) -> bool;

    fn finish(self) -> Result<Vec<CoreEvent>, DriverError>;
}
