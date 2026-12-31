use grusmi_abi::ReclaimCause;

use crate::memory::PageKind;
use crate::policy::{PageView, Pager, PagerView};

pub struct LruPager;

impl Pager for LruPager {
    fn evict(&mut self, view: &PagerView) -> Vec<String> {
        match view.cause {
            ReclaimCause::Phase if view.small_only => Vec::new(),
            ReclaimCause::Phase => view
                .pages
                .iter()
                .filter(|page| {
                    page.evictable() && page.previous_phase && page.kind == PageKind::Result
                })
                .map(|page| page.address.clone())
                .collect(),
            ReclaimCause::Pressure => under_target(view),
        }
    }
}

fn under_target(view: &PagerView) -> Vec<String> {
    let mut candidates: Vec<(usize, &PageView)> = view
        .pages
        .iter()
        .enumerate()
        .filter(|(_, page)| page.evictable())
        .collect();
    candidates
        .sort_by_key(|(index, page)| (page.kind == PageKind::Message, page.last_used, *index));
    let mut total = view.total;
    let mut evicted = Vec::new();
    for (_, page) in candidates {
        if total <= view.target {
            break;
        }
        total -= page.tokens - page.stub_tokens;
        evicted.push(page.address.clone());
    }
    evicted
}
