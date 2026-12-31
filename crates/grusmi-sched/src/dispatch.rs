use grusmi_abi::Pid;
use grusmi_core::{Dispatch, DispatchView, Params};

fn longest_waiting(view: &DispatchView) -> Option<Pid> {
    let running = |job| view.running.get(&job).copied().unwrap_or(0);
    view.ready
        .iter()
        .min_by(|a, b| {
            running(a.job)
                .cmp(&running(b.job))
                .then(a.ready_since.cmp(&b.ready_since))
                .then(a.pid.cmp(&b.pid))
        })
        .map(|entry| entry.pid)
}

pub struct FifoDispatch;

impl Dispatch for FifoDispatch {
    fn pick(&mut self, view: &DispatchView) -> Option<Pid> {
        longest_waiting(view)
    }

    fn quantum_turns(&self) -> u32 {
        u32::MAX
    }
}

pub struct RoundRobin {
    pub quantum: u32,
}

impl RoundRobin {
    pub fn from_params(params: &Params) -> Result<RoundRobin, String> {
        let quantum = match params.get("quantum") {
            Some(raw) => raw
                .parse::<u32>()
                .map_err(|_| format!("invalid quantum `{raw}`"))?,
            None => 4,
        };
        if quantum == 0 {
            return Err("quantum must be at least 1".to_owned());
        }
        Ok(RoundRobin { quantum })
    }
}

impl Dispatch for RoundRobin {
    fn pick(&mut self, view: &DispatchView) -> Option<Pid> {
        longest_waiting(view)
    }

    fn quantum_turns(&self) -> u32 {
        self.quantum
    }
}
