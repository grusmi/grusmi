use std::time::{Instant, SystemTime, UNIX_EPOCH};

use grusmi_abi::Ts;

pub fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

#[derive(Clone, Copy, Debug)]
pub struct Clock {
    origin: Instant,
    base: u64,
    last: u64,
}

impl Clock {
    pub fn start() -> Clock {
        Clock {
            origin: Instant::now(),
            base: 0,
            last: 0,
        }
    }

    pub fn resume(epoch_ms: u64, wall_ms: u64, last: Ts) -> Clock {
        Clock {
            origin: Instant::now(),
            base: wall_ms.saturating_sub(epoch_ms),
            last: last.0,
        }
    }

    pub fn now(&mut self) -> Ts {
        let elapsed = u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last = self.last.max(self.base.saturating_add(elapsed));
        Ts(self.last)
    }
}
