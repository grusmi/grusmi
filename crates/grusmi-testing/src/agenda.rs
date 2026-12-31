use std::collections::BTreeSet;

use grusmi_abi::{Dur, TimerId, Ts};

const TICK: Dur = Dur(1);

#[derive(Default)]
pub(crate) struct Agenda {
    now: Ts,
    timers: BTreeSet<(Ts, TimerId)>,
}

impl Agenda {
    pub(crate) fn tick(&mut self) -> Ts {
        self.now = self.now.plus(TICK);
        self.now
    }

    pub(crate) fn set(&mut self, timer: TimerId, at: Ts) {
        self.timers.insert((at, timer));
    }

    pub(crate) fn cancel(&mut self, timer: TimerId) {
        self.timers.retain(|(_, known)| *known != timer);
    }

    pub(crate) fn due(&mut self) -> Option<TimerId> {
        self.timers
            .first()
            .is_some_and(|(at, _)| *at <= self.now)
            .then(|| self.timers.pop_first())
            .flatten()
            .map(|(_, timer)| timer)
    }

    pub(crate) fn skip_to_next(&mut self) -> Option<TimerId> {
        let (at, timer) = self.timers.pop_first()?;
        self.now = self.now.max(at);
        Some(timer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Ts = Ts(3_600_000);

    #[test]
    fn a_timeout_needs_no_wall_time() {
        let mut agenda = Agenda::default();
        agenda.set(TimerId(1), HOUR);
        assert_eq!(agenda.due(), None);
        assert_eq!(agenda.skip_to_next(), Some(TimerId(1)));
        assert_eq!(agenda.tick(), HOUR.plus(TICK));
        assert_eq!(agenda.skip_to_next(), None);
    }

    #[test]
    fn a_due_timer_fires_before_the_clock_moves() {
        let mut agenda = Agenda::default();
        agenda.set(TimerId(2), Ts(1));
        agenda.set(TimerId(1), Ts(1));
        agenda.set(TimerId(0), Ts(2));
        agenda.tick();
        assert_eq!(agenda.due(), Some(TimerId(1)));
        assert_eq!(agenda.due(), Some(TimerId(2)));
        assert_eq!(agenda.due(), None);
    }

    #[test]
    fn a_cancelled_timer_never_fires() {
        let mut agenda = Agenda::default();
        agenda.set(TimerId(1), HOUR);
        agenda.cancel(TimerId(1));
        assert_eq!(agenda.skip_to_next(), None);
    }
}
