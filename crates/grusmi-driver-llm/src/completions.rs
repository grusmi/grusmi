use std::marker::PhantomData;

use grusmi_abi::{CpuError, CpuRequest};
use grusmi_driver::redact::Redactor;
use serde_json::{Map, Value};

use crate::assembler::Assembler;
use crate::echo::Origin;
use crate::wire::{LimitField, request_body};
use crate::{Outgoing, Provider, Settings};

pub trait Dialect: Send + Sync + 'static {
    const NAME: &'static str;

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
            dialect: PhantomData,
        })
    }

    fn request(&self, request: &CpuRequest) -> Result<Outgoing, CpuError> {
        request_body::<D>(&self.origin, self.limit, request).map(Outgoing::from)
    }

    fn answer(&self, _request: &CpuRequest, redactor: &Redactor) -> Assembler<D> {
        Assembler::new(self.origin.clone(), redactor.clone())
    }
}
