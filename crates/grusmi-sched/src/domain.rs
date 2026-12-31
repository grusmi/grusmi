use grusmi_abi::DomainId;
use grusmi_core::{DomainSelect, DomainView};

pub struct CheapestDomain;

impl DomainSelect for CheapestDomain {
    fn select(&mut self, view: &DomainView) -> Option<DomainId> {
        view.candidates
            .iter()
            .min_by(|a, b| {
                a.cheapest_input_cost
                    .total_cmp(&b.cheapest_input_cost)
                    .then_with(|| a.domain.cmp(&b.domain))
            })
            .map(|candidate| candidate.domain.clone())
    }
}
