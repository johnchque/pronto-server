//! Lengths of time: how long an event lasts, how long a task takes.
//!
//! The API writes them as ISO 8601 durations (`PT45M`, `PT1H30M`, `P3D`,
//! `P1DT2H`), as iCalendar's `DURATION` and JSCalendar do: days and a time,
//! never months or years (their length varies). Markdown files use a short
//! form people write by hand (`45m`, `1h30m`, `3d`); both are read anywhere.

use std::fmt;
use std::str::FromStr;

const DAY: u32 = 24 * 60 * 60;

/// Days plus a time of day (`seconds` < one day). A day is a calendar day:
/// across a daylight saving change it can be 23 or 25 hours, as in
/// iCalendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, PartialOrd, Ord)]
pub struct Duration {
    pub days: u32,
    pub seconds: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a duration: {0:?} (use ISO 8601, e.g. PT45M, PT1H30M, P3D)")]
pub struct DurationParseError(pub String);

impl Duration {
    pub const ZERO: Duration = Duration { days: 0, seconds: 0 };

    pub fn days(days: u32) -> Self {
        Self { days, seconds: 0 }
    }

    pub fn minutes(minutes: u32) -> Self {
        Self::from_seconds(u64::from(minutes) * 60)
    }

    /// Whole days carried out of the seconds.
    fn from_seconds(seconds: u64) -> Self {
        let days = u32::try_from(seconds / u64::from(DAY)).unwrap_or(u32::MAX);
        Self { days, seconds: u32::try_from(seconds % u64::from(DAY)).unwrap_or(0) }
    }

    /// The length if every day had 24 hours (for limits and estimates).
    pub fn nominal_seconds(self) -> u64 {
        u64::from(self.days) * u64::from(DAY) + u64::from(self.seconds)
    }

    /// As a jiff span, to add to a civil date-time.
    pub fn span(self) -> jiff::Span {
        jiff::Span::new().days(i64::from(self.days)).seconds(i64::from(self.seconds))
    }

    /// The short form for files: `45m`, `1h30m`, `3d`, `1d2h`.
    pub fn human(self) -> String {
        let (h, m, s) = (self.seconds / 3600, self.seconds % 3600 / 60, self.seconds % 60);
        let mut out = String::new();
        for (n, unit) in [(self.days, "d"), (h, "h"), (m, "m"), (s, "s")] {
            if n > 0 {
                out.push_str(&format!("{n}{unit}"));
            }
        }
        if out.is_empty() { "0m".into() } else { out }
    }

    /// The short form (`45m`, `1h 30m`, `3d`, a plain number of minutes) or
    /// ISO 8601.
    pub fn parse_human(s: &str) -> Option<Self> {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
        if s.is_empty() {
            return None;
        }
        if s.starts_with('p') {
            return s.to_ascii_uppercase().parse().ok();
        }
        if s.bytes().all(|b| b.is_ascii_digit()) {
            return Some(Self::minutes(s.parse().ok()?));
        }
        let mut total: u64 = 0;
        let mut number = String::new();
        let mut last_unit = 0;
        for c in s.chars() {
            if c.is_ascii_digit() {
                number.push(c);
                continue;
            }
            let (rank, seconds) = match c {
                'w' => (1, 7 * u64::from(DAY)),
                'd' => (2, u64::from(DAY)),
                'h' => (3, 3600),
                'm' => (4, 60),
                's' => (5, 1),
                _ => return None,
            };
            if number.is_empty() || rank <= last_unit {
                return None;
            }
            total = total.checked_add(number.parse::<u64>().ok()?.checked_mul(seconds)?)?;
            number.clear();
            last_unit = rank;
        }
        number.is_empty().then(|| Self::from_seconds(total))
    }
}

/// ISO 8601: `PnW`, or `PnDTnHnMnS` with any part left out.
impl FromStr for Duration {
    type Err = DurationParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || DurationParseError(s.to_owned());
        let body = s.trim().strip_prefix('P').ok_or_else(err)?;
        if body.is_empty() || body.ends_with('T') {
            return Err(err());
        }
        let (date, time) = match body.split_once('T') {
            Some((d, t)) => (d, t),
            None => (body, ""),
        };
        let mut total: u64 = 0;
        for (part, units) in [
            (date, &[('W', 7 * u64::from(DAY)), ('D', u64::from(DAY))][..]),
            (time, &[('H', 3600), ('M', 60), ('S', 1)][..]),
        ] {
            let mut rest = part;
            let mut allowed = units.iter();
            while !rest.is_empty() {
                let end = rest.find(|c: char| !c.is_ascii_digit()).ok_or_else(err)?;
                if end == 0 {
                    return Err(err());
                }
                let n: u64 = rest[..end].parse().map_err(|_| err())?;
                let unit = rest[end..].chars().next().ok_or_else(err)?;
                // Units in order, each at most once.
                let seconds = allowed.find(|(u, _)| *u == unit).map(|(_, s)| *s).ok_or_else(err)?;
                total = n.checked_mul(seconds).and_then(|v| total.checked_add(v)).ok_or_else(err)?;
                rest = &rest[end + unit.len_utf8()..];
            }
        }
        Ok(Self::from_seconds(total))
    }
}

/// ISO 8601, shortest form: `P3D`, `PT1H30M`, `P1DT2H`, `PT0S`.
impl fmt::Display for Duration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if *self == Self::ZERO {
            return f.write_str("PT0S");
        }
        f.write_str("P")?;
        if self.days > 0 {
            write!(f, "{}D", self.days)?;
        }
        if self.seconds > 0 {
            f.write_str("T")?;
            let (h, m, s) = (self.seconds / 3600, self.seconds % 3600 / 60, self.seconds % 60);
            for (n, unit) in [(h, 'H'), (m, 'M'), (s, 'S')] {
                if n > 0 {
                    write!(f, "{n}{unit}")?;
                }
            }
        }
        Ok(())
    }
}

impl serde::Serialize for Duration {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for Duration {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

impl utoipa::PartialSchema for Duration {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        utoipa::openapi::schema::ObjectBuilder::new()
            .schema_type(utoipa::openapi::schema::Type::String)
            .format(Some(utoipa::openapi::schema::SchemaFormat::Custom("duration".into())))
            .description(Some(
                "An ISO 8601 duration in days and time (no months or years), as iCalendar's DURATION: \
                 `PT45M`, `PT1H30M`, `P1D`, `P1DT2H`, `P2W`.",
            ))
            .examples(["PT45M", "P1D"])
            .into()
    }
}

impl utoipa::ToSchema for Duration {
    fn name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("Duration")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(days: u32, seconds: u32) -> Duration {
        Duration { days, seconds }
    }

    #[test]
    fn reads_and_writes_iso_8601() {
        for (text, value, canonical) in [
            ("PT45M", d(0, 2700), "PT45M"),
            ("PT1H30M", d(0, 5400), "PT1H30M"),
            ("P3D", d(3, 0), "P3D"),
            ("P1DT2H", d(1, 7200), "P1DT2H"),
            ("P2W", d(14, 0), "P14D"),
            ("PT90M", d(0, 5400), "PT1H30M"),
            ("PT25H", d(1, 3600), "P1DT1H"),
            ("PT0S", Duration::ZERO, "PT0S"),
        ] {
            let parsed: Duration = text.parse().unwrap();
            assert_eq!(parsed, value, "{text}");
            assert_eq!(parsed.to_string(), canonical, "{text}");
        }
        for bad in ["", "P", "PT", "1H", "P1M", "P1Y", "PT1D", "P1H", "PT-1H", "PT1H1H", "PT1M1H", "P1DT"] {
            assert!(bad.parse::<Duration>().is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_and_writes_the_short_form() {
        for (text, value) in [
            ("45m", d(0, 2700)),
            ("2h", d(0, 7200)),
            ("1h30m", d(0, 5400)),
            ("1h 30m", d(0, 5400)),
            ("90", d(0, 5400)),
            ("3d", d(3, 0)),
            ("1d2h", d(1, 7200)),
            ("PT45M", d(0, 2700)),
            ("pt45m", d(0, 2700)),
        ] {
            assert_eq!(Duration::parse_human(text), Some(value), "{text}");
        }
        for bad in ["", "m", "1x", "1.5h", "-5m", "h30m", "1h30", "30m1h"] {
            assert_eq!(Duration::parse_human(bad), None, "{bad}");
        }
        assert_eq!(d(0, 2700).human(), "45m");
        assert_eq!(d(1, 5400).human(), "1d1h30m");
    }
}
