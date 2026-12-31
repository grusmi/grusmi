use grusmi_abi::CoreId;
use grusmi_core::{CoreCandidate, Placement, PlacementView};

pub struct CheapestPlacement;

fn warm(view: &PlacementView) -> Option<&CoreCandidate> {
    let last = view.last_core.as_ref()?;
    let ended = view.last_turn_end?;
    view.candidates.iter().find(|candidate| {
        &candidate.core == last
            && candidate
                .cache_ttl
                .is_some_and(|ttl| view.now < ended.plus(ttl))
    })
}

impl Placement for CheapestPlacement {
    fn place(&mut self, view: &PlacementView) -> Option<CoreId> {
        if let Some(candidate) = warm(view) {
            return Some(candidate.core.clone());
        }
        let preferred = view.prefer.size();
        let other_size =
            |candidate: &CoreCandidate| preferred.is_some_and(|size| candidate.size != size);
        view.candidates
            .iter()
            .min_by(|a, b| {
                other_size(a)
                    .cmp(&other_size(b))
                    .then_with(|| a.input_cost.total_cmp(&b.input_cost))
                    .then_with(|| a.core.cmp(&b.core))
            })
            .map(|candidate| candidate.core.clone())
    }
}
