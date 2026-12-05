//! Task durations, written for people: `45m`, `2h`, `1h30m`.
//!
//! Stored in memory as whole minutes. Reading also accepts a plain number
//! (minutes) and spaces (`1h 30m`), so hand-written files work; writing
//! always uses the short form.

/// The longest duration Pronto accepts: one week.
pub const MAX_MINUTES: u32 = 7 * 24 * 60;

/// Parse `45m`, `2h`, `1h30m`, `1h 30m` or `45` (minutes). `None` for
/// anything else, zero, or more than [`MAX_MINUTES`].
pub fn parse(s: &str) -> Option<u32> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    let minutes = if s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse::<u32>().ok()?
    } else {
        let (hours, rest) = match s.split_once('h') {
            Some((h, rest)) => (h.parse::<u32>().ok()?, rest),
            None => (0, s.as_str()),
        };
        let mins = match rest {
            "" => 0,
            m => m.strip_suffix('m')?.parse::<u32>().ok()?,
        };
        hours.checked_mul(60)?.checked_add(mins)?
    };
    (1..=MAX_MINUTES).contains(&minutes).then_some(minutes)
}

/// `45` → `45m`, `120` → `2h`, `90` → `1h30m`.
pub fn format(minutes: u32) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h{m}m"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_forms_people_write() {
        for (text, minutes) in
            [("45m", 45), ("2h", 120), ("1h30m", 90), ("1h 30m", 90), ("1H30M", 90), ("90", 90), ("90m", 90)]
        {
            assert_eq!(parse(text), Some(minutes), "{text}");
        }
    }

    #[test]
    fn rejects_garbage_zero_and_too_long() {
        for bad in ["", "m", "h", "1x", "30s", "1.5h", "-5m", "0", "0m", "h30m", "1h30", "169h", "99999999999"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
        assert_eq!(parse("168h"), Some(MAX_MINUTES));
    }

    #[test]
    fn formats_short_and_roundtrips() {
        assert_eq!(format(45), "45m");
        assert_eq!(format(120), "2h");
        assert_eq!(format(90), "1h30m");
        for m in [1, 15, 59, 60, 61, 600, MAX_MINUTES] {
            assert_eq!(parse(&format(m)), Some(m));
        }
    }
}
