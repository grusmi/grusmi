use std::collections::VecDeque;
use std::time::Duration;

use tokio::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Now,
    After(Duration),
    Exhausted { until: Instant },
}

#[derive(Clone, Debug)]
pub struct Window {
    limit: usize,
    span: Duration,
    base: Duration,
    cap: Duration,
    starts: VecDeque<Instant>,
}

impl Default for Window {
    fn default() -> Window {
        Window::new(
            5,
            Duration::from_secs(10 * 60),
            Duration::from_millis(500),
            Duration::from_secs(30),
        )
    }
}

impl Window {
    pub fn new(limit: usize, span: Duration, base: Duration, cap: Duration) -> Window {
        Window {
            limit,
            span,
            base,
            cap,
            starts: VecDeque::new(),
        }
    }

    pub fn exhausted(&self, now: Instant) -> Option<Instant> {
        if self.limit == 0 {
            return Some(now + self.span);
        }
        let mut recent = self
            .starts
            .iter()
            .filter(|start| now.duration_since(**start) < self.span);
        let surplus = recent.clone().count().checked_sub(self.limit)?;
        recent.nth(surplus).map(|start| *start + self.span)
    }

    pub fn next(&mut self, now: Instant) -> Next {
        self.starts
            .retain(|start| now.duration_since(*start) < self.span);
        if let Some(until) = self.exhausted(now) {
            return Next::Exhausted { until };
        }
        if let Some(last) = self.starts.back() {
            let doublings = u32::try_from(self.starts.len() - 1).unwrap_or(u32::MAX);
            let factor = 2u32.checked_pow(doublings).unwrap_or(u32::MAX);
            let due = *last + self.base.saturating_mul(factor).min(self.cap);
            if due > now {
                return Next::After(due - now);
            }
        }
        self.starts.push_back(now);
        Next::Now
    }
}
