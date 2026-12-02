//! Dates and times as they appear in frontmatter.

use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, SecondsFormat, Timelike};

/// A point or day in time, in one of the three forms the vault allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// `2026-12-05`: a whole day (all-day events, date-only deadlines).
    Date(NaiveDate),
    /// `2026-12-05T09:00`: a wall-clock time wherever the user is ("floating").
    Local(NaiveDateTime),
    /// `2026-12-05T09:00:00+01:00` or `…Z`: an exact instant.
    Absolute(DateTime<FixedOffset>),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a date or datetime: {0:?}")]
pub struct WhenParseError(pub String);

impl FromStr for When {
    type Err = WhenParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
            return Ok(When::Date(d));
        }
        if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
            return Ok(When::Absolute(dt));
        }
        // RFC 3339 requires seconds; people writing by hand often omit them.
        if let Ok(dt) = DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M%:z") {
            return Ok(When::Absolute(dt));
        }
        if let Some(utc) = s.strip_suffix('Z')
            && let Ok(dt) = NaiveDateTime::parse_from_str(utc, "%Y-%m-%dT%H:%M")
        {
            return Ok(When::Absolute(dt.and_utc().fixed_offset()));
        }
        for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"] {
            if let Ok(dt) = NaiveDateTime::parse_from_str(s, fmt) {
                return Ok(When::Local(dt));
            }
        }
        Err(WhenParseError(s.to_owned()))
    }
}

impl fmt::Display for When {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            When::Date(d) => write!(f, "{}", d.format("%Y-%m-%d")),
            When::Local(dt) if dt.second() == 0 && dt.nanosecond() == 0 => {
                write!(f, "{}", dt.format("%Y-%m-%dT%H:%M"))
            }
            When::Local(dt) => write!(f, "{}", dt.format("%Y-%m-%dT%H:%M:%S")),
            When::Absolute(dt) => f.write_str(&dt.to_rfc3339_opts(SecondsFormat::AutoSi, true)),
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
#[cfg(feature = "openapi")]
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

#[cfg(feature = "openapi")]
impl utoipa::ToSchema for When {
    fn name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("When")
    }
}

impl When {
    /// The current instant, as written in `created` / `completed`.
    pub fn now() -> Self {
        let now = chrono::Utc::now().with_nanosecond(0).expect("0 is a valid nanosecond");
        When::Absolute(now.fixed_offset())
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
    }

    #[test]
    fn rejects_garbage() {
        assert!("tomorrow".parse::<When>().is_err());
        assert!("2026-13-01".parse::<When>().is_err());
    }
}
