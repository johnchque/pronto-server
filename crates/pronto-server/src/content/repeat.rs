//! Applying recurrence rules to items: advancing a repeating task, and
//! listing an event's occurrences.
//!
//! Rules run in local time, as iCalendar's do: a date repeats as dates, a
//! local time at that wall-clock time, in the item's zone (so 09:00 stays
//! 09:00 across daylight saving time) or floating. The zone only matters to
//! read an `UNTIL` given in UTC. Extra dates (`RDATE`) join the rule's.

use jiff::civil::{Date, DateTime};
use jiff::tz::{Offset, TimeZone};
use jiff::{Timestamp, ToSpan};

use crate::model::When;
use crate::model::recurrence::{Freq, Rule, Until};

/// At most this many occurrences are produced for one item in one request.
pub const MAX_OCCURRENCES: usize = 1000;

/// `civil` written in the same form as `like`.
fn like(like: When, civil: DateTime) -> When {
    match like {
        When::Date(_) => When::Date(civil.date()),
        When::Local(_) => When::Local(civil),
    }
}

/// The rule's `UNTIL` as local time in the series' frame.
fn until(rule: &Rule, tz: Option<&TimeZone>) -> Option<DateTime> {
    rule.until_in(|ts| match tz {
        Some(tz) => tz.to_datetime(ts),
        // A floating or all-day series: compare in UTC.
        None => Offset::UTC.to_datetime(ts),
    })
}

/// Every occurrence of a series starting at `start` (with extra `dates`),
/// from `from` to `to` (inclusive), oldest first, at most
/// [`MAX_OCCURRENCES`].
pub fn occurrences(
    start: When,
    rule: &Rule,
    tz: Option<&TimeZone>,
    dates: &[When],
    from: DateTime,
    to: DateTime,
) -> Vec<When> {
    let mut out: Vec<When> = rule
        .occurrences(start.civil(), until(rule, tz))
        .take_while(|o| *o <= to)
        .filter(|o| *o >= from)
        .take(MAX_OCCURRENCES)
        .map(|o| like(start, o))
        .collect();
    out.extend(dates.iter().copied().filter(|d| d.civil() >= from && d.civil() <= to));
    out.sort();
    out.dedup();
    out.truncate(MAX_OCCURRENCES);
    out
}

/// Whether `candidate` is one of the series' occurrences.
pub fn is_occurrence(start: When, rule: &Rule, tz: Option<&TimeZone>, dates: &[When], candidate: When) -> bool {
    let at = candidate.civil();
    dates.contains(&candidate)
        || rule.occurrences(start.civil(), until(rule, tz)).take_while(|o| *o <= at).any(|o| o == at)
}

/// The occurrence of a repeating task after `current`: on the schedule, or
/// counted from `completed_on` (only `FREQ` and `INTERVAL` count then).
/// `None` when the series has ended.
pub fn next_for_task(
    current: When,
    rule: &Rule,
    tz: Option<&TimeZone>,
    from_completion: bool,
    completed_on: Date,
) -> Option<When> {
    if from_completion {
        let step = i64::from(rule.interval);
        let next = match rule.freq {
            Freq::Daily => completed_on.checked_add(step.days()),
            Freq::Weekly => completed_on.checked_add(step.weeks()),
            Freq::Monthly => completed_on.checked_add(step.months()),
            Freq::Yearly => completed_on.checked_add(step.years()),
        }
        .ok()?;
        return Some(like(current, next.to_datetime(current.civil().time())));
    }
    rule.next_after(current.civil(), until(rule, tz)).map(|o| like(current, o))
}

/// `w` moved by whole days, keeping its form and time of day.
pub fn shift_days(w: When, days: i64) -> Option<When> {
    match w {
        When::Date(d) => d.checked_add(days.days()).ok().map(When::Date),
        When::Local(dt) => dt.checked_add(days.days()).ok().map(When::Local),
    }
}

/// Whole days from `a` to `b` (by calendar date).
pub fn days_between(a: When, b: When) -> i64 {
    a.date().until(b.date()).map(|s| i64::from(s.get_days())).unwrap_or(0)
}

/// Today in `tz`.
pub fn today(tz: &TimeZone, now: Timestamp) -> Date {
    tz.to_datetime(now).date()
}

/// Write the rule's `UNTIL` in the form RFC 5545 requires for a series
/// starting at `start`: a date for an all-day series, UTC for one in a time
/// zone (`tz`), local time for a floating one. The moment it stands for
/// doesn't change; a date means "through that day". Returns whether it
/// changed.
pub fn normalize_until(rule: &mut Rule, start: When, tz: Option<&TimeZone>) -> bool {
    let Some(until) = rule.until else { return false };
    let end_of = |d: Date| d.to_datetime(jiff::civil::time(23, 59, 59, 0));
    let normalized = match (start, until, tz) {
        (When::Date(_), Until::Date(_), _) => until,
        (When::Date(_), Until::Local(dt), _) => Until::Date(dt.date()),
        (When::Date(_), Until::Utc(ts), tz) => {
            Until::Date(tz.map_or(Offset::UTC.to_datetime(ts), |z| z.to_datetime(ts)).date())
        }
        (When::Local(_), Until::Utc(_), Some(_)) => until,
        (When::Local(_), Until::Date(d), Some(z)) => {
            z.to_ambiguous_timestamp(end_of(d)).later().map(Until::Utc).unwrap_or(until)
        }
        (When::Local(_), Until::Local(dt), Some(z)) => {
            z.to_ambiguous_timestamp(dt).compatible().map(Until::Utc).unwrap_or(until)
        }
        (When::Local(_), Until::Date(d), None) => Until::Local(end_of(d)),
        (When::Local(_), Until::Local(_), None) => until,
        (When::Local(_), Until::Utc(ts), None) => Until::Local(Offset::UTC.to_datetime(ts)),
    };
    rule.until = Some(normalized);
    normalized != until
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

    fn day(s: &str) -> Date {
        s.parse().unwrap()
    }

    #[test]
    fn tasks_advance_on_the_schedule_or_from_completion() {
        let weekly = rule("FREQ=WEEKLY;BYDAY=MO");
        let done = day("2026-12-09");
        assert_eq!(next_for_task(w("2026-12-07"), &weekly, None, false, done), Some(w("2026-12-14")));
        assert_eq!(next_for_task(w("2026-12-07T09:00"), &weekly, None, false, done), Some(w("2026-12-14T09:00")));
        let three_days = rule("FREQ=DAILY;INTERVAL=3");
        assert_eq!(next_for_task(w("2026-12-07"), &three_days, None, true, done), Some(w("2026-12-12")));
        assert_eq!(next_for_task(w("2026-12-07"), &rule("FREQ=DAILY;COUNT=1"), None, false, done), None);
    }

    #[test]
    fn local_times_keep_their_wall_clock_time() {
        // 09:00 every day across the switch to summer time in Berlin.
        let days = occurrences(
            w("2027-03-27T09:00"),
            &rule("FREQ=DAILY"),
            TimeZone::get("Europe/Berlin").ok().as_ref(),
            &[w("2027-03-30T15:00")],
            "2027-03-27T00:00".parse().unwrap(),
            "2027-03-30T23:00".parse().unwrap(),
        );
        let shown: Vec<String> = days.iter().map(When::to_string).collect();
        assert_eq!(
            shown,
            [
                "2027-03-27T09:00:00",
                "2027-03-28T09:00:00",
                "2027-03-29T09:00:00",
                "2027-03-30T09:00:00",
                "2027-03-30T15:00:00"
            ]
        );
    }

    #[test]
    fn until_takes_the_form_of_the_start() {
        let berlin = TimeZone::get("Europe/Berlin").unwrap();
        let cases = [
            ("FREQ=DAILY;UNTIL=20261231T090000Z", "2026-12-01", None, "FREQ=DAILY;UNTIL=20261231"),
            ("FREQ=DAILY;UNTIL=20261231", "2026-12-01T09:00", None, "FREQ=DAILY;UNTIL=20261231T235959"),
            ("FREQ=DAILY;UNTIL=20261231", "2026-12-01T09:00", Some(&berlin), "FREQ=DAILY;UNTIL=20261231T225959Z"),
            (
                "FREQ=DAILY;UNTIL=20261231T090000",
                "2026-12-01T09:00",
                Some(&berlin),
                "FREQ=DAILY;UNTIL=20261231T080000Z",
            ),
            (
                "FREQ=DAILY;UNTIL=20261231T080000Z",
                "2026-12-01T09:00",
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
        assert!(is_occurrence(w("2026-12-07T10:00"), &r, None, &[], w("2026-12-09T10:00")));
        assert!(!is_occurrence(w("2026-12-07T10:00"), &r, None, &[], w("2026-12-10T10:00")));
        assert!(is_occurrence(w("2026-12-07T10:00"), &r, None, &[w("2026-12-10T10:00")], w("2026-12-10T10:00")));
        assert_eq!(shift_days(w("2026-12-31"), 1), Some(w("2027-01-01")));
        assert_eq!(days_between(w("2026-12-07T23:00"), w("2026-12-14")), 7);
    }
}
