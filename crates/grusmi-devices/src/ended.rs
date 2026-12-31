use std::collections::BTreeMap;

use grusmi_abi::JobId;

#[derive(Debug, Default)]
pub(crate) struct Ended {
    spans: BTreeMap<u64, u64>,
}

impl Ended {
    pub(crate) fn holds(&self, job: JobId) -> bool {
        let span = self.spans.range(..=job.0).next_back();
        span.is_some_and(|(_, last)| *last >= job.0)
    }

    pub(crate) fn add(&mut self, job: JobId) {
        if self.holds(job) {
            return;
        }
        let after = job.0.checked_add(1);
        let last = after
            .and_then(|after| self.spans.remove(&after))
            .unwrap_or(job.0);
        match self.spans.range_mut(..job.0).next_back() {
            Some((_, end)) if Some(*end) == job.0.checked_sub(1) => *end = last,
            _ => {
                self.spans.insert(job.0, last);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_that_ended_in_a_row_take_one_place() {
        let mut ended = Ended::default();
        let running = 500;
        for job in (0..1_000).rev().chain(2_000..3_000) {
            if job != running {
                ended.add(JobId(job));
                ended.add(JobId(job));
            }
        }
        assert_eq!(ended.spans.len(), 3);
        for (job, has_ended) in [
            (0, true),
            (499, true),
            (running, false),
            (501, true),
            (999, true),
            (1_000, false),
            (1_999, false),
            (2_000, true),
            (3_000, false),
        ] {
            assert_eq!(ended.holds(JobId(job)), has_ended, "{job}");
        }
        ended.add(JobId(running));
        assert_eq!(ended.spans, BTreeMap::from([(0, 999), (2_000, 2_999)]));
        ended.add(JobId(u64::MAX));
        assert!(ended.holds(JobId(u64::MAX)));
    }
}
