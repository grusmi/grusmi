use std::time::Duration;

use grusmi_hal::BoxFuture;
use jiff::Timestamp;
use jiff::tz::TimeZone;

pub trait WallClock: Send + Sync {
    fn now(&self) -> Timestamp;
    fn zone(&self) -> Result<TimeZone, String>;
    fn wait(&self, at_most: Duration) -> BoxFuture<'static, ()>;
}

pub struct MachineClock;

impl WallClock for MachineClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }

    fn zone(&self) -> Result<TimeZone, String> {
        TimeZone::try_system().map_err(|error| error.to_string())
    }

    fn wait(&self, at_most: Duration) -> BoxFuture<'static, ()> {
        Box::pin(tokio::time::sleep(at_most))
    }
}
