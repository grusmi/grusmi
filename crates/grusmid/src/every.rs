use std::fmt;

use jiff::civil::{Date, Time, Weekday};
use jiff::tz::{AmbiguousOffset, TimeZone};
use jiff::{SignedDuration, Timestamp};

const MINUTE: i64 = 60;
const HOUR: i64 = 60 * MINUTE;
const LONGEST_INTERVAL: i64 = 365 * 24 * HOUR;
const FORMS: &str =
    "15 minutes, 2 hours, hour :30, day 06:00, weekday 06:00, monday 06:00 or month 1 06:00";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit {
    Minute,
    Hour,
}

impl Unit {
    fn seconds(self) -> i64 {
        match self {
            Unit::Minute => MINUTE,
            Unit::Hour => HOUR,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Unit::Minute => "minute",
            Unit::Hour => "hour",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Days {
    All,
    Work,
    Week(Weekday),
    Month(i8),
}

impl Days {
    fn include(self, date: Date) -> bool {
        match self {
            Days::All => true,
            Days::Work => !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday),
            Days::Week(weekday) => date.weekday() == weekday,
            Days::Month(day) => date.day() == day,
        }
    }
}

impl fmt::Display for Days {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Days::All => formatter.write_str("day"),
            Days::Work => formatter.write_str("weekday"),
            Days::Week(weekday) => formatter.write_str(weekday_name(*weekday)),
            Days::Month(day) => write!(formatter, "month {day}"),
        }
    }
}

const WEEK: [Weekday; 7] = [
    Weekday::Monday,
    Weekday::Tuesday,
    Weekday::Wednesday,
    Weekday::Thursday,
    Weekday::Friday,
    Weekday::Saturday,
    Weekday::Sunday,
];

fn weekday_name(weekday: Weekday) -> &'static str {
    match weekday {
        Weekday::Monday => "monday",
        Weekday::Tuesday => "tuesday",
        Weekday::Wednesday => "wednesday",
        Weekday::Thursday => "thursday",
        Weekday::Friday => "friday",
        Weekday::Saturday => "saturday",
        Weekday::Sunday => "sunday",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    Interval { count: u32, unit: Unit },
    Hourly { minute: i8 },
    Daily { days: Days, time: Time },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Every(Rule);

impl Every {
    pub fn parse(text: &str) -> Result<Every, String> {
        let lowered = text.to_lowercase();
        let words: Vec<&str> = lowered.split_whitespace().collect();
        let every = read_rule(&words)
            .map(Every)
            .ok_or_else(|| format!("`{text}` does not say when to run; write one of: {FORMS}"))?;
        if every.interval().is_some_and(|step| step > LONGEST_INTERVAL) {
            return Err(format!(
                "`{text}` is longer than a year, the longest interval"
            ));
        }
        Ok(every)
    }

    pub fn interval(&self) -> Option<i64> {
        match self.0 {
            Rule::Interval { count, unit } => Some(i64::from(count) * unit.seconds()),
            Rule::Hourly { .. } | Rule::Daily { .. } => None,
        }
    }

    pub fn next(&self, after: Timestamp, zone: &TimeZone) -> Timestamp {
        match self.0 {
            Rule::Interval { count, unit } => later(after, i64::from(count) * unit.seconds()),
            Rule::Hourly { minute } => next_minute(minute, after, zone),
            Rule::Daily { days, time } => next_day(days, time, after, zone),
        }
    }

    pub fn following(&self, due: Timestamp, now: Timestamp, zone: &TimeZone) -> Timestamp {
        let Some(step) = self.interval() else {
            return self.next(due.max(now), zone);
        };
        let missed = now.duration_since(due).as_secs().max(0) / step;
        later(due, step.saturating_mul(missed + 1))
    }

    pub fn omits(&self) -> Option<String> {
        let Rule::Daily {
            days: Days::Month(day),
            ..
        } = self.0
        else {
            return None;
        };
        let omitted = match day {
            29 => "in February outside leap years",
            30 => "in February",
            31 => "in the months without a day 31",
            _ => return None,
        };
        Some(format!("it does not run {omitted}"))
    }
}

impl fmt::Display for Every {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Rule::Interval { count, unit } => {
                let plural = if count == 1 { "" } else { "s" };
                write!(formatter, "{count} {}{plural}", unit.word())
            }
            Rule::Hourly { minute } => write!(formatter, "hour :{minute:02}"),
            Rule::Daily { days, time } => {
                write!(formatter, "{days} {:02}:{:02}", time.hour(), time.minute())
            }
        }
    }
}

fn read_rule(words: &[&str]) -> Option<Rule> {
    match words {
        ["hour", minute] => Some(Rule::Hourly {
            minute: two_digits(minute.strip_prefix(':')?, 59)?,
        }),
        ["month", day, time] => Some(Rule::Daily {
            days: Days::Month(number(day).filter(|day| (1..=31).contains(day))?),
            time: read_time(time)?,
        }),
        [count, unit] if count.starts_with(|c: char| c.is_ascii_digit()) => Some(Rule::Interval {
            count: number(count).filter(|count| *count > 0)?,
            unit: read_unit(unit)?,
        }),
        [days, time] => Some(Rule::Daily {
            days: read_days(days)?,
            time: read_time(time)?,
        }),
        _ => None,
    }
}

fn number<T: std::str::FromStr>(text: &str) -> Option<T> {
    text.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| text.parse().ok())
        .flatten()
}

fn two_digits(text: &str, most: i8) -> Option<i8> {
    (text.len() == 2)
        .then(|| number(text))
        .flatten()
        .filter(|value| *value <= most)
}

fn read_unit(word: &str) -> Option<Unit> {
    match word {
        "minute" | "minutes" => Some(Unit::Minute),
        "hour" | "hours" => Some(Unit::Hour),
        _ => None,
    }
}

fn read_days(word: &str) -> Option<Days> {
    match word {
        "day" => Some(Days::All),
        "weekday" => Some(Days::Work),
        _ => WEEK
            .into_iter()
            .find(|weekday| weekday_name(*weekday) == word)
            .map(Days::Week),
    }
}

fn read_time(text: &str) -> Option<Time> {
    let (hour, minute) = text.split_once(':')?;
    Time::new(two_digits(hour, 23)?, two_digits(minute, 59)?, 0, 0).ok()
}

fn later(from: Timestamp, seconds: i64) -> Timestamp {
    from.checked_add(SignedDuration::from_secs(seconds))
        .unwrap_or(Timestamp::MAX)
}

fn next_change(after: Timestamp, zone: &TimeZone) -> Option<Timestamp> {
    zone.following(after)
        .next()
        .map(|change| change.timestamp())
}

fn next_minute(minute: i8, after: Timestamp, zone: &TimeZone) -> Timestamp {
    let mut from = after.as_second().saturating_add(1);
    loop {
        let Ok(start) = Timestamp::from_second(from) else {
            return Timestamp::MAX;
        };
        let local = from + i64::from(zone.to_offset(start).seconds());
        let wait = (i64::from(minute) * MINUTE - local).rem_euclid(HOUR);
        let found = later(start, wait);
        match next_change(start, zone) {
            Some(change) if change <= found => from = change.as_second(),
            _ if repeats_too_soon(found, zone) => from = found.as_second().saturating_add(1),
            _ => return found,
        }
    }
}

fn repeats_too_soon(found: Timestamp, zone: &TimeZone) -> bool {
    let first = zone
        .to_ambiguous_timestamp(zone.to_datetime(found))
        .earlier();
    first.is_ok_and(|first| (1..HOUR).contains(&found.duration_since(first).as_secs()))
}

fn next_day(days: Days, time: Time, after: Timestamp, zone: &TimeZone) -> Timestamp {
    let mut date = zone.to_datetime(after).date();
    loop {
        if days.include(date) {
            let found = first_valid(date, time, zone);
            if found > after {
                return found;
            }
        }
        match date.tomorrow() {
            Ok(tomorrow) => date = tomorrow,
            Err(_) => return Timestamp::MAX,
        }
    }
}

fn first_valid(date: Date, time: Time, zone: &TimeZone) -> Timestamp {
    let wanted = zone.to_ambiguous_timestamp(date.to_datetime(time));
    let is_missing = matches!(wanted.offset(), AmbiguousOffset::Gap { .. });
    let Ok(earlier) = wanted.earlier() else {
        return Timestamp::MAX;
    };
    if is_missing {
        next_change(earlier, zone).unwrap_or(earlier)
    } else {
        earlier
    }
}
