use std::collections::BTreeMap;

use grusmi_abi::device::OpClass;
use grusmi_abi::{CacheKind, Confidentiality, CoreId, CoreSpec, Cost, DomainId, Dur, Feature, Ts};
use grusmi_core::{
    AUTO_REPLY, Budget, DEFAULT_CONTEXT_HIGH, DEFAULT_CONTEXT_TARGET, DEFAULT_MAX_PROCESSES,
    DEFAULT_MAX_WAITING, DomainSetup, Kernel, KernelConfig, LruPager, Params, Policies, Registry,
    RetrySettings, ToolInfo,
};
use grusmi_hal::{FakeProfile, Outage, Rng};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::generate::program;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub lo: u64,
    pub hi: u64,
}

impl Range {
    pub fn parse(text: &str) -> Result<Range, String> {
        let text = text.trim();
        let (lo, hi) = text.split_once("..").unwrap_or((text, text));
        let lo: u64 = lo
            .trim()
            .parse()
            .map_err(|_| format!("invalid range `{text}`"))?;
        let hi: u64 = hi
            .trim()
            .parse()
            .map_err(|_| format!("invalid range `{text}`"))?;
        if lo > hi {
            return Err(format!(
                "range `{text}` has its lower bound above its upper bound"
            ));
        }
        Ok(Range { lo, hi })
    }

    pub fn sample(&self, rng: &mut Rng) -> u64 {
        rng.range(self.lo, self.hi)
    }
}

impl<'de> Deserialize<'de> for Range {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Number(u64),
            Text(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Number(value) => Ok(Range {
                lo: value,
                hi: value,
            }),
            Raw::Text(text) => Range::parse(&text).map_err(serde::de::Error::custom),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(tag = "dist", rename_all = "snake_case", deny_unknown_fields)]
pub enum Distribution {
    Fixed { value: Dur },
    Uniform { min: Dur, max: Dur },
    Lognormal { median: Dur, p90: Dur },
}

impl Distribution {
    fn validate(&self) -> Result<(), String> {
        match *self {
            Distribution::Uniform { min, max } if min > max => {
                Err("has its min above its max".to_owned())
            }
            Distribution::Lognormal { median, p90 } if p90 < median => {
                Err("has its p90 below its median".to_owned())
            }
            _ => Ok(()),
        }
    }

    pub fn sample(&self, rng: &mut Rng) -> Dur {
        match *self {
            Distribution::Fixed { value } => value,
            Distribution::Uniform { min, max } => Dur(rng.range(min.0, max.0.max(min.0))),
            Distribution::Lognormal { median, p90 } => Dur(rng
                .lognormal(median.0 as f64, p90.0.max(median.0) as f64)
                .round() as u64),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArrivalProcess {
    Poisson,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Arrivals {
    pub process: ArrivalProcess,
    pub rate_per_hour: f64,
    #[serde(default)]
    pub max_jobs: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobMix {
    pub weight: f64,
    pub behavior: String,
    #[serde(default)]
    pub requires: Vec<Feature>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstructionConfig {
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub ask_human: Option<f64>,
    #[serde(default)]
    pub exit: Option<bool>,
    pub out: Range,
    #[serde(default)]
    pub repeat: Option<Range>,
    #[serde(default)]
    pub parallel: Option<u32>,
    #[serde(default)]
    pub implicit: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Behavior {
    pub instructions: Vec<InstructionConfig>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolConfig {
    pub duration: Distribution,
    pub result_tokens: Range,
    #[serde(default)]
    pub description: String,
    #[serde(default = "empty_schema")]
    pub parameters: Value,
}

fn empty_schema() -> Value {
    json!({ "type": "object", "properties": {} })
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorConfig {
    pub reply_delay: Distribution,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutageConfig {
    pub start: Dur,
    pub end: Dur,
}

fn default_features() -> Vec<Feature> {
    vec![Feature::new("completion"), Feature::new("tools")]
}

fn default_context_window() -> u64 {
    128_000
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoreConfig {
    pub id: CoreId,
    #[serde(default = "default_features")]
    pub features: Vec<Feature>,
    pub speed_tps: f64,
    pub concurrency: u32,
    #[serde(default = "default_context_window")]
    pub context_window: u64,
    pub cost: Cost,
    pub cache: CacheKind,
    #[serde(default)]
    pub failure_rate: f64,
    #[serde(default)]
    pub outages: Vec<OutageConfig>,
}

impl CoreConfig {
    fn validate(&self) -> Result<(), String> {
        let id = &self.id.0;
        if !(0.0..=1.0).contains(&self.failure_rate) {
            return Err(format!("core `{id}` failure_rate must be between 0 and 1"));
        }
        if self.outages.iter().any(|outage| outage.start >= outage.end) {
            return Err(format!(
                "core `{id}` has an outage that must start before it ends"
            ));
        }
        let mut windows = self.outages.clone();
        windows.sort_by_key(|outage| outage.start);
        if windows.windows(2).any(|pair| pair[0].end > pair[1].start) {
            return Err(format!("core `{id}` has outages that overlap"));
        }
        Ok(())
    }

    pub fn spec(&self) -> CoreSpec {
        CoreSpec {
            id: self.id.clone(),
            family: "fake".to_owned(),
            features: self.features.clone(),
            context_window: self.context_window,
            max_output_tokens: None,
            cost: self.cost,
            concurrency: self.concurrency,
            tokens_per_minute: None,
            speed_tps: self.speed_tps,
            cache: self.cache,
            size: grusmi_abi::CoreSize::Small,
            max_confidentiality: grusmi_abi::Confidentiality::Confidential,
        }
    }

    pub fn profile(&self) -> FakeProfile {
        FakeProfile {
            failure_rate: self.failure_rate,
            outages: self
                .outages
                .iter()
                .map(|outage| Outage {
                    start: Ts(outage.start.0),
                    end: Ts(outage.end.0),
                })
                .collect(),
            ..FakeProfile::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetConfig {
    pub soft_tokens: u64,
    pub hard_tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct PolicyConfig {
    pub kind: String,
    #[serde(flatten)]
    pub params: BTreeMap<String, String>,
}

fn fifo_policy() -> PolicyConfig {
    PolicyConfig {
        kind: "fifo".to_owned(),
        params: BTreeMap::new(),
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KernelSection {
    pub multiprogramming: usize,
    pub counts_blocked: bool,
    pub quantum_turns: u32,
    pub budget: BudgetConfig,
    pub swapper: PolicyConfig,
    #[serde(default = "fifo_policy")]
    pub admission: PolicyConfig,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainConfig {
    pub name: DomainId,
    pub cores: Vec<CoreId>,
    pub dispatch: String,
    pub placement: String,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workload {
    pub seed: u64,
    pub duration: Dur,
    pub arrivals: Arrivals,
    pub job_mix: Vec<JobMix>,
    pub behaviors: BTreeMap<String, Behavior>,
    #[serde(default)]
    pub tools: BTreeMap<String, ToolConfig>,
    pub operator: OperatorConfig,
    pub cores: Vec<CoreConfig>,
    pub kernel: KernelSection,
    #[serde(default, rename = "domain")]
    pub domains: Vec<DomainConfig>,
}

impl Workload {
    pub fn parse(text: &str) -> Result<Workload, String> {
        let workload: Workload = toml::from_str(text).map_err(|error| error.to_string())?;
        workload.validate()?;
        Ok(workload)
    }

    fn validate(&self) -> Result<(), String> {
        if self.duration == Dur::ZERO {
            return Err("duration must be positive".to_owned());
        }
        if !is_positive_finite(self.arrivals.rate_per_hour) {
            return Err("arrivals.rate_per_hour must be a positive finite number".to_owned());
        }
        if self.job_mix.is_empty() {
            return Err("job_mix needs at least one entry".to_owned());
        }
        for mix in &self.job_mix {
            if !is_positive_finite(mix.weight) {
                return Err(format!(
                    "job_mix weight for `{}` must be a positive finite number",
                    mix.behavior
                ));
            }
            if !self.behaviors.contains_key(&mix.behavior) {
                return Err(format!(
                    "job_mix references unknown behavior `{}`",
                    mix.behavior
                ));
            }
        }
        for (name, behavior) in &self.behaviors {
            for (index, instruction) in behavior.instructions.iter().enumerate() {
                let actions = [
                    instruction.tool.is_some(),
                    instruction.ask_human.is_some(),
                    instruction.exit.is_some(),
                ]
                .into_iter()
                .filter(|present| *present)
                .count();
                if actions != 1 {
                    return Err(format!(
                        "behavior `{name}` instruction {index} must have exactly one of tool, ask_human or exit"
                    ));
                }
                if let Some(tool) = &instruction.tool
                    && !self.tools.contains_key(tool)
                {
                    return Err(format!(
                        "behavior `{name}` instruction {index} uses unknown tool `{tool}`"
                    ));
                }
                if instruction
                    .ask_human
                    .is_some_and(|probability| !(0.0..=1.0).contains(&probability))
                {
                    return Err(format!(
                        "behavior `{name}` instruction {index} has a probability outside 0..1"
                    ));
                }
                if instruction.parallel == Some(0) {
                    return Err(format!(
                        "behavior `{name}` instruction {index} has parallel = 0"
                    ));
                }
            }
            program(behavior).map_err(|error| format!("behavior `{name}`: {error}"))?;
        }
        for (name, tool) in &self.tools {
            tool.duration
                .validate()
                .map_err(|error| format!("tool `{name}` duration {error}"))?;
        }
        self.operator
            .reply_delay
            .validate()
            .map_err(|error| format!("operator reply_delay {error}"))?;
        if self.cores.is_empty() {
            return Err("at least one core is required".to_owned());
        }
        for core in &self.cores {
            core.validate()?;
        }
        if self.kernel.quantum_turns == 0 {
            return Err("kernel.quantum_turns must be at least 1".to_owned());
        }
        Ok(())
    }
}

fn is_positive_finite(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

pub fn build_kernel(workload: &Workload, registry: &Registry) -> Result<Kernel, String> {
    let tools = workload
        .tools
        .iter()
        .map(|(name, tool)| ToolInfo {
            name: name.clone(),
            description: tool.description.clone(),
            parameters: tool.parameters.clone(),
            confidentiality: Confidentiality::Public,
            exports: false,
            effects: false,
            ceiling: Confidentiality::Confidential,
            class: OpClass::Observe,
            destinations: Vec::new(),
            lists_a_folder: false,
        })
        .collect();
    let config = KernelConfig {
        multiprogramming: workload.kernel.multiprogramming,
        max_waiting: DEFAULT_MAX_WAITING,
        max_processes: DEFAULT_MAX_PROCESSES,
        counts_blocked: workload.kernel.counts_blocked,
        budget: Budget {
            soft_tokens: workload.kernel.budget.soft_tokens,
            hard_tokens: workload.kernel.budget.hard_tokens,
        },
        retry: RetrySettings::default(),
        cores: workload.cores.iter().map(CoreConfig::spec).collect(),
        tools,
        classes: Vec::new(),
        users: Default::default(),
        stall_after: None,
        operator_timeout: None,
        operator_default: AUTO_REPLY.to_owned(),
        context_high: DEFAULT_CONTEXT_HIGH,
        context_target: DEFAULT_CONTEXT_TARGET,
    };
    let quantum = workload.kernel.quantum_turns.to_string();
    let domains = if workload.domains.is_empty() {
        let params = Params::from([("quantum".to_owned(), quantum)]);
        vec![DomainSetup {
            id: DomainId::new("default"),
            cores: workload.cores.iter().map(|core| core.id.clone()).collect(),
            dispatch: registry.dispatch("round_robin", &params)?,
            placement: registry.placement("cheapest", &params)?,
        }]
    } else {
        workload
            .domains
            .iter()
            .map(|domain| {
                let mut params = domain.params.clone();
                params
                    .entry("quantum".to_owned())
                    .or_insert_with(|| quantum.clone());
                Ok(DomainSetup {
                    id: domain.name.clone(),
                    cores: domain.cores.clone(),
                    dispatch: registry.dispatch(&domain.dispatch, &params)?,
                    placement: registry.placement(&domain.placement, &params)?,
                })
            })
            .collect::<Result<Vec<_>, String>>()?
    };
    let policies = Policies {
        admission: registry.admission(
            &workload.kernel.admission.kind,
            &workload.kernel.admission.params,
        )?,
        swapper: registry.swapper(
            &workload.kernel.swapper.kind,
            &workload.kernel.swapper.params,
        )?,
        domain_select: registry.domain_select("cheapest", &Params::new())?,
        domains,
        pager: Box::new(LruPager),
    };
    Kernel::new(config, policies)
}
