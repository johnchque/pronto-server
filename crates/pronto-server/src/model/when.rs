//! Dates and times as they appear in frontmatter.

use std::fmt;
use std::str::FromStr;

use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use jiff::fmt::temporal::{Pieces, PiecesOffset};
use jiff::tz::Offset;

/// A point or day in time, in one of the three forms the vault allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// `2026-12-05`: a whole day (all-day events, date-only deadlines).
    Date(Date),
    /// `2026-12-05T09:00`: a wall-clock time wherever the user is ("floating").
    Local(DateTime),
    /// `2026-12-05T09:00:00+01:00` or `…Z`: an exact instant, with the offset
    /// it was written with (kept, so it's written back the same way).
    Absolute(Timestamp, Offset),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a date or datetime: {0:?}")]
pub struct WhenParseError(pub String);

impl FromStr for When {
    type Err = WhenParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        let err = || WhenParseError(s.to_owned());
        if let Ok(d) = Date::strptime("%Y-%m-%d", s) {
            return Ok(When::Date(d));
        }
        for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"] {
            if let Ok(dt) = DateTime::strptime(fmt, s) {
                return Ok(When::Local(dt));
            }
        }
        // With an offset (`Z`, `+01:00`): RFC 3339, also without seconds,
        // which people often omit by hand.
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
        let at = offset.to_timestamp(pieces.date().to_datetime(time)).map_err(|_| err())?;
        Ok(When::Absolute(at, offset))
    }
}

/// `.123`, `.123456` or `.123456789` (whichever is shortest without losing
/// digits); nothing for whole seconds.
fn fraction(nanos: i32) -> String {
    match nanos {
        0 => String::new(),
        n if n % 1_000_000 == 0 => format!(".{:03}", n / 1_000_000),
        n if n % 1_000 == 0 => format!(".{:06}", n / 1_000),
        n => format!(".{n:09}"),
    }
}

impl fmt::Display for When {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            When::Date(d) => write!(f, "{}", d.strftime("%Y-%m-%d")),
            When::Local(dt) if dt.second() == 0 && dt.subsec_nanosecond() == 0 => {
                write!(f, "{}", dt.strftime("%Y-%m-%dT%H:%M"))
            }
            When::Local(dt) => write!(f, "{}", dt.strftime("%Y-%m-%dT%H:%M:%S")),
            When::Absolute(at, offset) => {
                let local = offset.to_datetime(*at);
                write!(f, "{}{}", local.strftime("%Y-%m-%dT%H:%M:%S"), fraction(local.subsec_nanosecond()))?;
                let secs = offset.seconds();
                if secs == 0 {
                    f.write_str("Z")
                } else {
                    let (sign, secs) = if secs < 0 { ('-', -secs) } else { ('+', secs) };
                    write!(f, "{sign}{:02}:{:02}", secs / 3600, secs % 3600 / 60)
                }
            }
        }
    }
}

impl serde::Serialize for When {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for When {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// In the API spec, a `When` is a string in one of the three forms.
impl utoipa::PartialSchema for When {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        utoipa::openapi::schema::ObjectBuilder::new()
            .schema_type(utoipa::openapi::schema::Type::String)
            .description(Some(
                "A date (`2026-12-05`), a floating local time (`2026-12-05T09:00`) or an exact instant \
                 (`2026-12-05T09:00:00Z`, `2026-12-05T09:00:00+01:00`).",
            ))
            .examples(["2026-12-05", "2026-12-05T09:00", "2026-12-05T08:00:00Z"])
            .into()
    }
}

impl utoipa::ToSchema for When {
    fn name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("When")
    }
}

impl When {
    /// The current instant, as written in `created` / `completed`.
    pub fn now() -> Self {
        let now = Timestamp::from_second(Timestamp::now().as_second()).expect("now is a valid time");
        When::Absolute(now, Offset::UTC)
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
    fn parses_all_forms() {
        roundtrip("2026-12-05", "2026-12-05");
        roundtrip("2026-12-05T09:00", "2026-12-05T09:00");
        roundtrip("2026-12-05T09:00:00", "2026-12-05T09:00");
        roundtrip("2026-12-05 09:30", "2026-12-05T09:30");
        roundtrip("2026-12-05T09:00:15", "2026-12-05T09:00:15");
        roundtrip("2026-12-02T22:40:00Z", "2026-12-02T22:40:00Z");
        roundtrip("2026-12-02T22:40Z", "2026-12-02T22:40:00Z");
        roundtrip("2026-12-02T22:40:00+01:00", "2026-12-02T22:40:00+01:00");
        roundtrip("2026-12-02T22:40+01:00", "2026-12-02T22:40:00+01:00");
        roundtrip("2026-12-02T22:40:00-05:30", "2026-12-02T22:40:00-05:30");
        roundtrip("2026-12-02T22:40:00.5Z", "2026-12-02T22:40:00.500Z");
        roundtrip("2026-12-02T22:40:00.123456Z", "2026-12-02T22:40:00.123456Z");
    }

    #[test]
    fn instants_compare_by_moment_and_keep_their_offset() {
        let berlin: When = "2026-12-02T23:40:00+01:00".parse().unwrap();
        let utc: When = "2026-12-02T22:40:00Z".parse().unwrap();
        let (When::Absolute(a, _), When::Absolute(b, _)) = (berlin, utc) else { panic!() };
        assert_eq!(a, b, "the same moment");
        assert_eq!(berlin.to_string(), "2026-12-02T23:40:00+01:00", "written as it came");
    }

    #[test]
    fn now_is_whole_seconds_in_utc() {
        let s = When::now().to_string();
        assert!(s.ends_with('Z') && !s.contains('.'), "{s}");
    }

    #[test]
    fn rejects_garbage() {
        assert!("tomorrow".parse::<When>().is_err());
        assert!("2026-13-01".parse::<When>().is_err());
        assert!("2026-12-05T09:00[Europe/Berlin]".parse::<When>().is_err());
        assert!("2026-12-05T09:00:00Z trailing".parse::<When>().is_err());
    }
}
