use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};

use grusmi_abi::{CpuError, CpuRequest, ToolSpec};
use grusmi_driver::redact::Redactor;
use serde_json::{Map, Value, json};

use crate::assembler::Assembler;
use crate::echo::Origin;
use crate::names::Names;
use crate::wire::{LimitField, request_body};
use crate::{Outgoing, Provider, Refused, Settings};

pub trait Dialect: Send + Sync + 'static {
    const NAME: &'static str;
    const LONGEST_NAME: Option<usize> = None;
    const TOOLS_CAN_TURN_REASONING_OFF: bool = false;

    fn names(tools: &[ToolSpec]) -> Names {
        Self::LONGEST_NAME.map_or_else(Names::verbatim, |longest| Names::of(tools, longest))
    }

    fn limit_field(_base_url: &str) -> LimitField {
        LimitField::MaxTokens
    }

    fn kept_from(_call: &Value) -> Option<Value> {
        None
    }

    fn give_back(_calls: &mut [Map<String, Value>], _kept: &[Option<Value>]) {}
}

pub struct Completions<D> {
    origin: Origin,
    limit: LimitField,
    reasoning_off_for_tools: AtomicBool,
    dialect: PhantomData<D>,
}

impl<D: Dialect> Provider for Completions<D> {
    const NAME: &'static str = D::NAME;
    const ROUTE: &'static str = "chat/completions";
    type Answer = Assembler<D>;

    fn configure(base_url: &str, model: &str, settings: &Settings) -> Result<Self, String> {
        let limit = match settings.get(LimitField::SETTING) {
            Some(chosen) => LimitField::named(chosen.trim())?,
            None => D::limit_field(base_url),
        };
        Ok(Completions {
            origin: Origin {
                driver: D::NAME,
                model: model.to_owned(),
            },
            limit,
            reasoning_off_for_tools: AtomicBool::new(false),
            dialect: PhantomData,
        })
    }

    fn request(&self, request: &CpuRequest) -> Result<Outgoing, CpuError> {
        let mut body = request_body::<D>(&self.origin, self.limit, request)?;
        let is_off = self.reasoning_off_for_tools.load(Ordering::Relaxed);
        if is_off && !request.tools.is_empty() {
            body["reasoning_effort"] = json!("none");
        }
        Ok(Outgoing::from(body))
    }

    fn adapts(&self, refused: &Refused, sent: &Value) -> bool {
        let is_about_reasoning = D::TOOLS_CAN_TURN_REASONING_OFF
            && refused.status == 400
            && refused.param().as_deref() == Some("reasoning_effort")
            && sent.get("tools").is_some()
            && sent.get("reasoning_effort").is_none();
        if is_about_reasoning {
            self.reasoning_off_for_tools.store(true, Ordering::Relaxed);
        }
        is_about_reasoning
    }

    fn answer(&self, request: &CpuRequest, redactor: &Redactor) -> Assembler<D> {
        Assembler::new(self.origin.clone(), redactor.clone()).naming(D::names(&request.tools))
    }
}
