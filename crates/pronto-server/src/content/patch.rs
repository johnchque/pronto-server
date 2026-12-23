//! Changes requested by clients, and how they apply to an item.
//!
//! PATCH semantics follow JSON Merge Patch: a field that is absent is left
//! alone, a field set to `null` is cleared, any other value replaces it.

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::model::recurrence::Rule;
use crate::model::{Duration, Kind, Period, Priority, RepeatFrom, Status, TimeInput, When};
use crate::vault::KNOWN_PROPERTIES;

use super::{ContentError, Item};

/// `Some(None)` = explicitly `null`; `None` = absent.
pub type Nullable<T> = Option<Option<T>>;

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemPatch {
    pub title: Option<String>,
    pub body: Option<String>,
    /// Move to another space (with everything under the item).
    pub space_id: Option<Uuid>,
    #[serde(default, deserialize_with = "nullable")]
    pub project_id: Nullable<Uuid>,
    #[serde(default, deserialize_with = "nullable")]
    pub parent_id: Nullable<Uuid>,
    #[serde(default, deserialize_with = "nullable")]
    pub status: Nullable<Status>,
    #[serde(default, deserialize_with = "nullable")]
    pub priority: Nullable<Priority>,
    /// Tasks and events.
    #[serde(default, deserialize_with = "nullable")]
    pub start: Nullable<TimeInput>,
    /// Tasks.
    #[serde(default, deserialize_with = "nullable")]
    pub due: Nullable<TimeInput>,
    #[serde(default, deserialize_with = "nullable")]
    pub time_zone: Nullable<String>,
    /// Events.
    #[serde(default, deserialize_with = "nullable")]
    pub duration: Nullable<Duration>,
    /// Tasks.
    #[serde(default, deserialize_with = "nullable")]
    pub estimated_duration: Nullable<Duration>,
    #[serde(default, deserialize_with = "nullable")]
    pub completed_at: Nullable<Timestamp>,
    #[serde(default, deserialize_with = "nullable")]
    pub location: Nullable<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub recurrence_rule: Nullable<String>,
    /// Tasks: what the next date counts from.
    #[serde(default, deserialize_with = "nullable")]
    pub recurrence_from: Nullable<RepeatFrom>,
    /// Events: occurrences of the series that don't happen (replaces the
    /// list).
    pub excluded_recurrence_ids: Option<Vec<When>>,
    /// Events: extra occurrences (replaces the list).
    pub recurrence_dates: Option<Vec<When>>,
    /// Tasks: with `status` done/cancelled, the occurrence being completed
    /// (default: the current one). Events, on create: the original start of
    /// the occurrence this override replaces (with `series_id`).
    pub recurrence_id: Option<When>,
    /// Events, on create: the series this event overrides one occurrence of.
    pub series_id: Option<Uuid>,
    /// Tasks and events, on create: the iCalendar `UID` (default: the id).
    pub uid: Option<String>,
    /// Habits: "`times` per `period`" (instead of `recurrence_rule`).
    #[serde(default, deserialize_with = "nullable")]
    pub times: Nullable<u32>,
    #[serde(default, deserialize_with = "nullable")]
    pub period: Nullable<Period>,
    /// Habits: an amount per day, and its unit.
    #[serde(default, deserialize_with = "nullable")]
    pub goal: Nullable<u32>,
    #[serde(default, deserialize_with = "nullable")]
    pub unit: Nullable<String>,
    /// Habits: the first day it counts (default: today).
    pub starts_on: Option<Date>,
    /// Habits: paused or finished.
    pub archived: Option<bool>,
    #[serde(default, deserialize_with = "nullable")]
    pub section: Nullable<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub color: Nullable<String>,
    pub tags: Option<Vec<String>>,
    /// Projects: section names, in display order.
    pub sections: Option<Vec<String>>,
    /// Your own properties. Merged key by key; `null` removes a key.
    pub extra: Option<Map<String, Value>>,
}

/// Every field an item can have, as named in sync clocks.
pub const FIELDS: &[&str] = &[
    "title",
    "body",
    "space_id",
    "project_id",
    "parent_id",
    "section",
    "status",
    "priority",
    "start",
    "due",
    "time_zone",
    "duration",
    "estimated_duration",
    "completed_at",
    "location",
    "recurrence_rule",
    "recurrence_from",
    "excluded_recurrence_ids",
    "recurrence_dates",
    "times",
    "period",
    "goal",
    "unit",
    "starts_on",
    "archived",
    "color",
    "sections",
    "tags",
    "extra",
];

impl ItemPatch {
    /// The fields this patch writes. Setting `status` also writes
    /// `completed_at` (it stamps or clears it).
    pub fn fields(&self) -> Vec<&'static str> {
        let set = [
            ("title", self.title.is_some()),
            ("body", self.body.is_some()),
            ("space_id", self.space_id.is_some()),
            ("project_id", self.project_id.is_some()),
            ("parent_id", self.parent_id.is_some()),
            ("section", self.section.is_some()),
            ("status", self.status.is_some()),
            ("priority", self.priority.is_some()),
            ("start", self.start.is_some()),
            ("due", self.due.is_some()),
            ("time_zone", self.time_zone.is_some()),
            ("duration", self.duration.is_some()),
            ("estimated_duration", self.estimated_duration.is_some()),
            ("completed_at", self.completed_at.is_some() || self.status.is_some()),
            ("location", self.location.is_some()),
            ("recurrence_rule", self.recurrence_rule.is_some()),
            ("recurrence_from", self.recurrence_from.is_some()),
            ("excluded_recurrence_ids", self.excluded_recurrence_ids.is_some()),
            ("recurrence_dates", self.recurrence_dates.is_some()),
            ("times", self.times.is_some()),
            ("period", self.period.is_some()),
            ("goal", self.goal.is_some()),
            ("unit", self.unit.is_some()),
            ("starts_on", self.starts_on.is_some()),
            ("archived", self.archived.is_some()),
            ("color", self.color.is_some()),
            ("sections", self.sections.is_some()),
            ("tags", self.tags.is_some()),
            ("extra", self.extra.is_some()),
        ];
        set.into_iter().filter(|(_, present)| *present).map(|(name, _)| name).collect()
    }

    /// Stop writing `field` (it lost to a newer edit).
    pub fn drop_field(&mut self, field: &str) {
        match field {
            "title" => self.title = None,
            "body" => self.body = None,
            "space_id" => self.space_id = None,
            "project_id" => self.project_id = None,
            "parent_id" => self.parent_id = None,
            "section" => self.section = None,
            "status" => self.status = None,
            "priority" => self.priority = None,
            "start" => self.start = None,
            "due" => self.due = None,
            "time_zone" => self.time_zone = None,
            "duration" => self.duration = None,
            "estimated_duration" => self.estimated_duration = None,
            "completed_at" => self.completed_at = None,
            "location" => self.location = None,
            "recurrence_rule" => self.recurrence_rule = None,
            "recurrence_from" => self.recurrence_from = None,
            "excluded_recurrence_ids" => self.excluded_recurrence_ids = None,
            "recurrence_dates" => self.recurrence_dates = None,
            "times" => self.times = None,
            "period" => self.period = None,
            "goal" => self.goal = None,
            "unit" => self.unit = None,
            "starts_on" => self.starts_on = None,
            "archived" => self.archived = None,
            "color" => self.color = None,
            "sections" => self.sections = None,
            "tags" => self.tags = None,
            "extra" => self.extra = None,
            _ => {}
        }
    }

    /// Whether `start` or `due` was sent as an instant (`…Z`), which needs a
    /// zone to become local time.
    pub fn has_instants(&self) -> bool {
        [self.start, self.due].iter().any(|v| matches!(v, Some(Some(TimeInput::Instant(_)))))
    }
}

pub fn nullable<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Nullable<T>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

/// Which kinds a field applies to (see the vault format in docs/ARCHITECTURE.md).
fn check_kind(kind: Kind, field: &str, allowed: &[Kind]) -> Result<(), ContentError> {
    if allowed.contains(&kind) {
        return Ok(());
    }
    Err(ContentError::invalid("field_not_allowed", format!("`{field}` can't be set on a {kind}.")))
}

/// A cleaned-up, valid title.
pub fn clean_title(raw: &str) -> Result<String, ContentError> {
    let title = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return Err(ContentError::invalid("title_required", "Title can't be empty."));
    }
    if title.chars().count() > 500 {
        return Err(ContentError::invalid("title_too_long", "Title must be at most 500 characters."));
    }
    Ok(title)
}

/// An IANA zone, and its canonical name.
pub fn zone(name: &str) -> Result<(TimeZone, String), ContentError> {
    let invalid = || {
        ContentError::invalid(
            "invalid_time_zone",
            format!("Unknown time zone {name:?}; use an IANA name like Europe/Berlin."),
        )
    };
    let tz = TimeZone::get(name.trim()).map_err(|_| invalid())?;
    let canonical = tz.iana_name().ok_or_else(invalid)?.to_owned();
    Ok((tz, canonical))
}

/// A sorted list without repeats.
fn sorted(list: &[When]) -> Vec<When> {
    let mut list = list.to_vec();
    list.sort();
    list.dedup();
    list
}

/// Apply every field of `p` except `title`, `space_id` and `project_id`, which
/// the caller checks and sets (they depend on other items). `fallback_zone`
/// is the zone for times sent as instants when the item has none (the
/// user's); the item then takes that zone, so the wall-clock time stays.
pub fn apply(doc: &mut Item, p: &ItemPatch, fallback_zone: &TimeZone) -> Result<(), ContentError> {
    use Kind::{Event, Habit, Note, Project, Task};
    let kind = doc.kind;

    if let Some(v) = &p.status {
        check_kind(kind, "status", &[Task])?;
        // `null` means the default.
        doc.status = Some(v.unwrap_or_default());
    }
    if let Some(v) = &p.priority {
        check_kind(kind, "priority", &[Task])?;
        doc.priority = *v;
    }
    if let Some(v) = &p.time_zone {
        check_kind(kind, "time_zone", &[Task, Event])?;
        doc.time_zone = match clean_text(v) {
            None => None,
            Some(name) => Some(zone(&name)?.1),
        };
    }
    // Times sent as instants become local time in the item's zone.
    if p.has_instants() && doc.time_zone.is_none() {
        doc.time_zone = fallback_zone.iana_name().map(str::to_owned);
    }
    let item_zone = match doc.time_zone.as_deref() {
        Some(name) => zone(name)?.0,
        None => fallback_zone.clone(),
    };
    if let Some(v) = &p.start {
        check_kind(kind, "start", &[Task, Event])?;
        doc.start = v.map(|t| t.resolve(&item_zone));
    }
    if let Some(v) = &p.due {
        check_kind(kind, "due", &[Task])?;
        doc.due = v.map(|t| t.resolve(&item_zone));
    }
    if let Some(v) = &p.duration {
        check_kind(kind, "duration", &[Event])?;
        if v.is_some_and(|d| d.nominal_seconds() > 366 * 86_400) {
            return Err(ContentError::invalid("invalid_duration", "`duration` can be at most P366D."));
        }
        doc.duration = *v;
    }
    if let Some(v) = &p.estimated_duration {
        check_kind(kind, "estimated_duration", &[Task])?;
        if v.is_some_and(|d| !(60..=7 * 86_400).contains(&d.nominal_seconds())) {
            return Err(ContentError::invalid(
                "invalid_duration",
                "`estimated_duration` must be from PT1M to P7D (one week).",
            ));
        }
        doc.estimated_duration = *v;
    }
    if let Some(v) = &p.parent_id {
        check_kind(kind, "parent_id", &[Task])?;
        doc.parent_id = *v;
    }
    if let Some(v) = &p.location {
        check_kind(kind, "location", &[Event])?;
        doc.location = clean_text(v);
    }
    if let Some(v) = &p.recurrence_rule {
        check_kind(kind, "recurrence_rule", &[Task, Event, Habit])?;
        // Stored in canonical form, so it reads the same in every calendar.
        doc.recurrence_rule = match clean_text(v) {
            None => None,
            Some(text) => Some(
                text.parse::<Rule>()
                    .map_err(|e| {
                        ContentError::invalid(
                            "invalid_recurrence_rule",
                            format!("`recurrence_rule` must be an RRULE like `FREQ=WEEKLY;BYDAY=MO`: {e}"),
                        )
                    })?
                    .to_string(),
            ),
        };
    }
    if let Some(v) = &p.recurrence_from {
        check_kind(kind, "recurrence_from", &[Task])?;
        doc.recurrence_from = *v;
    }
    if let Some(v) = &p.excluded_recurrence_ids {
        check_kind(kind, "excluded_recurrence_ids", &[Event])?;
        doc.excluded_recurrence_ids = sorted(v);
    }
    if let Some(v) = &p.recurrence_dates {
        check_kind(kind, "recurrence_dates", &[Event])?;
        doc.recurrence_dates = sorted(v);
    }
    if let Some(v) = &p.times {
        check_kind(kind, "times", &[Habit])?;
        if v.is_some_and(|t| !(1..=31).contains(&t)) {
            return Err(ContentError::invalid("invalid_habit", "`times` must be between 1 and 31."));
        }
        doc.times = *v;
    }
    if let Some(v) = &p.period {
        check_kind(kind, "period", &[Habit])?;
        doc.period = *v;
    }
    if let Some(v) = &p.goal {
        check_kind(kind, "goal", &[Habit])?;
        if v.is_some_and(|g| !(1..=1_000_000).contains(&g)) {
            return Err(ContentError::invalid("invalid_habit", "`goal` must be between 1 and 1000000."));
        }
        doc.goal = *v;
    }
    if let Some(v) = &p.unit {
        check_kind(kind, "unit", &[Habit])?;
        doc.unit = clean_text(v);
    }
    if let Some(v) = p.starts_on {
        check_kind(kind, "starts_on", &[Habit])?;
        doc.starts_on = Some(v);
    }
    if let Some(v) = p.archived {
        check_kind(kind, "archived", &[Habit])?;
        doc.archived = v;
    }
    if let Some(v) = &p.section {
        check_kind(kind, "section", &[Task, Event, Note, Habit])?;
        doc.section = clean_text(v);
    }
    if let Some(v) = &p.color {
        check_kind(kind, "color", &[Project])?;
        let color = clean_text(v);
        let valid = |c: &str| c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|ch| ch.is_ascii_hexdigit());
        if color.as_deref().is_some_and(|c| !valid(c)) {
            return Err(ContentError::invalid("invalid_color", "`color` must look like `#E44232`."));
        }
        doc.color = color;
    }
    if let Some(v) = &p.completed_at {
        check_kind(kind, "completed_at", &[Task])?;
        doc.completed_at = *v;
    }
    // Completing a task stamps it; reopening clears the stamp. An explicit
    // `completed_at` in the same request wins.
    if p.status.is_some() && p.completed_at.is_none() {
        match doc.status.unwrap_or_default() {
            Status::Done | Status::Cancelled if doc.completed_at.is_none() => doc.completed_at = Some(super::now()),
            Status::Todo => doc.completed_at = None,
            _ => {}
        }
    }
    if let Some(tags) = &p.tags {
        let mut clean: Vec<String> = Vec::new();
        for tag in tags {
            let tag = tag.trim().trim_start_matches('#').trim();
            if !tag.is_empty() && !clean.iter().any(|t| t == tag) {
                clean.push(tag.to_owned());
            }
        }
        doc.tags = clean;
    }
    if let Some(sections) = &p.sections {
        check_kind(kind, "sections", &[Project])?;
        let mut clean: Vec<String> = Vec::new();
        for s in sections {
            let s = s.trim();
            if !s.is_empty() && !clean.iter().any(|c| c == s) {
                clean.push(s.to_owned());
            }
        }
        doc.sections = clean;
    }
    if let Some(extra) = &p.extra {
        for (key, value) in extra {
            if KNOWN_PROPERTIES.contains(&key.as_str()) {
                return Err(ContentError::invalid(
                    "reserved_property",
                    format!("`{key}` is a built-in property; set it directly, not in `extra`."),
                ));
            }
            if value.is_null() {
                doc.extra.remove(key.as_str());
            } else {
                doc.extra.insert(key.clone(), value.clone());
            }
        }
    }
    if let Some(body) = &p.body {
        doc.body = Some(body.clone());
    }
    Ok(())
}

/// Trim; blank becomes `None`.
fn clean_text(v: &Option<String>) -> Option<String> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(json: serde_json::Value) -> ItemPatch {
        serde_json::from_value(json).unwrap()
    }

    fn apply_utc(doc: &mut Item, p: &ItemPatch) -> Result<(), ContentError> {
        apply(doc, p, &TimeZone::UTC)
    }

    #[test]
    fn fields_and_drop_field_cover_every_field() {
        let all = patch(serde_json::json!({
            "title": "t", "body": "b", "space_id": "0193a1f2-7c4e-7b3a-9d10-5f2e8c1a4b6d", "project_id": null,
            "parent_id": null, "section": "s", "status": "done", "priority": "low", "start": null, "due": null,
            "time_zone": null, "duration": null, "estimated_duration": null, "completed_at": null, "location": null,
            "recurrence_rule": null, "recurrence_from": null, "excluded_recurrence_ids": [], "recurrence_dates": [],
            "times": null, "period": null, "goal": null, "unit": null, "starts_on": "2026-12-14", "archived": false,
            "color": null, "sections": [], "tags": [], "extra": {}
        }));
        assert_eq!(all.fields(), FIELDS);
        let mut emptied = all.clone();
        for field in FIELDS {
            emptied.drop_field(field);
        }
        assert!(emptied.fields().is_empty());
        let status_only = patch(serde_json::json!({ "status": "done" }));
        assert_eq!(status_only.fields(), ["status", "completed_at"]);
    }

    fn new(kind: Kind) -> Item {
        Item::new(uuid::Uuid::now_v7(), kind, uuid::Uuid::now_v7())
    }

    #[test]
    fn null_clears_and_absent_keeps() {
        let mut doc = new(Kind::Task);
        apply_utc(&mut doc, &patch(serde_json::json!({ "due": "2026-12-05", "priority": "high" }))).unwrap();
        apply_utc(&mut doc, &patch(serde_json::json!({ "due": null }))).unwrap();
        assert_eq!(doc.due, None);
        assert_eq!(doc.priority, Some(Priority::High));
    }

    #[test]
    fn instants_become_local_time_in_the_items_zone() {
        let berlin = TimeZone::get("Europe/Berlin").unwrap();
        let mut doc = new(Kind::Event);
        apply(&mut doc, &patch(serde_json::json!({ "start": "2026-12-05T08:00:00Z" })), &berlin).unwrap();
        assert_eq!(doc.start.unwrap().to_string(), "2026-12-05T09:00:00");
        assert_eq!(doc.time_zone.as_deref(), Some("Europe/Berlin"), "takes the user's zone");
        let mut doc = new(Kind::Event);
        let p = patch(serde_json::json!({ "start": "2026-12-05T08:00:00Z", "time_zone": "america/new_york" }));
        apply(&mut doc, &p, &berlin).unwrap();
        assert_eq!(doc.start.unwrap().to_string(), "2026-12-05T03:00:00");
        assert_eq!(doc.time_zone.as_deref(), Some("America/New_York"), "canonical name");
    }

    #[test]
    fn completing_stamps_and_reopening_clears() {
        let mut doc = new(Kind::Task);
        apply_utc(&mut doc, &patch(serde_json::json!({ "status": "done" }))).unwrap();
        assert!(doc.completed_at.is_some());
        apply_utc(&mut doc, &patch(serde_json::json!({ "status": "todo" }))).unwrap();
        assert_eq!(doc.completed_at, None);
    }

    #[test]
    fn rejects_fields_for_the_wrong_kind() {
        let mut note = new(Kind::Note);
        let err = apply_utc(&mut note, &patch(serde_json::json!({ "due": "2026-12-05" }))).unwrap_err();
        assert!(matches!(err, ContentError::Invalid { code: "field_not_allowed", .. }));
    }

    #[test]
    fn extra_merges_and_protects_builtins() {
        let mut doc = new(Kind::Note);
        apply_utc(&mut doc, &patch(serde_json::json!({ "extra": { "mood": "great", "rating": 5 } }))).unwrap();
        apply_utc(&mut doc, &patch(serde_json::json!({ "extra": { "mood": null } }))).unwrap();
        assert_eq!(doc.extra.len(), 1);
        assert!(apply_utc(&mut doc, &patch(serde_json::json!({ "extra": { "due": "x" } }))).is_err());
    }

    #[test]
    fn bad_values_fail_to_deserialize() {
        assert!(serde_json::from_value::<ItemPatch>(serde_json::json!({ "due": "tomorrow" })).is_err());
        assert!(serde_json::from_value::<ItemPatch>(serde_json::json!({ "priority": "p1" })).is_err());
        assert!(serde_json::from_value::<ItemPatch>(serde_json::json!({ "kind": "task" })).is_err());
        assert!(serde_json::from_value::<ItemPatch>(serde_json::json!({ "duration": "90 minutes" })).is_err());
    }
}
