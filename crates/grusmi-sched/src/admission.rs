use grusmi_abi::JobId;
use grusmi_core::{Admission, AdmissionView};

pub struct FifoAdmission;

impl Admission for FifoAdmission {
    fn admit(&mut self, view: &AdmissionView) -> Vec<JobId> {
        let mut queue = view.queue.clone();
        queue.sort_by(|a, b| a.arrived.cmp(&b.arrived).then(a.job.cmp(&b.job)));
        queue
            .into_iter()
            .take(view.free_slots)
            .map(|queued| queued.job)
            .collect()
    }
}
