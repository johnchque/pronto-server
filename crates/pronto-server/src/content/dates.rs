//! Date rules shared by every list: which day a task or event falls on, and
//! the display order. The server applies them so all clients agree; the
//! clients decide how to group and show the results.
//!
//! - A task's **date** is `start` if set, else `due`.
//! - An event lasts from `start` for `duration` (the end is exclusive, as in
//!   iCalendar; no duration: the whole day for all-day events, else zero),
//!   and covers every day it touches.
//! - Floating times are taken as they are; times in a `time_zone` are shown
//!   in the viewer's zone.

use std::cmp::Reverse;

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;

use crate::model::{Duration, When};

use super::Item;

/// The item's zone, if it has a valid one.
pub fn item_zone(item: &Item) -> Option<TimeZone> {
    item.time_zone.as_deref().and_then(|t| TimeZone::get(t).ok())
}

/// The calendar day (and time, unless it's a date) of `w`, an item's value
/// in `zone`, for someone in `viewer`.
pub fn local(w: When, zone: Option<&TimeZone>, viewer: &TimeZone) -> (Date, Option<Time>) {
    match (w, zone) {
        (When::Date(d), _) => (d, None),
        (When::Local(dt), None) => (dt.date(), Some(dt.time())),
        (When::Local(dt), Some(zone)) => match w.instant(zone) {
            Some(at) => {
                let seen = viewer.to_datetime(at);
                (seen.date(), Some(seen.time()))
            }
            None => (dt.date(), Some(dt.time())),
        },
    }
}

/// The day (and time) a task shows up on.
pub fn task_date(item: &Item, viewer: &TimeZone) -> Option<(Date, Option<Time>)> {
    item.start.or(item.due).map(|w| local(w, item_zone(item).as_ref(), viewer))
}

/// An event's length: its `duration`, else a day when all-day, else zero.
pub fn event_duration(item: &Item) -> Duration {
    item.duration.unwrap_or(match item.start {
        Some(When::Date(_)) => Duration::days(1),
        _ => Duration::ZERO,
    })
}

/// When an event ends (exclusive), in its own frame.
pub fn event_end(item: &Item) -> Option<DateTime> {
    item.start?.civil().checked_add(event_duration(item).span()).ok()
}

/// The days an event covers, for someone in `viewer`.
pub fn event_days(item: &Item, viewer: &TimeZone) -> Option<(Date, Date)> {
    let start = item.start?;
    let zone = item_zone(item);
    let (first, _) = local(start, zone.as_ref(), viewer);
    let end = event_end(item)?;
    let last = match start {
        // All day: the day before the (exclusive) end.
        When::Date(_) => end.date().yesterday().unwrap_or(end.date()),
        When::Local(_) => {
            let (day, time) = local(When::Local(end), zone.as_ref(), viewer);
            // Ending exactly at midnight doesn't touch that day.
            if time == Some(Time::midnight()) && event_duration(item) != Duration::ZERO {
                day.yesterday().unwrap_or(day)
            } else {
                day
            }
        }
    };
    Some((first, last.max(first)))
}

/// Whether a task's date is within `from..=to` (open ends allowed). Undated
/// tasks never match a date range.
pub fn task_in_range(item: &Item, from: Option<Date>, to: Option<Date>, tz: &TimeZone) -> bool {
    task_date(item, tz).is_some_and(|(d, _)| from.is_none_or(|f| d >= f) && to.is_none_or(|t| d <= t))
}

/// Whether an event covers any day within `from..=to`.
pub fn event_in_range(item: &Item, from: Option<Date>, to: Option<Date>, tz: &TimeZone) -> bool {
    event_days(item, tz).is_some_and(|(first, last)| from.is_none_or(|f| last >= f) && to.is_none_or(|t| first <= t))
}

/// Dated before undated, earlier first, untimed before timed on the same
/// day, then by priority (urgent first), then oldest first (ids are UUIDv7,
/// so they sort by creation time).
pub fn sort_tasks_by_date(tasks: &mut [Item], tz: &TimeZone) {
    tasks.sort_by_key(|t| {
        let date = task_date(t, tz);
        (date.is_none(), date, Reverse(t.priority), t.id)
    });
}

/// Urgent first, then by date.
pub fn sort_tasks_by_priority(tasks: &mut [Item], tz: &TimeZone) {
    tasks.sort_by_key(|t| {
        let date = task_date(t, tz);
        (Reverse(t.priority), date.is_none(), date, t.id)
    });
}

/// By start; all-day events before timed ones on the same day.
pub fn sort_events(events: &mut [Item], tz: &TimeZone) {
    events.sort_by_key(|e| (e.start.map(|w| local(w, item_zone(e).as_ref(), tz)), e.title.to_lowercase()));
}

pub fn sort_by_title(items: &mut [Item]) {
    items.sort_by_key(|i| (i.title.to_lowercase(), i.id));
}

pub fn sort_by_updated(items: &mut [Item]) {
    items.sort_by_key(|i| (Reverse(i.updated_at), i.id));
}

pub fn sort_by_created(items: &mut [Item]) {
    items.sort_by_key(|i| i.id);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Kind, Priority};
    use uuid::Uuid;

    fn berlin() -> TimeZone {
        TimeZone::get("Europe/Berlin").unwrap()
    }

    fn date(s: &str) -> Date {
        s.parse().unwrap()
    }

    fn item(kind: Kind, title: &str) -> Item {
        Item { title: title.into(), ..Item::new(Uuid::now_v7(), kind, Uuid::now_v7()) }
    }

    fn task(title: &str, due: Option<&str>) -> Item {
        Item { due: due.map(|d| d.parse().unwrap()), ..item(Kind::Task, title) }
    }

    fn event(title: &str, start: &str, duration: Option<&str>) -> Item {
        Item {
            start: Some(start.parse().unwrap()),
            duration: duration.map(|d| d.parse().unwrap()),
            ..item(Kind::Event, title)
        }
    }

    fn titles(items: &[Item]) -> Vec<&str> {
        items.iter().map(|i| i.title.as_str()).collect()
    }

    #[test]
    fn start_wins_over_due() {
        let t = Item { start: Some("2026-12-05".parse().unwrap()), ..task("Start report", Some("2026-12-20")) };
        let day = Some(date("2026-12-05"));
        assert!(task_in_range(&t, day, day, &berlin()));
        assert!(!task_in_range(&t, Some(date("2026-12-20")), None, &berlin()));
    }

    #[test]
    fn zoned_times_use_the_viewers_zone() {
        // 23:30 in London on the 4th is already the 5th in Berlin.
        let t = Item { time_zone: Some("Europe/London".into()), ..task("Late night", Some("2026-12-04T23:30")) };
        let fifth = Some(date("2026-12-05"));
        assert!(task_in_range(&t, fifth, fifth, &berlin()));
        assert!(!task_in_range(&t, fifth, fifth, &TimeZone::get("Europe/London").unwrap()));
        // Floating: the same day everywhere.
        let floating = task("Floating", Some("2026-12-04T23:30"));
        assert!(!task_in_range(&floating, fifth, fifth, &berlin()));
    }

    #[test]
    fn undated_tasks_never_match_a_range() {
        assert!(!task_in_range(&task("Someday", None), None, Some(date("2030-01-01")), &berlin()));
    }

    #[test]
    fn events_match_every_day_they_cover() {
        let trip = event("Trip", "2026-12-03", Some("P6D"));
        assert_eq!(event_days(&trip, &berlin()), Some((date("2026-12-03"), date("2026-12-08"))));
        assert!(event_in_range(&trip, Some(date("2026-12-08")), Some(date("2026-12-10")), &berlin()));
        assert!(!event_in_range(&trip, Some(date("2026-12-09")), None, &berlin()));
        let holiday = event("Holiday", "2026-12-05", None);
        assert_eq!(event_days(&holiday, &berlin()), Some((date("2026-12-05"), date("2026-12-05"))));
        let party = event("Party", "2026-12-05T20:00", Some("PT6H"));
        assert_eq!(event_days(&party, &berlin()), Some((date("2026-12-05"), date("2026-12-06"))));
        let evening = event("Evening", "2026-12-05T20:00", Some("PT4H"));
        assert_eq!(event_days(&evening, &berlin()), Some((date("2026-12-05"), date("2026-12-05"))), "ends at midnight");
    }

    #[test]
    fn tasks_sort_by_date_then_priority() {
        let urgent = Item { priority: Some(Priority::Urgent), ..task("Urgent", Some("2026-12-05")) };
        let timed = task("At 9", Some("2026-12-05T09:00"));
        let low = Item { priority: Some(Priority::Low), ..task("Low", Some("2026-12-05")) };
        let plain = task("Plain", Some("2026-12-05"));
        let earlier = task("Earlier", Some("2026-12-04"));
        let undated = task("Undated", None);
        let mut tasks = vec![undated, timed, plain, low, urgent, earlier];
        sort_tasks_by_date(&mut tasks, &berlin());
        assert_eq!(titles(&tasks), ["Earlier", "Urgent", "Low", "Plain", "At 9", "Undated"]);
        sort_tasks_by_priority(&mut tasks, &berlin());
        assert_eq!(titles(&tasks)[..2], ["Urgent", "Low"]);
    }

    #[test]
    fn events_sort_all_day_first() {
        let mut events = vec![event("Standup", "2026-12-05T09:00", None), event("Holiday", "2026-12-05", None)];
        sort_events(&mut events, &berlin());
        assert_eq!(titles(&events), ["Holiday", "Standup"]);
    }
}
