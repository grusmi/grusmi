use grusmi_abi::{BlockReason, Dur};
use grusmi_core::{BlockedView, Params, Swapper};

pub struct NeverSwap;

impl Swapper for NeverSwap {
    fn suspend_after(&mut self, _view: &BlockedView) -> Option<Dur> {
        None
    }
}

pub struct ThresholdSwap {
    pub after: Dur,
}

impl ThresholdSwap {
    pub fn from_params(params: &Params) -> Result<ThresholdSwap, String> {
        let raw = params
            .get("after")
            .ok_or_else(|| "threshold swapper needs `after`".to_owned())?;
        Ok(ThresholdSwap {
            after: Dur::parse(raw)?,
        })
    }
}

impl Swapper for ThresholdSwap {
    fn suspend_after(&mut self, view: &BlockedView) -> Option<Dur> {
        match view.reason {
            BlockReason::Tool => None,
            _ => Some(self.after),
        }
    }
}
