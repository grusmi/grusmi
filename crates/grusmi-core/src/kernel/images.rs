use std::collections::BTreeMap;

use grusmi_abi::flows::thinking;
use grusmi_abi::{Confidentiality, Feature, JobSpec, Pid, Schema, VISION};

use super::Kernel;
use crate::images::lines_that_look;

pub(super) fn with_eyes(requires: &[Feature], looks: bool) -> Vec<Feature> {
    let mut requires = requires.to_vec();
    let vision = Feature::new(VISION);
    if looks && !requires.contains(&vision) {
        requires.push(vision);
    }
    requires
}

impl Kernel {
    pub(super) fn wants_an_image(&self, pid: Pid) -> bool {
        self.processes
            .get(&pid)
            .is_some_and(|pcb| pcb.act.is_some() && *pcb.contract.schema() == Schema::Image)
    }

    pub(super) fn unseen(&self, job_spec: &JobSpec) -> Option<String> {
        let lines = lines_that_look(&job_spec.executable.body);
        if lines.is_empty() {
            return None;
        }
        let least = job_spec.confidentiality.unwrap_or(Confidentiality::Public);
        let launched = self.as_launched(job_spec);
        let levels: BTreeMap<u32, Confidentiality> =
            thinking(&launched, &|op| Some(self.facts_of(&launched, op)));
        let requires = with_eyes(&job_spec.requires, true);
        let sees = |line: &u32| {
            let level = levels.get(line).copied().unwrap_or_default().join(least);
            self.cores
                .values()
                .any(|slot| slot.spec.supports(&requires) && slot.spec.max_confidentiality >= level)
        };
        let line = lines.iter().find(|line| !sees(line))?;
        Some(format!(
            "{} looks at an image and no core allowed here accepts images",
            job_spec.executable.label(*line)
        ))
    }
}
