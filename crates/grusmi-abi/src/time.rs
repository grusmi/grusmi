use serde::{Deserialize, Deserializer, Serialize};

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Ts(pub u64);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct Dur(pub u64);

impl Ts {
    pub const ZERO: Ts = Ts(0);

    pub fn plus(self, duration: Dur) -> Ts {
        Ts(self.0.saturating_add(duration.0))
    }

    pub fn since(self, earlier: Ts) -> Dur {
        Dur(self.0.saturating_sub(earlier.0))
    }
}

impl Dur {
    pub const ZERO: Dur = Dur(0);

    pub const fn from_millis(millis: u64) -> Dur {
        Dur(millis)
    }

    pub const fn from_secs(secs: u64) -> Dur {
        Dur(secs.saturating_mul(1_000))
    }

    pub const fn from_mins(mins: u64) -> Dur {
        Dur(mins.saturating_mul(60_000))
    }

    pub const fn from_hours(hours: u64) -> Dur {
        Dur(hours.saturating_mul(3_600_000))
    }

    pub fn as_millis(self) -> u64 {
        self.0
    }

    pub fn as_secs_f64(self) -> f64 {
        self.0 as f64 / 1_000.0
    }

    pub fn parse(text: &str) -> Result<Dur, String> {
        let text = text.trim();
        let split = text
            .find(|c: char| !c.is_ascii_digit())
            .ok_or_else(|| format!("missing unit in duration `{text}`"))?;
        let (number, unit) = text.split_at(split);
        let value: u64 = number
            .parse()
            .map_err(|_| format!("invalid number in duration `{text}`"))?;
        let factor = match unit {
            "ms" => 1,
            "s" => 1_000,
            "m" => 60_000,
            "h" => 3_600_000,
            _ => return Err(format!("unknown unit `{unit}` in duration `{text}`")),
        };
        value
            .checked_mul(factor)
            .map(Dur)
            .ok_or_else(|| format!("duration `{text}` overflows"))
    }
}

impl<'de> Deserialize<'de> for Dur {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Millis(u64),
            Text(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Millis(millis) => Ok(Dur(millis)),
            Raw::Text(text) => Dur::parse(&text).map_err(serde::de::Error::custom),
        }
    }
}
