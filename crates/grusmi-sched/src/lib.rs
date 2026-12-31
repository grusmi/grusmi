mod admission;
pub mod conformance;
mod dispatch;
mod domain;
mod placement;
mod swapper;

use grusmi_core::{Params, Registry};

pub use admission::FifoAdmission;
pub use dispatch::{FifoDispatch, RoundRobin};
pub use domain::CheapestDomain;
pub use placement::CheapestPlacement;
pub use swapper::{NeverSwap, ThresholdSwap};

fn only(params: &Params, known: &[&str]) -> Result<(), String> {
    match params.keys().find(|key| !known.contains(&key.as_str())) {
        Some(key) => Err(format!("unknown parameter `{key}`")),
        None => Ok(()),
    }
}

pub fn default_registry() -> Registry {
    let mut registry = Registry::default();
    registry.register_admission("fifo", |params| {
        only(params, &[])?;
        Ok(Box::new(FifoAdmission))
    });
    registry.register_swapper("never", |params| {
        only(params, &[])?;
        Ok(Box::new(NeverSwap))
    });
    registry.register_swapper("threshold", |params| {
        only(params, &["after"])?;
        Ok(Box::new(ThresholdSwap::from_params(params)?))
    });
    registry.register_domain_select("cheapest", |_| Ok(Box::new(CheapestDomain)));
    registry.register_dispatch("fifo", |_| Ok(Box::new(FifoDispatch)));
    registry.register_dispatch("round_robin", |params| {
        Ok(Box::new(RoundRobin::from_params(params)?))
    });
    registry.register_placement("cheapest", |_| Ok(Box::new(CheapestPlacement)));
    registry
}
