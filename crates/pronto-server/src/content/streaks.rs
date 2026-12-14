//! Habit rules, the same for every app: which days a habit is due, when a
//! day counts as done, streaks, and stats.
//!
//! - **Due:** "on certain days" habits on their rule's days from the first
//!   day on; "times per period" habits every day of the period until the
//!   target is reached. Archived habits are never due.
//! - **Done:** a `done` check-in; with a goal, its amount must reach it (a
//!   smaller amount is *partial*). A `done` without an amount counts as done.
//! - **Streaks** count due days (or periods) done in a row, up to today.
//!   Skipped days don't break them and don't count. Today (or the current
//!   period) doesn't break a streak until it's over.
//! - "Times per period": skipped days lower the period's target (3 a week
//!   with 5 days skipped needs 2), as does a first period that starts late.

use std::collections::BTreeMap;

use jiff::ToSpan;
use jiff::civil::{Date, Time, Weekday};
use jiff::tz::Offset;
use serde::Serialize;
use utoipa::ToSchema;

use crate::model::Period;
use crate::model::recurrence::Rule;

/// When a habit is expected.
#[derive(Debug, Clone)]
pub enum Schedule {
    /// On the rule's days.
    Days(Rule),
    /// This many times per period, on any days.
    Times(u32, Period),
}

/// What the rules need to know about a habit.
#[derive(Debug, Clone)]
pub struct HabitDef {
    pub schedule: Schedule,
    pub starts_on: Date,
    pub archived: bool,
}

/// How a day went, from its check-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Done,
    /// Done, but short of the goal.
    Partial,
    Skipped,
}

/// A habit's check-ins by day.
pub type Log = BTreeMap<Date, Mark>;

/// The mark for a check-in with `done` state, `amount` and the habit's `goal`.
pub fn mark(done: bool, amount: Option<i32>, goal: Option<u32>) -> Mark {
    match (done, amount, goal) {
        (false, ..) => Mark::Skipped,
        (true, Some(a), Some(g)) if i64::from(a) < i64::from(g) => Mark::Partial,
        _ => Mark::Done,
    }
}

/// What a streak counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum StreakUnit {
    Day,
    Week,
    Month,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Stats {
    /// Due days (or periods) done in a row, up to today. 0 when archived.
    pub current_streak: u32,
    /// The longest run ever.
    pub longest_streak: u32,
    /// `day` for "on certain days" habits; `week`/`month` for "times per
    /// period" ones.
    pub streak_unit: StreakUnit,
    /// In the range: days done, done short of the goal, and skipped.
    pub done: u32,
    pub partial: u32,
    pub skipped: u32,
    /// In the range: due days (or periods) that weren't done. Today (the
    /// current period) only counts once it's done.
    pub missed: u32,
    /// done ÷ (done + missed), in `streak_unit`s; `null` when nothing was due.
    pub rate: Option<f64>,
}

/// The days the rule expects, from `start` to `to`.
fn rule_days(rule: &Rule, start: Date, to: Date) -> Vec<Date> {
    let until = rule.until_in(|ts| Offset::UTC.to_datetime(ts));
    rule.occurrences(start.to_datetime(Time::midnight()), until)
        .map(|d| d.date())
        .take_while(|d| *d <= to)
        .filter(|d| *d != start || rule.admits(start))
        .collect()
}

/// The first day of the period `day` is in.
pub fn period_start(day: Date, period: Period, week_start: Weekday) -> Date {
    match period {
        Period::Week => {
            let back = (day.weekday().to_monday_zero_offset() - week_start.to_monday_zero_offset()).rem_euclid(7);
            day.checked_sub(i64::from(back).days()).unwrap_or(day)
        }
        Period::Month => day.first_of_month(),
    }
}

fn period_end(start: Date, period: Period) -> Date {
    match period {
        Period::Week => start.checked_add(6.days()).unwrap_or(start),
        Period::Month => start.last_of_month(),
    }
}

fn days(from: Date, to: Date) -> impl Iterator<Item = Date> {
    from.series(1.day()).take_while(move |d| *d <= to)
}

/// One period of a "times per period" habit.
struct PeriodResult {
    start: Date,
    end: Date,
    done: u32,
    /// What it takes: `times`, lowered by skipped days and a late first day.
    /// 0: nothing could be expected (excused).
    target: u32,
}

impl PeriodResult {
    fn reached(&self) -> bool {
        self.target > 0 && self.done >= self.target
    }
}

fn evaluate(log: &Log, times: u32, period: Period, from: Date, start: Date) -> PeriodResult {
    let end = period_end(start, period);
    let first = start.max(from);
    let (mut done, mut skipped, mut count) = (0u32, 0u32, 0u32);
    for day in days(first, end) {
        count += 1;
        match log.get(&day) {
            Some(Mark::Done) => done += 1,
            Some(Mark::Skipped) => skipped += 1,
            _ => {}
        }
    }
    PeriodResult { start, end, done, target: times.min(count - skipped) }
}

/// The periods from the habit's first one to the one holding `to`.
fn periods(log: &Log, def: &HabitDef, times: u32, period: Period, to: Date, week_start: Weekday) -> Vec<PeriodResult> {
    let mut out = Vec::new();
    let mut start = period_start(def.starts_on, period, week_start);
    while start <= to {
        out.push(evaluate(log, times, period, def.starts_on, start));
        match period_end(start, period).tomorrow() {
            Ok(next) => start = next,
            Err(_) => break,
        }
    }
    out
}

/// Whether the habit is due on `day`: a rule day, or a day of a period whose
/// target wasn't reached by its other days. (So a habit done today still
/// shows today, with its check-in.)
pub fn is_due(def: &HabitDef, log: &Log, day: Date, week_start: Weekday) -> bool {
    if def.archived || day < def.starts_on {
        return false;
    }
    match &def.schedule {
        Schedule::Days(rule) => rule_days(rule, def.starts_on, day).last() == Some(&day),
        Schedule::Times(times, period) => {
            let start = period_start(day, *period, week_start).max(def.starts_on);
            let others = days(start, period_end(start, *period))
                .filter(|d| *d != day && log.get(d) == Some(&Mark::Done))
                .count();
            u32::try_from(others).unwrap_or(u32::MAX) < *times
        }
    }
}

/// A "times per period" habit's progress in the period holding `day`:
/// (done, target).
pub fn period_progress(def: &HabitDef, log: &Log, day: Date, week_start: Weekday) -> Option<(u32, u32)> {
    let Schedule::Times(times, period) = def.schedule else { return None };
    let p = evaluate(log, times, period, def.starts_on, period_start(day, period, week_start));
    Some((p.done, p.target))
}

/// Streaks and stats over `from`..=`to` (clipped to the habit's life up to
/// `today`).
pub fn stats(def: &HabitDef, log: &Log, from: Date, to: Date, today: Date, week_start: Weekday) -> Stats {
    // An archived habit's history ends with its last check-in.
    let today = if def.archived { log.keys().next_back().copied().unwrap_or(def.starts_on).min(today) } else { today };
    let (lo, hi) = (from.max(def.starts_on), to.min(today));
    let in_range = |d: Date| d >= lo && d <= hi;
    let count = |m: Mark| {
        let n = log.iter().filter(|(d, mark)| in_range(**d) && **mark == m).count();
        u32::try_from(n).unwrap_or(u32::MAX)
    };
    let (done, partial, skipped) = (count(Mark::Done), count(Mark::Partial), count(Mark::Skipped));

    let (current, longest, unit, judged, met) = match &def.schedule {
        Schedule::Days(rule) => {
            let due = rule_days(rule, def.starts_on, today);
            let (mut run, mut longest) = (0u32, 0u32);
            for day in &due {
                match log.get(day) {
                    Some(Mark::Done) => {
                        run += 1;
                        longest = longest.max(run);
                    }
                    Some(Mark::Skipped) => {}
                    _ if *day == today => {}
                    _ => run = 0,
                }
            }
            let (mut judged, mut met) = (0u32, 0u32);
            for day in due.iter().filter(|d| in_range(**d)) {
                match log.get(day) {
                    Some(Mark::Done) => {
                        judged += 1;
                        met += 1;
                    }
                    Some(Mark::Skipped) => {}
                    _ if *day == today => {}
                    _ => judged += 1,
                }
            }
            (run, longest, StreakUnit::Day, judged, met)
        }
        Schedule::Times(times, period) => {
            let all = periods(log, def, *times, *period, today, week_start);
            let (mut run, mut longest) = (0u32, 0u32);
            let (mut judged, mut met) = (0u32, 0u32);
            for p in &all {
                let current = p.end >= today;
                let overlaps = p.start <= hi && p.end >= lo;
                if p.reached() {
                    run += 1;
                    longest = longest.max(run);
                    if overlaps {
                        judged += 1;
                        met += 1;
                    }
                } else if p.target > 0 && !current {
                    run = 0;
                    if overlaps {
                        judged += 1;
                    }
                }
            }
            let unit = match period {
                Period::Week => StreakUnit::Week,
                Period::Month => StreakUnit::Month,
            };
            (run, longest, unit, judged, met)
        }
    };
    Stats {
        current_streak: if def.archived { 0 } else { current },
        longest_streak: longest,
        streak_unit: unit,
        done,
        partial,
        skipped,
        missed: judged - met,
        rate: (judged > 0).then(|| f64::from(met) / f64::from(judged)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Date {
        s.parse().unwrap()
    }

    fn days_habit(rule: &str, start: &str) -> HabitDef {
        HabitDef { schedule: Schedule::Days(rule.parse().unwrap()), starts_on: d(start), archived: false }
    }

    fn log(entries: &[(&str, Mark)]) -> Log {
        entries.iter().map(|(day, m)| (d(day), *m)).collect()
    }

    const MON: Weekday = Weekday::Monday;

    #[test]
    fn marks_follow_the_goal() {
        assert_eq!(mark(true, None, Some(8)), Mark::Done);
        assert_eq!(mark(true, Some(6), Some(8)), Mark::Partial);
        assert_eq!(mark(true, Some(8), Some(8)), Mark::Done);
        assert_eq!(mark(false, Some(8), Some(8)), Mark::Skipped);
    }

    #[test]
    fn daily_streaks_skip_rest_days_and_wait_for_today() {
        // 2026-12-07 is a Monday.
        let h = days_habit("FREQ=DAILY", "2026-12-07");
        let l = log(&[
            ("2026-12-07", Mark::Done),
            ("2026-12-08", Mark::Done),
            // 9th: missed.
            ("2026-12-10", Mark::Done),
            ("2026-12-11", Mark::Skipped),
            ("2026-12-12", Mark::Done),
            ("2026-12-13", Mark::Partial),
            ("2026-12-14", Mark::Done),
            ("2026-12-15", Mark::Done),
            ("2026-12-16", Mark::Done),
        ]);
        // Today (the 17th) isn't done yet: the streak holds.
        let s = stats(&h, &l, d("2026-12-01"), d("2026-12-31"), d("2026-12-17"), MON);
        assert_eq!((s.current_streak, s.longest_streak), (3, 3), "13th was partial");
        assert_eq!((s.done, s.partial, s.skipped), (7, 1, 1));
        // Due 7th–16th minus the skipped 11th = 9 judged, 7 done; today waits.
        assert_eq!(s.missed, 2);
        assert_eq!(s.rate, Some(7.0 / 9.0));
        assert!(is_due(&h, &l, d("2026-12-17"), MON));
        assert!(!is_due(&h, &l, d("2026-12-06"), MON), "before it starts");
    }

    #[test]
    fn days_that_are_not_due_never_break_a_streak() {
        // Mon/Wed/Fri, starting on a Tuesday: the Tuesday isn't due.
        let h = days_habit("FREQ=WEEKLY;BYDAY=MO,WE,FR", "2026-12-08");
        assert!(!is_due(&h, &Log::new(), d("2026-12-08"), MON));
        assert!(is_due(&h, &Log::new(), d("2026-12-09"), MON));
        let l = log(&[("2026-12-09", Mark::Done), ("2026-12-11", Mark::Done), ("2026-12-14", Mark::Done)]);
        let s = stats(&h, &l, d("2026-12-01"), d("2026-12-31"), d("2026-12-15"), MON);
        assert_eq!((s.current_streak, s.missed), (3, 0));
        // Wednesday the 16th passes undone: broken.
        let s = stats(&h, &l, d("2026-12-01"), d("2026-12-31"), d("2026-12-17"), MON);
        assert_eq!((s.current_streak, s.longest_streak, s.missed), (0, 3, 1));
    }

    #[test]
    fn times_per_week_counts_weeks() {
        let h = HabitDef { schedule: Schedule::Times(3, Period::Week), starts_on: d("2026-11-30"), archived: false };
        let l = log(&[
            // Week of Nov 30: 3 times. Reached.
            ("2026-11-30", Mark::Done),
            ("2026-12-02", Mark::Done),
            ("2026-12-04", Mark::Done),
            // Week of Dec 7: once, and away for 5 days: target 2, not reached.
            ("2026-12-07", Mark::Done),
            ("2026-12-09", Mark::Skipped),
            ("2026-12-10", Mark::Skipped),
            ("2026-12-11", Mark::Skipped),
            ("2026-12-12", Mark::Skipped),
            ("2026-12-13", Mark::Skipped),
            // Week of Dec 14: twice so far.
            ("2026-12-14", Mark::Done),
            ("2026-12-15", Mark::Done),
        ]);
        let s = stats(&h, &l, d("2026-11-01"), d("2026-12-31"), d("2026-12-16"), MON);
        assert_eq!(s.streak_unit, StreakUnit::Week);
        assert_eq!((s.current_streak, s.longest_streak, s.missed), (0, 1, 1), "the current week waits");
        assert_eq!(period_progress(&h, &l, d("2026-12-16"), MON), Some((2, 3)));
        assert!(is_due(&h, &l, d("2026-12-16"), MON));
        // A third time this week: reached, and no longer due on other days.
        let mut l = l;
        l.insert(d("2026-12-16"), Mark::Done);
        assert!(is_due(&h, &l, d("2026-12-16"), MON), "today still shows, done");
        assert!(!is_due(&h, &l, d("2026-12-17"), MON));
        let s = stats(&h, &l, d("2026-11-01"), d("2026-12-31"), d("2026-12-16"), MON);
        assert_eq!(s.current_streak, 1);
        // With Sunday weeks, the 13th–19th is one week.
        assert_eq!(period_start(d("2026-12-16"), Period::Week, Weekday::Sunday), d("2026-12-13"));
    }

    #[test]
    fn archived_habits_freeze_at_their_last_check_in() {
        let mut h = days_habit("FREQ=DAILY", "2026-12-01");
        h.archived = true;
        let l = log(&[("2026-12-01", Mark::Done), ("2026-12-02", Mark::Done)]);
        let s = stats(&h, &l, d("2026-01-01"), d("2026-12-31"), d("2026-12-20"), MON);
        assert_eq!((s.current_streak, s.longest_streak, s.missed), (0, 2, 0));
        assert!(!is_due(&h, &l, d("2026-12-20"), MON));
    }
}
