//! Views: Inbox, Today, Upcoming and a project's page. Pure functions over
//! items, so the rules are easy to read and test.
//!
//! Rules:
//! - A task's **date** is `scheduled` if set, else `due`. Tasks without either
//!   only appear in Inbox / project views.
//! - A task whose date is before the view's first day is **overdue**.
//! - Only open (`todo`) tasks appear in Inbox, Today and Upcoming.
//! - An event covers every day from `start` to `end` (inclusive; no `end`
//!   means a single day).
//! - Floating times (`2026-12-05T09:00`) are taken as-is; absolute ones
//!   (`…Z`, `…+01:00`) are converted to the viewer's time zone.
//! - Recurring items (`repeat`) show only their stored date for now.

use std::cmp::Reverse;
use std::collections::BTreeSet;

use chrono::{NaiveDate, NaiveTime, Utc};
use chrono_tz::Tz;

use pronto_vault::{Kind, Status, When};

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

pub fn today_in(tz: Tz) -> NaiveDate {
    Utc::now().with_timezone(&tz).date_naive()
}

fn is_open_task(item: &Item) -> bool {
    item.kind == Kind::Task && item.status == Some(Status::Todo)
}

/// When a task shows up in date-based views.
fn task_date(item: &Item, tz: Tz) -> Option<(NaiveDate, Option<NaiveTime>)> {
    item.scheduled.or(item.due).map(|w| local(w, tz))
}

/// The days an event covers.
fn event_days(item: &Item, tz: Tz) -> Option<(NaiveDate, NaiveDate)> {
    let (first, _) = local(item.start?, tz);
    let last = item.end.map(|w| local(w, tz).0).filter(|d| *d >= first).unwrap_or(first);
    Some((first, last))
}

/// Dated before undated, earlier first, untimed before timed on the same
/// day, then by priority (urgent first), then oldest first (ids are UUIDv7,
/// so they sort by creation time).
fn sort_tasks(tasks: &mut [Item], tz: Tz) {
    tasks.sort_by_key(|t| {
        let date = task_date(t, tz);
        (date.is_none(), date, Reverse(t.priority), t.id)
    });
}

fn sort_events(events: &mut [Item], tz: Tz) {
    events.sort_by_key(|e| (e.start.map(|w| local(w, tz)), e.title.clone()));
}

/// Open tasks without a project: things captured but not yet organized.
pub fn inbox(items: Vec<Item>, tz: Tz) -> Vec<Item> {
    let mut tasks: Vec<Item> = items.into_iter().filter(|i| is_open_task(i) && i.project_id.is_none()).collect();
    sort_tasks(&mut tasks, tz);
    tasks
}

pub struct Day {
    pub date: NaiveDate,
    pub tasks: Vec<Item>,
    pub events: Vec<Item>,
}

pub struct Agenda {
    /// Open tasks dated before the first day.
    pub overdue: Vec<Item>,
    pub days: Vec<Day>,
}

/// Open tasks and events for `days` days starting at `start`. Today's view
/// is `agenda(items, today, 1, tz)`.
pub fn agenda(items: Vec<Item>, start: NaiveDate, days: u32, tz: Tz) -> Agenda {
    let end = start + chrono::Days::new(u64::from(days.max(1)) - 1);
    let mut overdue = Vec::new();
    let mut by_day: Vec<Day> = start
        .iter_days()
        .take_while(|d| *d <= end)
        .map(|date| Day { date, tasks: Vec::new(), events: Vec::new() })
        .collect();
    let day_index = |d: NaiveDate| (d >= start && d <= end).then(|| (d - start).num_days() as usize);

    for item in items {
        match item.kind {
            Kind::Task if is_open_task(&item) => match task_date(&item, tz) {
                Some((d, _)) if d < start => overdue.push(item),
                Some((d, _)) => {
                    if let Some(i) = day_index(d) {
                        by_day[i].tasks.push(item);
                    }
                }
                None => {}
            },
            Kind::Event => {
                if let Some((first, last)) = event_days(&item, tz) {
                    let from = first.max(start);
                    let to = last.min(end);
                    for d in from.iter_days().take_while(|d| *d <= to) {
                        by_day[day_index(d).expect("clamped to range")].events.push(item.clone());
                    }
                }
            }
            _ => {}
        }
    }
    sort_tasks(&mut overdue, tz);
    for day in &mut by_day {
        sort_tasks(&mut day.tasks, tz);
        sort_events(&mut day.events, tz);
    }
    Agenda { overdue, days: by_day }
}

pub struct Section {
    /// `None` for items without a section (shown first).
    pub name: Option<String>,
    /// Open tasks, then upcoming events.
    pub items: Vec<Item>,
}

pub struct ProjectPage {
    pub sections: Vec<Section>,
    /// The project's documents.
    pub notes: Vec<Item>,
    /// Direct sub-projects.
    pub projects: Vec<Item>,
    /// Done/cancelled tasks and past events; only when asked for.
    pub completed: Vec<Item>,
}

/// Everything directly in a project, grouped for display. Sections follow
/// the project's `sections` order; sections named on items but not listed
/// there come after, alphabetically. Listed sections appear even if empty.
pub fn project_page(
    project: &Item,
    children: Vec<Item>,
    include_completed: bool,
    today: NaiveDate,
    tz: Tz,
) -> ProjectPage {
    let mut open = Vec::new();
    let mut events = Vec::new();
    let mut notes = Vec::new();
    let mut projects = Vec::new();
    let mut completed = Vec::new();
    for item in children {
        match item.kind {
            Kind::Project => projects.push(item),
            Kind::Note => notes.push(item),
            Kind::Task if is_open_task(&item) => open.push(item),
            Kind::Task => completed.push(item),
            Kind::Event => match event_days(&item, tz) {
                Some((_, last)) if last < today => completed.push(item),
                _ => events.push(item),
            },
        }
    }
    sort_tasks(&mut open, tz);
    sort_events(&mut events, tz);

    let unlisted: BTreeSet<&String> = open
        .iter()
        .chain(&events)
        .filter_map(|i| i.section.as_ref())
        .filter(|s| !project.sections.contains(s))
        .collect();
    let mut names: Vec<Option<String>> = vec![None];
    names.extend(project.sections.iter().cloned().map(Some));
    names.extend(unlisted.into_iter().cloned().map(Some));

    let sections = names
        .into_iter()
        .map(|name| {
            let items: Vec<Item> =
                open.iter().chain(&events).filter(|i| i.section == name).cloned().collect();
            Section { name, items }
        })
        .filter(|s| s.name.is_some() || !s.items.is_empty())
        .collect();

    notes.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
    projects.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
    if include_completed {
        completed.sort_by_key(|i| Reverse(i.completed.or(i.start).map(|w| local(w, tz))));
    } else {
        completed.clear();
    }
    ProjectPage { sections, notes, projects, completed }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pronto_vault::Priority;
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
    fn today_has_overdue_tasks_and_events() {
        let done = Item { status: Some(Status::Done), ..task("Done already", Some("2026-12-05")) };
        let items = vec![
            task("Due today", Some("2026-12-05")),
            task("Late", Some("2026-12-01")),
            task("Later", Some("2026-12-09")),
            task("Someday", None),
            done,
            event("Standup", "2026-12-05T09:00", None),
            event("Conference", "2026-12-04", Some("2026-12-06")),
            event("Yesterday", "2026-12-04T10:00", None),
        ];
        let a = agenda(items, date("2026-12-05"), 1, BERLIN);
        assert_eq!(titles(&a.overdue), ["Late"]);
        assert_eq!(a.days.len(), 1);
        assert_eq!(titles(&a.days[0].tasks), ["Due today"]);
        assert_eq!(titles(&a.days[0].events), ["Conference", "Standup"], "all-day first");
    }

    #[test]
    fn scheduled_wins_over_due() {
        let t = Item { scheduled: Some("2026-12-05".parse().unwrap()), ..task("Start report", Some("2026-12-20")) };
        let a = agenda(vec![t], date("2026-12-05"), 1, BERLIN);
        assert_eq!(titles(&a.days[0].tasks), ["Start report"]);
    }

    #[test]
    fn absolute_times_use_the_viewers_zone() {
        // 23:30 UTC on the 4th is already the 5th in Berlin.
        let t = Item { due: Some("2026-12-04T23:30:00Z".parse().unwrap()), ..item(Kind::Task, "Late night") };
        let in_berlin = agenda(vec![t.clone()], date("2026-12-05"), 1, BERLIN);
        assert_eq!(titles(&in_berlin.days[0].tasks), ["Late night"]);
        let in_utc = agenda(vec![t], date("2026-12-05"), 1, chrono_tz::UTC);
        assert_eq!(titles(&in_utc.overdue), ["Late night"]);
    }

    #[test]
    fn upcoming_spreads_multi_day_events() {
        let items = vec![
            task("Mon", Some("2026-12-07")),
            task("Out of range", Some("2026-12-20")),
            event("Trip", "2026-12-03", Some("2026-12-08")),
        ];
        let a = agenda(items, date("2026-12-05"), 7, BERLIN);
        assert_eq!(a.days.len(), 7);
        assert_eq!(a.days.first().unwrap().date, date("2026-12-05"));
        assert_eq!(a.days.last().unwrap().date, date("2026-12-11"));
        let trip_days: Vec<_> = a.days.iter().filter(|d| !d.events.is_empty()).map(|d| d.date).collect();
        assert_eq!(trip_days, [date("2026-12-05"), date("2026-12-06"), date("2026-12-07"), date("2026-12-08")]);
        assert_eq!(titles(&a.days[2].tasks), ["Mon"]);
    }

    #[test]
    fn tasks_sort_by_date_then_priority() {
        let urgent = Item { priority: Some(Priority::Urgent), ..task("Urgent", Some("2026-12-05")) };
        let timed = task("At 9", Some("2026-12-05T09:00"));
        let low = Item { priority: Some(Priority::Low), ..task("Low", Some("2026-12-05")) };
        let plain = task("Plain", Some("2026-12-05"));
        let a = agenda(vec![timed, plain, low, urgent], date("2026-12-05"), 1, BERLIN);
        assert_eq!(titles(&a.days[0].tasks), ["Urgent", "Low", "Plain", "At 9"]);
    }

    #[test]
    fn inbox_is_open_tasks_without_project() {
        let in_project = Item { project_id: Some(Uuid::now_v7()), ..task("Filed", None) };
        let note = item(Kind::Note, "Idea");
        let items = vec![task("Captured", None), in_project, note];
        assert_eq!(titles(&inbox(items, BERLIN)), ["Captured"]);
    }

    #[test]
    fn project_page_groups_by_section() {
        let project = Item { sections: vec!["Packing".into(), "Admin".into()], ..item(Kind::Project, "Move") };
        let in_section = |title: &str, s: Option<&str>| Item { section: s.map(Into::into), ..task(title, None) };
        let children = vec![
            in_section("Boxes", Some("Packing")),
            in_section("Loose", None),
            in_section("Mystery", Some("Zebra")),
            Item { status: Some(Status::Done), ..task("Old", None) },
            item(Kind::Note, "Checklist"),
            event("Movers", "2026-12-20T08:00", None),
            event("Viewing", "2026-11-01", None),
        ];
        let page = project_page(&project, children, true, date("2026-12-05"), BERLIN);
        let names: Vec<_> = page.sections.iter().map(|s| s.name.as_deref()).collect();
        assert_eq!(names, [None, Some("Packing"), Some("Admin"), Some("Zebra")]);
        assert_eq!(titles(&page.sections[0].items), ["Loose", "Movers"]);
        assert!(page.sections[2].items.is_empty(), "listed sections show even when empty");
        assert_eq!(titles(&page.notes), ["Checklist"]);
        assert_eq!(titles(&page.completed), ["Viewing", "Old"]);

        let page = project_page(&project, vec![], false, date("2026-12-05"), BERLIN);
        assert!(page.completed.is_empty());
    }
}
