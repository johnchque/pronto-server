//! Dates and local times (ISO 8601), the way calendars keep them.
//!
//! A [`When`] is a date (`2026-12-05`, all day) or a local date and time
//! (`2026-12-05T09:00:00`), never with an offset. Which zone it's in is the
//! item's `time_zone` (an IANA name); without one it's *floating*: the same
//! wall-clock time wherever you are. This is iCalendar's `DTSTART` with
//! `TZID` and JSCalendar's `start` with `timeZone`; offsets are left out
//! because a fixed offset is wrong half the year in most of Europe
//! (RFC 9557 discourages them).
//!
//! Exact instants (`created_at`, `completed_at`) are `jiff::Timestamp`s,
//! always written in UTC. On writes, a [`TimeInput`] also accepts an
//! instant (`…Z`, `…+01:00`), which becomes local time in the item's zone.

use std::fmt;
use std::str::FromStr;

use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use jiff::fmt::temporal::{Pieces, PiecesOffset};
use jiff::tz::{Offset, TimeZone};

/// A day, or a local date and time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum When {
    /// `2026-12-05`: the whole day.
    Date(Date),
    /// `2026-12-05T09:00:00`: a local time, in the item's `time_zone` (or
    /// floating without one).
    Local(DateTime),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a date or local date-time: {0:?}")]
pub struct WhenParseError(pub String);

impl FromStr for When {
    type Err = WhenParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        if let Ok(d) = Date::strptime("%Y-%m-%d", s) {
            return Ok(When::Date(d));
        }
        for fmt in
            ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"]
        {
            if let Ok(dt) = DateTime::strptime(fmt, s) {
                return Ok(When::Local(dt));
            }
        }
        Err(WhenParseError(s.to_owned()))
    }
}

/// `2026-12-05`, or `2026-12-05T09:00:00` (always with seconds, as
/// JSCalendar's `LocalDateTime`; a fraction only when there is one).
impl fmt::Display for When {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            When::Date(d) => write!(f, "{}", d.strftime("%Y-%m-%d")),
            When::Local(dt) => {
                write!(f, "{}", dt.strftime("%Y-%m-%dT%H:%M:%S"))?;
                match dt.subsec_nanosecond() {
                    0 => Ok(()),
                    n if n % 1_000_000 == 0 => write!(f, ".{:03}", n / 1_000_000),
                    n if n % 1_000 == 0 => write!(f, ".{:06}", n / 1_000),
                    n => write!(f, ".{n:09}"),
                }
            }
        }
    }
}

impl When {
    /// The day it's on.
    pub fn date(self) -> Date {
        match self {
            When::Date(d) => d,
            When::Local(dt) => dt.date(),
        }
    }

    /// As a date-time (a date at midnight).
    pub fn civil(self) -> DateTime {
        match self {
            When::Date(d) => d.to_datetime(jiff::civil::Time::midnight()),
            When::Local(dt) => dt,
        }
    }

    /// The instant it stands for in `tz` (a date: its start). For a floating
    /// time, pass the viewer's zone. Times skipped by daylight saving move
    /// forward, repeated ones take the first, like calendars do.
    pub fn instant(self, tz: &TimeZone) -> Option<Timestamp> {
        tz.to_ambiguous_timestamp(self.civil()).compatible().ok()
    }
}

impl serde::Serialize for When {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for When {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

impl utoipa::PartialSchema for When {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        utoipa::openapi::schema::ObjectBuilder::new()
            .schema_type(utoipa::openapi::schema::Type::String)
            .description(Some(
                "ISO 8601: a date (`2026-12-05`, all day) or a local date-time without offset \
                 (`2026-12-05T09:00:00`), in the item's `time_zone` (floating without one).",
            ))
            .examples(["2026-12-05", "2026-12-05T09:00:00"])
            .into()
    }
}

impl utoipa::ToSchema for When {
    fn name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("When")
    }
}

/// A date or time as a client may send it: a [`When`], or an exact instant
/// (RFC 3339: `2026-12-05T08:00:00Z`, `…+01:00`), which the server turns into
/// local time in the item's zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeInput {
    Civil(When),
    Instant(Timestamp),
}

impl FromStr for TimeInput {
    type Err = WhenParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if let Ok(w) = s.parse() {
            return Ok(TimeInput::Civil(w));
        }
        let s = s.trim();
        let err = || WhenParseError(s.to_owned());
        // RFC 3339, also without seconds, which people often omit by hand.
        let pieces = Pieces::parse(s).map_err(|_| err())?;
        let (Some(time), Some(offset)) = (pieces.time(), pieces.offset()) else { return Err(err()) };
        if pieces.time_zone_annotation().is_some() {
            return Err(err());
        }
        let offset = match offset {
            PiecesOffset::Zulu => Offset::UTC,
            PiecesOffset::Numeric(n) => n.offset(),
            // Future kinds of offset (the enum is non-exhaustive).
            _ => return Err(err()),
        };
        offset.to_timestamp(pieces.date().to_datetime(time)).map(TimeInput::Instant).map_err(|_| err())
    }
}

impl TimeInput {
    /// As local time in `tz`.
    pub fn resolve(self, tz: &TimeZone) -> When {
        match self {
            TimeInput::Civil(w) => w,
            TimeInput::Instant(at) => When::Local(tz.to_datetime(at)),
        }
    }

    /// An instant, or a local value read in UTC (for `created_at` and the
    /// like in hand-written files).
    pub fn to_instant(self) -> Option<Timestamp> {
        match self {
            TimeInput::Instant(at) => Some(at),
            TimeInput::Civil(w) => w.instant(&TimeZone::UTC),
        }
    }
}

/// A date or local time as itself; an instant in RFC 3339 (UTC).
impl fmt::Display for TimeInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TimeInput::Civil(w) => w.fmt(f),
            TimeInput::Instant(at) => at.fmt(f),
        }
    }
}

impl<'de> serde::Deserialize<'de> for TimeInput {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

impl utoipa::PartialSchema for TimeInput {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        utoipa::openapi::schema::ObjectBuilder::new()
            .schema_type(utoipa::openapi::schema::Type::String)
            .description(Some(
                "A date (`2026-12-05`) or local date-time (`2026-12-05T09:00:00`) in the item's `time_zone`; \
                 or an RFC 3339 instant (`2026-12-05T08:00:00Z`), stored as local time in that zone.",
            ))
            .examples(["2026-12-05", "2026-12-05T09:00:00"])
            .into()
    }
}

impl utoipa::ToSchema for TimeInput {
    fn name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("TimeInput")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn roundtrip(input: &str, expected_output: &str) {
        let w: When = input.parse().unwrap();
        assert_eq!(w.to_string(), expected_output);
        assert_eq!(expected_output.parse::<When>().unwrap(), w);
    }

    #[test]
    fn reads_dates_and_local_times() {
        roundtrip("2026-12-05", "2026-12-05");
        roundtrip("2026-12-05T09:00", "2026-12-05T09:00:00");
        roundtrip("2026-12-05T09:00:00", "2026-12-05T09:00:00");
        roundtrip("2026-12-05 09:30", "2026-12-05T09:30:00");
        roundtrip("2026-12-05T09:00:15.5", "2026-12-05T09:00:15.500");
    }

    #[test]
    fn offsets_are_only_input() {
        assert!("2026-12-02T22:40:00Z".parse::<When>().is_err());
        let berlin = TimeZone::get("Europe/Berlin").unwrap();
        for (input, local) in [
            ("2026-12-02T22:40:00Z", "2026-12-02T23:40:00"),
            ("2026-12-02T22:40Z", "2026-12-02T23:40:00"),
            ("2026-12-02T23:40:00+01:00", "2026-12-02T23:40:00"),
            ("2026-07-02T09:00:00+02:00", "2026-07-02T09:00:00"),
            ("2026-12-05", "2026-12-05"),
        ] {
            let input: TimeInput = input.parse().unwrap();
            assert_eq!(input.resolve(&berlin).to_string(), local);
        }
    }

    #[test]
    fn local_times_become_instants_in_a_zone() {
        let berlin = TimeZone::get("Europe/Berlin").unwrap();
        let w: When = "2026-12-05T09:00".parse().unwrap();
        assert_eq!(w.instant(&berlin).unwrap().to_string(), "2026-12-05T08:00:00Z");
    }

    #[test]
    fn rejects_garbage() {
        for bad in ["tomorrow", "2026-13-01", "2026-12-05T09:00[Europe/Berlin]", "2026-12-05T09:00:00Z trailing"] {
            assert!(bad.parse::<TimeInput>().is_err(), "{bad}");
        }
    }
}
