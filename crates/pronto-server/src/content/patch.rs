//! Changes requested by clients, and how they apply to an item.
//!
//! PATCH semantics follow JSON Merge Patch: a field that is absent is left
//! alone, a field set to `null` is cleared, any other value replaces it.

use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::model::recurrence::Rule;
use jiff::civil::Date;

use crate::model::{Kind, Period, Priority, RepeatFrom, Status, When};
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
    #[serde(default, deserialize_with = "nullable")]
    pub due: Nullable<When>,
    #[serde(default, deserialize_with = "nullable")]
    pub scheduled: Nullable<When>,
    #[serde(default, deserialize_with = "nullable")]
    pub duration_minutes: Nullable<u32>,
    #[serde(default, deserialize_with = "nullable")]
    pub completed: Nullable<When>,
    #[serde(default, deserialize_with = "nullable")]
    pub start: Nullable<When>,
    #[serde(default, deserialize_with = "nullable")]
    pub end: Nullable<When>,
    #[serde(default, deserialize_with = "nullable")]
    pub timezone: Nullable<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub location: Nullable<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub repeat: Nullable<String>,
    /// Tasks: what the next date counts from.
    #[serde(default, deserialize_with = "nullable")]
    pub repeat_from: Nullable<RepeatFrom>,
    /// Events: occurrences of the series that don't happen (replaces the
    /// list).
    pub skip: Option<Vec<When>>,
    /// Tasks: with `status` done/cancelled, the occurrence being completed
    /// (default: the current one). Events, on create: the original start of
    /// the occurrence this override replaces (with `series_id`).
    pub occurrence: Option<When>,
    /// Events, on create: the series this event overrides one occurrence of.
    pub series_id: Option<Uuid>,
    /// Habits: "`times` per `period`" (instead of `repeat`).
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
    "due",
    "scheduled",
    "duration_minutes",
    "completed",
    "start",
    "end",
    "timezone",
    "location",
    "repeat",
    "repeat_from",
    "skip",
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
    /// `completed` (it stamps or clears it).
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
            ("due", self.due.is_some()),
            ("scheduled", self.scheduled.is_some()),
            ("duration_minutes", self.duration_minutes.is_some()),
            ("completed", self.completed.is_some() || self.status.is_some()),
            ("start", self.start.is_some()),
            ("end", self.end.is_some()),
            ("timezone", self.timezone.is_some()),
            ("location", self.location.is_some()),
            ("repeat", self.repeat.is_some()),
            ("repeat_from", self.repeat_from.is_some()),
            ("skip", self.skip.is_some()),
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
            "due" => self.due = None,
            "scheduled" => self.scheduled = None,
            "duration_minutes" => self.duration_minutes = None,
            "completed" => self.completed = None,
            "start" => self.start = None,
            "end" => self.end = None,
            "timezone" => self.timezone = None,
            "location" => self.location = None,
            "repeat" => self.repeat = None,
            "repeat_from" => self.repeat_from = None,
            "skip" => self.skip = None,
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
}

pub fn nullable<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Nullable<T>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

/// Which kinds a field applies to (see docs/VAULT_FORMAT.md).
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

/// Apply every field of `p` except `title`, `space_id` and `project_id`, which
/// the caller checks and sets (they depend on other items).
pub fn apply(doc: &mut Item, p: &ItemPatch) -> Result<(), ContentError> {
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
    if let Some(v) = &p.due {
        check_kind(kind, "due", &[Task])?;
        doc.due = *v;
    }
    if let Some(v) = &p.scheduled {
        check_kind(kind, "scheduled", &[Task])?;
        doc.scheduled = *v;
    }
    if let Some(v) = &p.duration_minutes {
        check_kind(kind, "duration_minutes", &[Task])?;
        if v.is_some_and(|m| !(1..=crate::model::duration::MAX_MINUTES).contains(&m)) {
            return Err(ContentError::invalid(
                "invalid_duration",
                "`duration_minutes` must be between 1 and 10080 (one week).",
            ));
        }
        doc.duration = *v;
    }
    if let Some(v) = &p.parent_id {
        check_kind(kind, "parent_id", &[Task])?;
        doc.parent_id = *v;
    }
    if let Some(v) = &p.start {
        check_kind(kind, "start", &[Event])?;
        doc.start = *v;
    }
    if let Some(v) = &p.end {
        check_kind(kind, "end", &[Event])?;
        doc.end = *v;
    }
    if let Some(v) = &p.timezone {
        check_kind(kind, "timezone", &[Event])?;
        doc.timezone = clean_text(v);
    }
    if let Some(v) = &p.location {
        check_kind(kind, "location", &[Event])?;
        doc.location = clean_text(v);
    }
    if let Some(v) = &p.repeat {
        check_kind(kind, "repeat", &[Task, Event, Habit])?;
        // Stored in canonical form, so it reads the same in every calendar.
        doc.repeat = match clean_text(v) {
            None => None,
            Some(text) => Some(
                text.parse::<Rule>()
                    .map_err(|e| {
                        ContentError::invalid(
                            "invalid_repeat",
                            format!("`repeat` must be an RRULE like `FREQ=WEEKLY;BYDAY=MO`: {e}"),
                        )
                    })?
                    .to_string(),
            ),
        };
    }
    if let Some(v) = &p.repeat_from {
        check_kind(kind, "repeat_from", &[Task])?;
        doc.repeat_from = *v;
    }
    if let Some(v) = &p.skip {
        check_kind(kind, "skip", &[Event])?;
        let mut skip = v.clone();
        skip.sort_by_key(ToString::to_string);
        skip.dedup();
        doc.skip = skip;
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
    if let Some(v) = &p.completed {
        check_kind(kind, "completed", &[Task])?;
        doc.completed = *v;
    }
    // Completing a task stamps it; reopening clears the stamp. An explicit
    // `completed` in the same request wins.
    if p.status.is_some() && p.completed.is_none() {
        match doc.status.unwrap_or_default() {
            Status::Done | Status::Cancelled if doc.completed.is_none() => doc.completed = Some(When::now()),
            Status::Todo => doc.completed = None,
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

    #[test]
    fn fields_and_drop_field_cover_every_field() {
        let all = patch(serde_json::json!({
            "title": "t", "body": "b", "space_id": "0193a1f2-7c4e-7b3a-9d10-5f2e8c1a4b6d", "project_id": null, "parent_id": null, "section": "s", "status": "done",
            "priority": "low", "due": null, "scheduled": null, "duration_minutes": null, "completed": null, "start": null, "end": null,
            "timezone": null, "location": null, "repeat": null, "repeat_from": null, "skip": [], "times": null, "period": null, "goal": null, "unit": null, "starts_on": "2026-12-14", "archived": false, "color": null, "sections": [], "tags": [], "extra": {}
        }));
        assert_eq!(all.fields(), FIELDS);
        let mut emptied = all.clone();
        for field in FIELDS {
            emptied.drop_field(field);
        }
        assert!(emptied.fields().is_empty());
        let status_only = patch(serde_json::json!({ "status": "done" }));
        assert_eq!(status_only.fields(), ["status", "completed"]);
    }

    fn new(kind: Kind) -> Item {
        Item::new(uuid::Uuid::now_v7(), kind, uuid::Uuid::now_v7())
    }

    #[test]
    fn null_clears_and_absent_keeps() {
        let mut doc = new(Kind::Task);
        apply(&mut doc, &patch(serde_json::json!({ "due": "2026-12-05", "priority": "high" }))).unwrap();
        apply(&mut doc, &patch(serde_json::json!({ "due": null }))).unwrap();
        assert_eq!(doc.due, None);
        assert_eq!(doc.priority, Some(Priority::High));
    }

    #[test]
    fn completing_stamps_and_reopening_clears() {
        let mut doc = new(Kind::Task);
        apply(&mut doc, &patch(serde_json::json!({ "status": "done" }))).unwrap();
        assert!(doc.completed.is_some());
        apply(&mut doc, &patch(serde_json::json!({ "status": "todo" }))).unwrap();
        assert_eq!(doc.completed, None);
    }

    #[test]
    fn rejects_fields_for_the_wrong_kind() {
        let mut note = new(Kind::Note);
        let err = apply(&mut note, &patch(serde_json::json!({ "due": "2026-12-05" }))).unwrap_err();
        assert!(matches!(err, ContentError::Invalid { code: "field_not_allowed", .. }));
    }

    #[test]
    fn extra_merges_and_protects_builtins() {
        let mut doc = new(Kind::Note);
        apply(&mut doc, &patch(serde_json::json!({ "extra": { "mood": "great", "rating": 5 } }))).unwrap();
        apply(&mut doc, &patch(serde_json::json!({ "extra": { "mood": null } }))).unwrap();
        assert_eq!(doc.extra.len(), 1);
        assert!(apply(&mut doc, &patch(serde_json::json!({ "extra": { "due": "x" } }))).is_err());
    }

    #[test]
    fn bad_values_fail_to_deserialize() {
        assert!(serde_json::from_value::<ItemPatch>(serde_json::json!({ "due": "tomorrow" })).is_err());
        assert!(serde_json::from_value::<ItemPatch>(serde_json::json!({ "priority": "p1" })).is_err());
        assert!(serde_json::from_value::<ItemPatch>(serde_json::json!({ "kind": "task" })).is_err());
    }
}
