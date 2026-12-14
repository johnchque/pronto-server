//! Recurrence rules: the part of iCalendar's `RRULE` (RFC 5545, 3.3.10) that
//! Pronto uses, on jiff.
//!
//! Supported: `FREQ` (DAILY, WEEKLY, MONTHLY, YEARLY), `INTERVAL`, `COUNT`,
//! `UNTIL`, `BYDAY` (with ordinals like `2MO`, `-1FR` in monthly and yearly
//! rules), `BYMONTHDAY` (also negative: `-1` is the last day), `BYMONTH` and
//! `WKST`. Anything else is rejected, so a rule Pronto accepts means the same
//! in every calendar.
//!
//! Occurrences are computed in local ("civil") time: the caller decides the
//! frame (a date, a floating time, or a time in a time zone) and converts
//! back. As in RFC 5545, the start always counts as the first occurrence.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use jiff::civil::{Date, DateTime, Time, Weekday};
use jiff::{Timestamp, ToSpan};

/// Stops runaway rules that can never match (e.g. the 30th of February):
/// at most this many periods (days, weeks, months or years) are looked at.
const MAX_PERIODS: i64 = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

/// The end of a rule, as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Until {
    /// `UNTIL=20261231`: up to and including that day.
    Date(Date),
    /// `UNTIL=20261231T090000`: a floating time.
    Local(DateTime),
    /// `UNTIL=20261231T080000Z`: an instant.
    Utc(Timestamp),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub freq: Freq,
    pub interval: i32,
    pub count: Option<u32>,
    pub until: Option<Until>,
    /// Weekdays, with an optional ordinal within the month or year (`2MO`).
    pub by_day: Vec<(Option<i8>, Weekday)>,
    pub by_month_day: Vec<i8>,
    pub by_month: Vec<i8>,
    /// Which of each period's matching days to keep, by position (`-1`: the
    /// last), e.g. the last weekday of the month:
    /// `FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1`.
    pub by_set_pos: Vec<i16>,
    pub week_start: Weekday,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct RuleError(pub String);

fn err<T>(message: impl Into<String>) -> Result<T, RuleError> {
    Err(RuleError(message.into()))
}

const DAYS: [(&str, Weekday); 7] = [
    ("MO", Weekday::Monday),
    ("TU", Weekday::Tuesday),
    ("WE", Weekday::Wednesday),
    ("TH", Weekday::Thursday),
    ("FR", Weekday::Friday),
    ("SA", Weekday::Saturday),
    ("SU", Weekday::Sunday),
];

fn weekday(code: &str) -> Result<Weekday, RuleError> {
    DAYS.iter().find(|(c, _)| *c == code).map(|(_, w)| *w).ok_or_else(|| RuleError(format!("unknown weekday {code:?}")))
}

fn code(day: Weekday) -> &'static str {
    DAYS.iter().find(|(_, w)| *w == day).map(|(c, _)| *c).expect("every weekday has a code")
}

fn number<T: FromStr>(key: &str, value: &str) -> Result<T, RuleError> {
    value.parse().map_err(|_| RuleError(format!("{key}: {value:?} isn't a valid number")))
}

/// `20261231`, `20261231T090000`, `20261231T080000Z` (RFC 5545's basic
/// format), or the same in extended format (`2026-12-31`, `2026-12-31T09:00:00Z`).
fn parse_until(value: &str) -> Result<Until, RuleError> {
    let bad = || RuleError(format!("UNTIL: {value:?} isn't a date or time"));
    let compact: String = value.chars().filter(|c| *c != '-' && *c != ':').collect();
    let (body, utc) = match compact.strip_suffix('Z') {
        Some(body) => (body, true),
        None => (compact.as_str(), false),
    };
    match body.len() {
        8 if !utc => Date::strptime("%Y%m%d", body).map(Until::Date).map_err(|_| bad()),
        15 => {
            let dt = DateTime::strptime("%Y%m%dT%H%M%S", body).map_err(|_| bad())?;
            if utc {
                jiff::tz::Offset::UTC.to_timestamp(dt).map(Until::Utc).map_err(|_| bad())
            } else {
                Ok(Until::Local(dt))
            }
        }
        _ => Err(bad()),
    }
}

impl FromStr for Rule {
    type Err = RuleError;

    fn from_str(s: &str) -> Result<Self, RuleError> {
        let s = s.trim();
        let s = s.strip_prefix("RRULE:").or_else(|| s.strip_prefix("rrule:")).unwrap_or(s);
        let mut freq = None;
        let mut rule = Rule {
            freq: Freq::Daily,
            interval: 1,
            count: None,
            until: None,
            by_day: Vec::new(),
            by_month_day: Vec::new(),
            by_month: Vec::new(),
            by_set_pos: Vec::new(),
            week_start: Weekday::Monday,
        };
        let mut seen = BTreeSet::new();
        for part in s.split(';').map(str::trim).filter(|p| !p.is_empty()) {
            let (key, value) = part.split_once('=').ok_or_else(|| RuleError(format!("{part:?} isn't KEY=VALUE")))?;
            let (key, value) = (key.trim().to_ascii_uppercase(), value.trim().to_ascii_uppercase());
            if !seen.insert(key.clone()) {
                return err(format!("{key} appears twice"));
            }
            match key.as_str() {
                "FREQ" => {
                    freq = Some(match value.as_str() {
                        "DAILY" => Freq::Daily,
                        "WEEKLY" => Freq::Weekly,
                        "MONTHLY" => Freq::Monthly,
                        "YEARLY" => Freq::Yearly,
                        other => return err(format!("FREQ={other} isn't supported (DAILY, WEEKLY, MONTHLY, YEARLY)")),
                    })
                }
                "INTERVAL" => {
                    rule.interval = number(&key, &value)?;
                    if !(1..=1000).contains(&rule.interval) {
                        return err("INTERVAL must be between 1 and 1000");
                    }
                }
                "COUNT" => {
                    let count: u32 = number(&key, &value)?;
                    if count == 0 {
                        return err("COUNT must be at least 1");
                    }
                    rule.count = Some(count);
                }
                "UNTIL" => rule.until = Some(parse_until(&value)?),
                "WKST" => rule.week_start = weekday(&value)?,
                "BYDAY" => {
                    for item in value.split(',') {
                        let (ordinal, day) = item.split_at(item.len().saturating_sub(2));
                        let ordinal = match ordinal.trim_start_matches('+') {
                            "" => None,
                            n => {
                                let n: i8 = number("BYDAY", n)?;
                                if n == 0 || !(-53..=53).contains(&n) {
                                    return err(format!("BYDAY: {item:?} has an invalid ordinal"));
                                }
                                Some(n)
                            }
                        };
                        rule.by_day.push((ordinal, weekday(day)?));
                    }
                }
                "BYMONTHDAY" => {
                    for item in value.split(',') {
                        let day: i8 = number("BYMONTHDAY", item.trim_start_matches('+'))?;
                        if day == 0 || !(-31..=31).contains(&day) {
                            return err(format!("BYMONTHDAY: {item} must be 1 to 31 or -1 to -31"));
                        }
                        rule.by_month_day.push(day);
                    }
                }
                "BYMONTH" => {
                    for item in value.split(',') {
                        let month: i8 = number("BYMONTH", item)?;
                        if !(1..=12).contains(&month) {
                            return err(format!("BYMONTH: {item} must be 1 to 12"));
                        }
                        rule.by_month.push(month);
                    }
                }
                "BYSETPOS" => {
                    for item in value.split(',') {
                        let pos: i16 = number("BYSETPOS", item.trim_start_matches('+'))?;
                        if pos == 0 || !(-366..=366).contains(&pos) {
                            return err(format!("BYSETPOS: {item} must be 1 to 366 or -1 to -366"));
                        }
                        rule.by_set_pos.push(pos);
                    }
                }
                other => return err(format!("{other} isn't supported")),
            }
        }
        rule.freq = freq.ok_or_else(|| RuleError("FREQ is required, e.g. FREQ=WEEKLY".into()))?;
        if rule.count.is_some() && rule.until.is_some() {
            return err("use COUNT or UNTIL, not both");
        }
        let ordinals = rule.by_day.iter().any(|(n, _)| n.is_some());
        match rule.freq {
            Freq::Daily | Freq::Weekly if ordinals => {
                return err("BYDAY ordinals (2MO) only work in MONTHLY and YEARLY rules");
            }
            Freq::Weekly if !rule.by_month_day.is_empty() => return err("BYMONTHDAY can't be used in WEEKLY rules"),
            Freq::Yearly if ordinals && rule.by_month.is_empty() => {
                return err("in YEARLY rules, BYDAY ordinals need BYMONTH (e.g. the 2nd Sunday of May)");
            }
            _ => {}
        }
        if !rule.by_set_pos.is_empty()
            && rule.by_day.is_empty()
            && rule.by_month_day.is_empty()
            && rule.by_month.is_empty()
        {
            return err("BYSETPOS needs BYDAY, BYMONTHDAY or BYMONTH to pick from");
        }
        rule.by_day.dedup();
        rule.by_month_day.dedup();
        rule.by_month.dedup();
        rule.by_set_pos.dedup();
        Ok(rule)
    }
}

/// The canonical form: keys in a fixed order, `UNTIL` in RFC 5545's basic
/// format, defaults left out.
impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let freq = match self.freq {
            Freq::Daily => "DAILY",
            Freq::Weekly => "WEEKLY",
            Freq::Monthly => "MONTHLY",
            Freq::Yearly => "YEARLY",
        };
        write!(f, "FREQ={freq}")?;
        if self.interval != 1 {
            write!(f, ";INTERVAL={}", self.interval)?;
        }
        if let Some(count) = self.count {
            write!(f, ";COUNT={count}")?;
        }
        match self.until {
            Some(Until::Date(d)) => write!(f, ";UNTIL={}", d.strftime("%Y%m%d"))?,
            Some(Until::Local(dt)) => write!(f, ";UNTIL={}", dt.strftime("%Y%m%dT%H%M%S"))?,
            Some(Until::Utc(ts)) => write!(f, ";UNTIL={}", ts.strftime("%Y%m%dT%H%M%SZ"))?,
            None => {}
        }
        let join = |items: Vec<String>| items.join(",");
        if !self.by_month.is_empty() {
            write!(f, ";BYMONTH={}", join(self.by_month.iter().map(i8::to_string).collect()))?;
        }
        if !self.by_month_day.is_empty() {
            write!(f, ";BYMONTHDAY={}", join(self.by_month_day.iter().map(i8::to_string).collect()))?;
        }
        if !self.by_day.is_empty() {
            let days =
                self.by_day.iter().map(|(n, d)| format!("{}{}", n.map_or(String::new(), |n| n.to_string()), code(*d)));
            write!(f, ";BYDAY={}", join(days.collect()))?;
        }
        if !self.by_set_pos.is_empty() {
            write!(f, ";BYSETPOS={}", join(self.by_set_pos.iter().map(i16::to_string).collect()))?;
        }
        if self.week_start != Weekday::Monday {
            write!(f, ";WKST={}", code(self.week_start))?;
        }
        Ok(())
    }
}

impl Rule {
    /// The last moment the rule may produce, in the caller's frame. `to_civil`
    /// converts an instant (`UNTIL=…Z`) into that frame.
    pub fn until_in(&self, to_civil: impl Fn(Timestamp) -> DateTime) -> Option<DateTime> {
        self.until.map(|u| match u {
            Until::Date(d) => d.to_datetime(Time::MAX),
            Until::Local(dt) => dt,
            Until::Utc(ts) => to_civil(ts),
        })
    }

    /// Every occurrence from `start` on (the start first), oldest first, up to
    /// `until` (inclusive) and `COUNT`.
    pub fn occurrences(&self, start: DateTime, until: Option<DateTime>) -> Occurrences<'_> {
        Occurrences { rule: self, start, until, emitted: 0, period: 0, buffer: Vec::new(), started: false, done: false }
    }

    /// The occurrence after `after` (strictly), treating `after` as the start.
    /// `None` when the rule has ended.
    pub fn next_after(&self, after: DateTime, until: Option<DateTime>) -> Option<DateTime> {
        self.occurrences(after, until).nth(1)
    }

    /// Whether a series starting on `start` really has it as an occurrence.
    /// (RFC 5545 counts the start as the first occurrence even when it
    /// doesn't match, e.g. a Tuesday start of `BYDAY=MO`; calendars do, but a
    /// habit shouldn't be due that day.)
    pub fn admits(&self, start: Date) -> bool {
        self.period_set(start, 0).is_some_and(|days| days.contains(&start))
    }

    /// The days of one period, in order, after `BYSETPOS`.
    fn period_set(&self, start: Date, period: i64) -> Option<Vec<Date>> {
        let mut days = self.period_days(start, period)?;
        days.sort_unstable();
        days.dedup();
        if self.by_set_pos.is_empty() {
            return Some(days);
        }
        let len = i64::try_from(days.len()).ok()?;
        let mut picked: Vec<Date> = self
            .by_set_pos
            .iter()
            .filter_map(|&pos| {
                let i = if pos > 0 { i64::from(pos) - 1 } else { len + i64::from(pos) };
                usize::try_from(i).ok().and_then(|i| days.get(i)).copied()
            })
            .collect();
        picked.sort_unstable();
        picked.dedup();
        Some(picked)
    }

    /// Whether `day` (in the start's month) passes `BYMONTH`.
    fn month_ok(&self, date: Date) -> bool {
        self.by_month.is_empty() || self.by_month.contains(&date.month())
    }

    /// Candidate days of one period, in no particular order.
    fn period_days(&self, start: Date, period: i64) -> Option<Vec<Date>> {
        let step = period.checked_mul(i64::from(self.interval))?;
        Some(match self.freq {
            Freq::Daily => {
                let day = start.checked_add(step.days()).ok()?;
                let weekday_ok = self.by_day.is_empty() || self.by_day.iter().any(|(_, d)| *d == day.weekday());
                let month_day_ok = self.by_month_day.is_empty()
                    || self.by_month_day.iter().any(|n| resolve_month_day(day, *n) == Some(day));
                if self.month_ok(day) && weekday_ok && month_day_ok { vec![day] } else { vec![] }
            }
            Freq::Weekly => {
                let back = i64::from(
                    (start.weekday().to_monday_zero_offset() - self.week_start.to_monday_zero_offset()).rem_euclid(7),
                );
                let week = start.checked_add((-back).days()).ok()?.checked_add(step.weeks()).ok()?;
                let days: Vec<Weekday> = if self.by_day.is_empty() {
                    vec![start.weekday()]
                } else {
                    self.by_day.iter().map(|(_, d)| *d).collect()
                };
                days.into_iter()
                    .filter_map(|d| {
                        let ahead = i64::from(
                            (d.to_monday_zero_offset() - self.week_start.to_monday_zero_offset()).rem_euclid(7),
                        );
                        week.checked_add(ahead.days()).ok()
                    })
                    .filter(|d| self.month_ok(*d))
                    .collect()
            }
            Freq::Monthly => {
                let month = start.first_of_month().checked_add(step.months()).ok()?;
                if !self.month_ok(month) {
                    return Some(vec![]);
                }
                self.days_in(month, start)
            }
            Freq::Yearly => {
                let year = i16::try_from(i64::from(start.year()).checked_add(step)?).ok()?;
                let months: Vec<i8> = if !self.by_month.is_empty() {
                    self.by_month.clone()
                } else if !self.by_day.is_empty() || !self.by_month_day.is_empty() {
                    (1..=12).collect()
                } else {
                    vec![start.month()]
                };
                months
                    .into_iter()
                    .filter_map(|m| Date::new(year, m, 1).ok())
                    .flat_map(|first| self.days_in(first, start))
                    .collect()
            }
        })
    }

    /// The matching days of the month starting at `first`.
    fn days_in(&self, first: Date, start: Date) -> Vec<Date> {
        let by_month_day: Vec<Date> = self.by_month_day.iter().filter_map(|n| resolve_month_day(first, *n)).collect();
        let by_day: Vec<Date> = self
            .by_day
            .iter()
            .flat_map(|(n, d)| match n {
                Some(n) => first.nth_weekday_of_month(*n, *d).ok().into_iter().collect::<Vec<_>>(),
                None => (0..first.days_in_month())
                    .filter_map(|i| first.checked_add(i64::from(i).days()).ok())
                    .filter(|day| day.weekday() == *d)
                    .collect(),
            })
            .collect();
        match (self.by_month_day.is_empty(), self.by_day.is_empty()) {
            (false, false) => by_month_day.into_iter().filter(|d| by_day.contains(d)).collect(),
            (false, true) => by_month_day,
            (true, false) => by_day,
            // Default: the start's day of the month, if this month has it.
            (true, true) => Date::new(first.year(), first.month(), start.day()).ok().into_iter().collect(),
        }
    }
}

/// Day `n` of `date`'s month (negative: from the end); `None` if the month
/// is too short.
fn resolve_month_day(date: Date, n: i8) -> Option<Date> {
    let days = date.days_in_month();
    let day = if n > 0 { n } else { days + 1 + n };
    if day < 1 || day > days { None } else { Date::new(date.year(), date.month(), day).ok() }
}

pub struct Occurrences<'r> {
    rule: &'r Rule,
    start: DateTime,
    until: Option<DateTime>,
    emitted: u32,
    period: i64,
    /// The rest of the current period, latest first (so `pop` gives the next).
    buffer: Vec<DateTime>,
    started: bool,
    done: bool,
}

impl Iterator for Occurrences<'_> {
    type Item = DateTime;

    fn next(&mut self) -> Option<DateTime> {
        if self.done || self.rule.count.is_some_and(|c| self.emitted >= c) {
            return None;
        }
        let next = if self.started {
            loop {
                if let Some(next) = self.buffer.pop() {
                    break next;
                }
                if self.period > MAX_PERIODS {
                    self.done = true;
                    return None;
                }
                let Some(days) = self.rule.period_set(self.start.date(), self.period) else {
                    self.done = true;
                    return None;
                };
                self.period += 1;
                let time = self.start.time();
                let mut times: Vec<DateTime> =
                    days.into_iter().map(|d| d.to_datetime(time)).filter(|t| *t > self.start).collect();
                times.sort_unstable_by(|a, b| b.cmp(a));
                times.dedup();
                self.buffer = times;
            }
        } else {
            self.started = true;
            self.start
        };
        if self.until.is_some_and(|u| next > u) {
            self.done = true;
            return None;
        }
        self.emitted += 1;
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dt(s: &str) -> DateTime {
        s.parse().unwrap()
    }

    fn rule(s: &str) -> Rule {
        s.parse().unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    /// The first `n` occurrences, as `2026-12-05T09:00:00` strings.
    fn first(r: &str, start: &str, n: usize) -> Vec<String> {
        let r = rule(r);
        let until = r.until_in(|ts| jiff::tz::Offset::UTC.to_datetime(ts));
        r.occurrences(dt(start), until).take(n).map(|d| d.date().to_string()).collect()
    }

    #[test]
    fn picks_by_position_in_the_set() {
        // RFC 5545: the third Tuesday, Wednesday or Thursday of the month.
        assert_eq!(
            first("FREQ=MONTHLY;COUNT=3;BYDAY=TU,WE,TH;BYSETPOS=3", "1997-09-04T09:00", 5),
            ["1997-09-04", "1997-10-07", "1997-11-06"]
        );
        // RFC 5545: the second-to-last weekday of the month.
        assert_eq!(
            first("FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-2", "1997-09-29T09:00", 7),
            ["1997-09-29", "1997-10-30", "1997-11-27", "1997-12-30", "1998-01-29", "1998-02-26", "1998-03-30"]
        );
        // The last weekday of the month (Google and Outlook write this).
        let last = "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1";
        assert_eq!(first(last, "2026-12-31T17:00", 3), ["2026-12-31", "2027-01-29", "2027-02-26"]);
        assert!(rule(last).admits("2026-12-31".parse().unwrap()));
        assert!(!rule(last).admits("2026-12-30".parse().unwrap()));
        assert_eq!(
            rule("freq=monthly;byday=mo,fr;bysetpos=+1,-1").to_string(),
            "FREQ=MONTHLY;BYDAY=MO,FR;BYSETPOS=1,-1"
        );
        assert!("FREQ=MONTHLY;BYSETPOS=1".parse::<Rule>().is_err(), "nothing to pick from");
        assert!("FREQ=MONTHLY;BYDAY=MO;BYSETPOS=0".parse::<Rule>().is_err());
    }

    #[test]
    fn knows_whether_the_start_matches() {
        let d = |s: &str| s.parse::<Date>().unwrap();
        // 2026-12-14 is a Monday, the 2nd Monday of December.
        assert!(rule("FREQ=WEEKLY;BYDAY=MO,WE").admits(d("2026-12-14")));
        assert!(!rule("FREQ=WEEKLY;BYDAY=MO,WE").admits(d("2026-12-15")));
        assert!(rule("FREQ=DAILY").admits(d("2026-12-15")));
        assert!(rule("FREQ=WEEKLY").admits(d("2026-12-15")));
        assert!(rule("FREQ=MONTHLY;BYDAY=2MO").admits(d("2026-12-14")));
        assert!(!rule("FREQ=MONTHLY;BYDAY=1MO").admits(d("2026-12-14")));
        assert!(rule("FREQ=MONTHLY;BYMONTHDAY=-1").admits(d("2026-12-31")));
        assert!(!rule("FREQ=MONTHLY;BYMONTHDAY=-1").admits(d("2026-12-30")));
    }

    #[test]
    fn parses_and_writes_the_canonical_form() {
        for (input, canonical) in [
            ("FREQ=DAILY", "FREQ=DAILY"),
            ("rrule:freq=weekly;byday=mo,we;interval=2", "FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE"),
            ("FREQ=MONTHLY;BYDAY=-1FR", "FREQ=MONTHLY;BYDAY=-1FR"),
            ("FREQ=YEARLY;BYMONTH=5;BYDAY=2SU", "FREQ=YEARLY;BYMONTH=5;BYDAY=2SU"),
            ("FREQ=DAILY;UNTIL=2026-12-31", "FREQ=DAILY;UNTIL=20261231"),
            ("FREQ=DAILY;UNTIL=20261231T080000Z", "FREQ=DAILY;UNTIL=20261231T080000Z"),
            ("FREQ=WEEKLY;WKST=SU;COUNT=3", "FREQ=WEEKLY;COUNT=3;WKST=SU"),
        ] {
            assert_eq!(rule(input).to_string(), canonical, "{input}");
            assert_eq!(rule(canonical), rule(input), "round trip of {canonical}");
        }
    }

    #[test]
    fn rejects_what_calendars_would_read_differently() {
        for bad in [
            "",
            "INTERVAL=2",
            "FREQ=HOURLY",
            "FREQ=DAILY;FREQ=WEEKLY",
            "FREQ=DAILY;COUNT=0",
            "FREQ=DAILY;COUNT=2;UNTIL=20261231",
            "FREQ=WEEKLY;BYDAY=2MO",
            "FREQ=WEEKLY;BYMONTHDAY=1",
            "FREQ=YEARLY;BYDAY=2SU",
            "FREQ=MONTHLY;BYMONTHDAY=32",
            "FREQ=MONTHLY;BYDAY=XX",
            "FREQ=DAILY;BYHOUR=9",
            "FREQ=DAILY;INTERVAL=0",
            "FREQ=DAILY;UNTIL=tomorrow",
        ] {
            assert!(bad.parse::<Rule>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn daily_weekly_and_intervals() {
        assert_eq!(first("FREQ=DAILY;COUNT=3", "2026-12-05T09:00", 9), ["2026-12-05", "2026-12-06", "2026-12-07"]);
        assert_eq!(first("FREQ=DAILY;INTERVAL=3", "2026-12-30T09:00", 3), ["2026-12-30", "2027-01-02", "2027-01-05"]);
        // RFC 5545: every other week on Tuesday and Thursday.
        assert_eq!(
            first("FREQ=WEEKLY;INTERVAL=2;BYDAY=TU,TH", "2026-12-01T09:00", 5),
            ["2026-12-01", "2026-12-03", "2026-12-15", "2026-12-17", "2026-12-29"]
        );
        // Weekdays only, starting on a Saturday: the start still counts first.
        assert_eq!(
            first("FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR", "2026-12-05T09:00", 3),
            ["2026-12-05", "2026-12-07", "2026-12-08"]
        );
        assert_eq!(first("FREQ=DAILY;BYDAY=SA,SU", "2026-12-05T09:00", 3), ["2026-12-05", "2026-12-06", "2026-12-12"]);
    }

    #[test]
    fn monthly_rules() {
        // The 31st: months without one are skipped (not moved to the 30th).
        assert_eq!(first("FREQ=MONTHLY", "2027-01-31T09:00", 3), ["2027-01-31", "2027-03-31", "2027-05-31"]);
        // The last day of every month.
        assert_eq!(
            first("FREQ=MONTHLY;BYMONTHDAY=-1", "2027-01-31T09:00", 3),
            ["2027-01-31", "2027-02-28", "2027-03-31"]
        );
        // The last Friday; the first and third Monday.
        assert_eq!(first("FREQ=MONTHLY;BYDAY=-1FR", "2026-12-25T09:00", 3), ["2026-12-25", "2027-01-29", "2027-02-26"]);
        assert_eq!(
            first("FREQ=MONTHLY;BYDAY=1MO,3MO", "2027-01-04T09:00", 4),
            ["2027-01-04", "2027-01-18", "2027-02-01", "2027-02-15"]
        );
        // RFC 5545: Friday the 13th.
        assert_eq!(
            first("FREQ=MONTHLY;BYDAY=FR;BYMONTHDAY=13", "2027-01-01T09:00", 3)[1..],
            ["2027-08-13", "2028-10-13"]
        );
    }

    #[test]
    fn yearly_rules() {
        assert_eq!(first("FREQ=YEARLY", "2028-02-29T09:00", 3), ["2028-02-29", "2032-02-29", "2036-02-29"]);
        // Mother's Day in many countries: the 2nd Sunday of May.
        assert_eq!(
            first("FREQ=YEARLY;BYMONTH=5;BYDAY=2SU", "2027-05-09T09:00", 3),
            ["2027-05-09", "2028-05-14", "2029-05-13"]
        );
        assert_eq!(first("FREQ=YEARLY;BYMONTH=1,7", "2027-01-15T09:00", 3), ["2027-01-15", "2027-07-15", "2028-01-15"]);
    }

    #[test]
    fn until_and_count_end_the_rule() {
        assert_eq!(
            first("FREQ=DAILY;UNTIL=20261207", "2026-12-05T09:00", 9),
            ["2026-12-05", "2026-12-06", "2026-12-07"]
        );
        assert_eq!(first("FREQ=DAILY;UNTIL=20261207T080000Z", "2026-12-05T09:00", 9), ["2026-12-05", "2026-12-06"]);
        assert_eq!(
            first("FREQ=WEEKLY;BYDAY=MO,FR;COUNT=3", "2026-12-07T09:00", 9),
            ["2026-12-07", "2026-12-11", "2026-12-14"]
        );
    }

    #[test]
    fn impossible_rules_stop() {
        assert_eq!(first("FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=30", "2027-01-01T09:00", 5), ["2027-01-01"]);
    }

    #[test]
    fn next_after_keeps_the_time() {
        let r = rule("FREQ=WEEKLY;BYDAY=MO");
        assert_eq!(r.next_after(dt("2026-12-07T09:30"), None), Some(dt("2026-12-14T09:30")));
        let once = rule("FREQ=DAILY;COUNT=1");
        assert_eq!(once.next_after(dt("2026-12-07T09:30"), None), None);
    }
}
