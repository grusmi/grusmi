use std::collections::BTreeMap;

pub use grusmi_abi::Budget;
use grusmi_abi::destinations::reaches_a_host;
use grusmi_abi::device::OpClass;
use grusmi_abi::flows::OpFacts;
use grusmi_abi::{ClassSpec, Confidentiality, CoreId, CoreSpec, DomainId, Dur, Grant};
use serde_json::Value;

use crate::policy::{Admission, Dispatch, DomainSelect, Pager, Placement, Swapper};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetrySettings {
    pub base: Dur,
    pub cap: Dur,
    pub max_retries: u32,
}

impl Default for RetrySettings {
    fn default() -> Self {
        RetrySettings {
            base: Dur::from_secs(1),
            cap: Dur::from_secs(60),
            max_retries: 5,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub confidentiality: Confidentiality,
    pub exports: bool,
    pub effects: bool,
    pub ceiling: Confidentiality,
    pub class: OpClass,
    pub destinations: Vec<String>,
    pub lists_a_folder: bool,
}

impl ToolInfo {
    pub fn leaks(&self, label: Confidentiality) -> bool {
        (self.effects || self.facts().writes()) && label > self.ceiling
    }

    pub fn reaches_a_host(&self) -> bool {
        reaches_a_host(&self.destinations)
    }

    pub fn facts(&self) -> OpFacts {
        OpFacts {
            class: self.class,
            exports: self.exports,
            confidentiality: self.confidentiality,
            destinations: self.destinations.clone(),
            ceiling: self.ceiling,
        }
    }
}

pub const DEFAULT_MAX_PROCESSES: u32 = 8;

pub const AUTO_REPLY: &str = "No human is available. Decide on your own and continue.";

#[derive(Clone, Debug, PartialEq)]
pub struct KernelConfig {
    pub multiprogramming: usize,
    pub max_waiting: usize,
    pub max_processes: u32,
    pub counts_blocked: bool,
    pub budget: Budget,
    pub retry: RetrySettings,
    pub cores: Vec<CoreSpec>,
    pub tools: Vec<ToolInfo>,
    pub classes: Vec<ClassSpec>,
    pub users: BTreeMap<String, Vec<Grant>>,
    pub stall_after: Option<u32>,
    pub operator_timeout: Option<Dur>,
    pub operator_default: String,
    pub context_high: f64,
    pub context_target: f64,
}

pub const DEFAULT_MAX_WAITING: usize = 16;

pub const DEFAULT_CONTEXT_HIGH: f64 = 0.75;

pub const DEFAULT_CONTEXT_TARGET: f64 = 0.5;

pub struct DomainSetup {
    pub id: DomainId,
    pub cores: Vec<CoreId>,
    pub dispatch: Box<dyn Dispatch>,
    pub placement: Box<dyn Placement>,
}

pub struct Policies {
    pub admission: Box<dyn Admission>,
    pub swapper: Box<dyn Swapper>,
    pub domain_select: Box<dyn DomainSelect>,
    pub domains: Vec<DomainSetup>,
    pub pager: Box<dyn Pager>,
}
