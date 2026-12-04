//! Date rules shared by every list: which day a task or event falls on, and
//! the display order. The server applies them so all clients agree; the
//! clients decide how to group and show the results.
//!
//! - A task's **date** is `scheduled` if set, else `due`.
//! - An event covers every day from `start` to `end` (inclusive; no `end`
//!   means a single day).
//! - Floating times (`2026-12-05T09:00`) are taken as-is; absolute ones
//!   (`…Z`, `…+01:00`) are converted to the viewer's time zone.
//! - Recurring items (`repeat`) count only on their stored date for now.

use std::cmp::Reverse;

use chrono::{NaiveDate, NaiveTime};
use chrono_tz::Tz;

use pronto_vault::When;

use super::Item;

/// The calendar day (and time, unless it's a date-only value) of `w` for
/// someone in `tz`.
pub fn local(w: When, tz: Tz) -> (NaiveDate, Option<NaiveTime>) {
    match w {
        When::Date(d) => (d, None),
        When::Local(dt) => (dt.date(), Some(dt.time())),
        When::Absolute(dt) => {
            let local = dt.with_timezone(&tz).naive_local();
            (local.date(), Some(local.time()))
        }
    }
}

/// The day (and time) a task shows up on.
pub fn task_date(item: &Item, tz: Tz) -> Option<(NaiveDate, Option<NaiveTime>)> {
    item.scheduled.or(item.due).map(|w| local(w, tz))
}

/// The days an event covers.
pub fn event_days(item: &Item, tz: Tz) -> Option<(NaiveDate, NaiveDate)> {
    let (first, _) = local(item.start?, tz);
    let last = item.end.map(|w| local(w, tz).0).filter(|d| *d >= first).unwrap_or(first);
    Some((first, last))
}

/// Whether a task's date is within `from..=to` (open ends allowed). Undated
/// tasks never match a date range.
pub fn task_in_range(item: &Item, from: Option<NaiveDate>, to: Option<NaiveDate>, tz: Tz) -> bool {
    task_date(item, tz).is_some_and(|(d, _)| from.is_none_or(|f| d >= f) && to.is_none_or(|t| d <= t))
}

/// Whether an event covers any day within `from..=to`.
pub fn event_in_range(item: &Item, from: Option<NaiveDate>, to: Option<NaiveDate>, tz: Tz) -> bool {
    event_days(item, tz).is_some_and(|(first, last)| from.is_none_or(|f| last >= f) && to.is_none_or(|t| first <= t))
}

/// Dated before undated, earlier first, untimed before timed on the same
/// day, then by priority (urgent first), then oldest first (ids are UUIDv7,
/// so they sort by creation time).
pub fn sort_tasks_by_date(tasks: &mut [Item], tz: Tz) {
    tasks.sort_by_key(|t| {
        let date = task_date(t, tz);
        (date.is_none(), date, Reverse(t.priority), t.id)
    });
}

/// Urgent first, then by date.
pub fn sort_tasks_by_priority(tasks: &mut [Item], tz: Tz) {
    tasks.sort_by_key(|t| {
        let date = task_date(t, tz);
        (Reverse(t.priority), date.is_none(), date, t.id)
    });
}

/// By start; all-day events before timed ones on the same day.
pub fn sort_events(events: &mut [Item], tz: Tz) {
    events.sort_by_key(|e| (e.start.map(|w| local(w, tz)), e.title.to_lowercase()));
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
    use chrono::Utc;
    use pronto_vault::{Kind, Priority, Status};
    use uuid::Uuid;

    const BERLIN: Tz = chrono_tz::Europe::Berlin;

    fn date(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    fn item(kind: Kind, title: &str) -> Item {
        Item {
            id: Uuid::now_v7(),
            kind,
            title: title.into(),
            space: "john".into(),
            path: format!("john/{title}.md"),
            project_id: None,
            parent_id: None,
            status: (kind == Kind::Task).then_some(Status::Todo),
            priority: None,
            due: None,
            scheduled: None,
            duration: None,
            completed: None,
            start: None,
            end: None,
            timezone: None,
            location: None,
            repeat: None,
            section: None,
            color: None,
            sections: vec![],
            tags: vec![],
            extra: Default::default(),
            created: None,
            updated_at: Utc::now(),
            etag: String::new(),
            body: None,
        }
    }

    fn task(title: &str, due: Option<&str>) -> Item {
        Item { due: due.map(|d| d.parse().unwrap()), ..item(Kind::Task, title) }
    }

    fn event(title: &str, start: &str, end: Option<&str>) -> Item {
        Item { start: Some(start.parse().unwrap()), end: end.map(|e| e.parse().unwrap()), ..item(Kind::Event, title) }
    }

    fn titles(items: &[Item]) -> Vec<&str> {
        items.iter().map(|i| i.title.as_str()).collect()
    }

    #[test]
    fn scheduled_wins_over_due() {
        let t = Item { scheduled: Some("2026-12-05".parse().unwrap()), ..task("Start report", Some("2026-12-20")) };
        let day = Some(date("2026-12-05"));
        assert!(task_in_range(&t, day, day, BERLIN));
        assert!(!task_in_range(&t, Some(date("2026-12-20")), None, BERLIN));
    }

    #[test]
    fn absolute_times_use_the_viewers_zone() {
        // 23:30 UTC on the 4th is already the 5th in Berlin.
        let t = task("Late night", Some("2026-12-04T23:30:00Z"));
        let fifth = Some(date("2026-12-05"));
        assert!(task_in_range(&t, fifth, fifth, BERLIN));
        assert!(!task_in_range(&t, fifth, fifth, chrono_tz::UTC));
    }

    #[test]
    fn undated_tasks_never_match_a_range() {
        assert!(!task_in_range(&task("Someday", None), None, Some(date("2030-01-01")), BERLIN));
    }

    #[test]
    fn events_match_every_day_they_cover() {
        let trip = event("Trip", "2026-12-03", Some("2026-12-08"));
        assert!(event_in_range(&trip, Some(date("2026-12-08")), Some(date("2026-12-10")), BERLIN));
        assert!(event_in_range(&trip, Some(date("2026-12-01")), Some(date("2026-12-03")), BERLIN));
        assert!(!event_in_range(&trip, Some(date("2026-12-09")), None, BERLIN));
        let backwards = event("Typo", "2026-12-05", Some("2026-12-01"));
        assert_eq!(event_days(&backwards, BERLIN), Some((date("2026-12-05"), date("2026-12-05"))));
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
        sort_tasks_by_date(&mut tasks, BERLIN);
        assert_eq!(titles(&tasks), ["Earlier", "Urgent", "Low", "Plain", "At 9", "Undated"]);
        sort_tasks_by_priority(&mut tasks, BERLIN);
        assert_eq!(titles(&tasks)[..2], ["Urgent", "Low"]);
    }

    #[test]
    fn events_sort_all_day_first() {
        let mut events = vec![event("Standup", "2026-12-05T09:00", None), event("Holiday", "2026-12-05", None)];
        sort_events(&mut events, BERLIN);
        assert_eq!(titles(&events), ["Holiday", "Standup"]);
    }
}
