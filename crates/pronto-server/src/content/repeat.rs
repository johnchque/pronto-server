//! Applying recurrence rules to items: advancing a repeating task, and
//! listing an event's occurrences.
//!
//! Rules run in local ("civil") time, in the frame of the start's form:
//! - a date (`2026-12-05`) repeats as dates;
//! - a floating time (`2026-12-05T09:00`) repeats at that wall-clock time;
//! - an instant (`…Z`, `…+01:00`) repeats in the item's time zone when it
//!   has one (so 09:00 stays 09:00 across daylight saving time), else in its
//!   own offset.

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::{Offset, TimeZone};
use jiff::{Timestamp, ToSpan};

use crate::model::When;
use crate::model::recurrence::{Rule, Until};

/// At most this many occurrences are produced for one item in one request.
pub const MAX_OCCURRENCES: usize = 1000;

/// `w` as a civil date-time in its frame.
pub fn to_civil(w: When, tz: Option<&TimeZone>) -> DateTime {
    match w {
        When::Date(d) => d.to_datetime(Time::midnight()),
        When::Local(dt) => dt,
        When::Absolute(at, offset) => match tz {
            Some(tz) => tz.to_datetime(at),
            None => offset.to_datetime(at),
        },
    }
}

/// `civil` written in the same form as `like`.
pub fn from_civil(like: When, civil: DateTime, tz: Option<&TimeZone>) -> Option<When> {
    Some(match like {
        When::Date(_) => When::Date(civil.date()),
        When::Local(_) => When::Local(civil),
        When::Absolute(_, offset) => match tz {
            Some(tz) => {
                // `compatible`: a time skipped by daylight saving moves
                // forward, a repeated one takes the first, like calendars do.
                let at = tz.to_ambiguous_timestamp(civil).compatible().ok()?;
                When::Absolute(at, tz.to_offset(at))
            }
            None => When::Absolute(offset.to_timestamp(civil).ok()?, offset),
        },
    })
}

/// The rule's `UNTIL` in `start`'s frame.
fn until(rule: &Rule, start: When, tz: Option<&TimeZone>) -> Option<DateTime> {
    rule.until_in(|ts| match (start, tz) {
        (When::Absolute(..), Some(tz)) => tz.to_datetime(ts),
        (When::Absolute(_, offset), None) => offset.to_datetime(ts),
        // Dates and floating times have no zone: compare in UTC.
        _ => Offset::UTC.to_datetime(ts),
    })
}

/// Write the rule's `UNTIL` in the form RFC 5545 requires for a series
/// starting at `start`: a date for an all-day series, local time for a
/// floating one, UTC for one in a time zone (`tz`, else the start's offset).
/// The moment it stands for doesn't change; a date means "through that day".
/// Returns whether it changed.
pub fn normalize_until(rule: &mut Rule, start: When, tz: Option<&TimeZone>) -> bool {
    let Some(until) = rule.until else { return false };
    let end_of = |d: Date| d.to_datetime(jiff::civil::time(23, 59, 59, 0));
    let zone = match (start, tz) {
        (When::Absolute(..), Some(tz)) => Some(tz.clone()),
        (When::Absolute(_, offset), None) => Some(TimeZone::fixed(offset)),
        _ => None,
    };
    let normalized = match (start, until, &zone) {
        (When::Date(_), Until::Date(_), _) => until,
        (When::Date(_), Until::Local(dt), _) => Until::Date(dt.date()),
        (When::Date(_), Until::Utc(ts), _) => Until::Date(Offset::UTC.to_datetime(ts).date()),
        (When::Local(_), Until::Date(d), _) => Until::Local(end_of(d)),
        (When::Local(_), Until::Local(_), _) => until,
        (When::Local(_), Until::Utc(ts), _) => Until::Local(Offset::UTC.to_datetime(ts)),
        (When::Absolute(..), Until::Utc(_), _) => until,
        (When::Absolute(..), Until::Date(d), Some(zone)) => match zone.to_ambiguous_timestamp(end_of(d)).later() {
            Ok(ts) => Until::Utc(ts),
            Err(_) => until,
        },
        (When::Absolute(..), Until::Local(dt), Some(zone)) => match zone.to_ambiguous_timestamp(dt).compatible() {
            Ok(ts) => Until::Utc(ts),
            Err(_) => until,
        },
        (When::Absolute(..), _, None) => until,
    };
    rule.until = Some(normalized);
    normalized != until
}

/// The occurrences of a series starting at `start`, from `from` to `to`
/// (civil, inclusive), oldest first, at most [`MAX_OCCURRENCES`].
pub fn occurrences(start: When, rule: &Rule, tz: Option<&TimeZone>, from: DateTime, to: DateTime) -> Vec<When> {
    let first = to_civil(start, tz);
    rule.occurrences(first, until(rule, start, tz))
        .take_while(|o| *o <= to)
        .filter(|o| *o >= from)
        .take(MAX_OCCURRENCES)
        .filter_map(|o| from_civil(start, o, tz))
        .collect()
}

/// Whether `candidate` is one of the series' occurrences.
pub fn is_occurrence(start: When, rule: &Rule, tz: Option<&TimeZone>, candidate: When) -> bool {
    let at = to_civil(candidate, tz);
    let first = to_civil(start, tz);
    rule.occurrences(first, until(rule, start, tz)).take_while(|o| *o <= at).any(|o| o == at)
}

/// The occurrence of a repeating task after `current`: on the schedule, or
/// counted from `completed_on` (only `FREQ` and `INTERVAL` count then).
/// `None` when the rule has ended.
pub fn next_for_task(current: When, rule: &Rule, from_completion: bool, completed_on: Date) -> Option<When> {
    if from_completion {
        let time = to_civil(current, None).time();
        let step = i64::from(rule.interval);
        let base = completed_on;
        let next = match rule.freq {
            crate::model::recurrence::Freq::Daily => base.checked_add(step.days()),
            crate::model::recurrence::Freq::Weekly => base.checked_add(step.weeks()),
            crate::model::recurrence::Freq::Monthly => base.checked_add(step.months()),
            crate::model::recurrence::Freq::Yearly => base.checked_add(step.years()),
        }
        .ok()?;
        return from_civil(current, next.to_datetime(time), None);
    }
    let civil = to_civil(current, None);
    let next = rule.next_after(civil, until(rule, current, None))?;
    from_civil(current, next, None)
}

/// `w` moved by whole days, keeping its form and time of day.
pub fn shift_days(w: When, days: i64) -> Option<When> {
    match w {
        When::Date(d) => d.checked_add(days.days()).ok().map(When::Date),
        When::Local(dt) => dt.checked_add(days.days()).ok().map(When::Local),
        When::Absolute(at, offset) => {
            let local = offset.to_datetime(at).checked_add(days.days()).ok()?;
            Some(When::Absolute(offset.to_timestamp(local).ok()?, offset))
        }
    }
}

/// Whole days from `a` to `b` (by calendar date).
pub fn days_between(a: When, b: When) -> i64 {
    let (a, b) = (to_civil(a, None).date(), to_civil(b, None).date());
    a.until(b).map(|s| i64::from(s.get_days())).unwrap_or(0)
}

/// Today in `tz`.
pub fn today(tz: &TimeZone, now: Timestamp) -> Date {
    tz.to_datetime(now).date()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> When {
        s.parse().unwrap()
    }

    fn rule(s: &str) -> Rule {
        s.parse().unwrap()
    }

    #[test]
    fn tasks_advance_on_the_schedule_or_from_completion() {
        let weekly = rule("FREQ=WEEKLY;BYDAY=MO");
        let day: Date = "2026-12-09".parse().unwrap();
        assert_eq!(next_for_task(w("2026-12-07"), &weekly, false, day), Some(w("2026-12-14")));
        assert_eq!(next_for_task(w("2026-12-07T09:00"), &weekly, false, day), Some(w("2026-12-14T09:00")));
        let three_days = rule("FREQ=DAILY;INTERVAL=3");
        assert_eq!(next_for_task(w("2026-12-07"), &three_days, true, day), Some(w("2026-12-12")), "3 days after done");
        assert_eq!(next_for_task(w("2026-12-07"), &rule("FREQ=DAILY;COUNT=1"), false, day), None);
    }

    #[test]
    fn instants_keep_their_wall_clock_time_across_daylight_saving() {
        let berlin = TimeZone::get("Europe/Berlin").unwrap();
        // 09:00 in Berlin before and after the switch to summer time.
        let start = w("2027-03-27T09:00:00+01:00");
        let days = occurrences(
            start,
            &rule("FREQ=DAILY"),
            Some(&berlin),
            "2027-03-27T00:00".parse().unwrap(),
            "2027-03-29T00:00".parse().unwrap(),
        );
        let shown: Vec<String> = days.iter().map(When::to_string).collect();
        assert_eq!(shown, ["2027-03-27T09:00:00+01:00", "2027-03-28T09:00:00+02:00"]);
    }

    #[test]
    fn until_takes_the_form_of_the_start() {
        let berlin = TimeZone::get("Europe/Berlin").unwrap();
        let cases = [
            ("FREQ=DAILY;UNTIL=20261231T090000Z", "2026-12-01", None, "FREQ=DAILY;UNTIL=20261231"),
            ("FREQ=DAILY;UNTIL=20261231", "2026-12-01T09:00", None, "FREQ=DAILY;UNTIL=20261231T235959"),
            (
                "FREQ=DAILY;UNTIL=20261231",
                "2026-12-01T09:00:00+01:00",
                Some(&berlin),
                "FREQ=DAILY;UNTIL=20261231T225959Z",
            ),
            (
                "FREQ=DAILY;UNTIL=20261231T090000",
                "2026-12-01T09:00:00+01:00",
                Some(&berlin),
                "FREQ=DAILY;UNTIL=20261231T080000Z",
            ),
            (
                "FREQ=DAILY;UNTIL=20261231T080000Z",
                "2026-12-01T09:00:00+01:00",
                Some(&berlin),
                "FREQ=DAILY;UNTIL=20261231T080000Z",
            ),
        ];
        for (input, start, tz, expected) in cases {
            let mut r = rule(input);
            normalize_until(&mut r, w(start), tz);
            assert_eq!(r.to_string(), expected, "{input} from {start}");
        }
    }

    #[test]
    fn checks_occurrences_and_shifts() {
        let r = rule("FREQ=WEEKLY;BYDAY=MO,WE");
        assert!(is_occurrence(w("2026-12-07T10:00"), &r, None, w("2026-12-09T10:00")));
        assert!(!is_occurrence(w("2026-12-07T10:00"), &r, None, w("2026-12-10T10:00")));
        assert_eq!(shift_days(w("2026-12-31"), 1), Some(w("2027-01-01")));
        assert_eq!(days_between(w("2026-12-07T23:00"), w("2026-12-14")), 7);
    }
}
