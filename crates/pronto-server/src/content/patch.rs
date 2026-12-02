//! Changes requested by clients, and how they apply to a document.
//!
//! PATCH semantics follow JSON Merge Patch: a field that is absent is left
//! alone, a field set to `null` is cleared, any other value replaces it.

use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};
use uuid::Uuid;

use pronto_vault::{Document, KNOWN_PROPERTIES, Kind, Priority, Status, When};

use super::ContentError;

/// `Some(None)` = explicitly `null`; `None` = absent.
type Nullable<T> = Option<Option<T>>;

#[derive(Debug, Default, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemPatch {
    pub title: Option<String>,
    pub body: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<Uuid>)]
    pub project_id: Nullable<Uuid>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<Uuid>)]
    pub parent_id: Nullable<Uuid>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<Status>)]
    pub status: Nullable<Status>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<Priority>)]
    pub priority: Nullable<Priority>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<When>)]
    pub due: Nullable<When>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<When>)]
    pub scheduled: Nullable<When>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<When>)]
    pub completed: Nullable<When>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<When>)]
    pub start: Nullable<When>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<When>)]
    pub end: Nullable<When>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub timezone: Nullable<String>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub location: Nullable<String>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub repeat: Nullable<String>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub section: Nullable<String>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub color: Nullable<String>,
    pub tags: Option<Vec<String>>,
    /// Projects: section names, in display order.
    pub sections: Option<Vec<String>>,
    /// Your own properties. Merged key by key; `null` removes a key.
    #[schema(value_type = Option<Object>)]
    pub extra: Option<Map<String, Value>>,
}

fn nullable<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Nullable<T>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

/// Which kinds a property applies to (see docs/VAULT_FORMAT.md).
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

/// Apply every field of `p` except `title` and `project_id` (those decide the
/// file's name and location, which the caller handles).
pub fn apply(doc: &mut Document, p: &ItemPatch) -> Result<(), ContentError> {
    use Kind::{Event, Note, Project, Task};
    let kind = doc.kind;

    if let Some(v) = &p.status {
        check_kind(kind, "status", &[Task])?;
        doc.status = *v;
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
    if let Some(v) = &p.parent_id {
        check_kind(kind, "parent_id", &[Task])?;
        doc.parent = *v;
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
        check_kind(kind, "repeat", &[Task, Event])?;
        let rule = clean_text(v);
        if rule.as_deref().is_some_and(|r| !r.to_ascii_uppercase().contains("FREQ=")) {
            return Err(ContentError::invalid(
                "invalid_repeat",
                "`repeat` must be an RRULE like `FREQ=WEEKLY;BYDAY=MO`.",
            ));
        }
        doc.repeat = rule;
    }
    if let Some(v) = &p.section {
        check_kind(kind, "section", &[Task, Event, Note])?;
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
        match doc.status() {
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
                let yaml =
                    serde_yaml::to_value(value).map_err(|e| ContentError::invalid("invalid_extra", e.to_string()))?;
                doc.extra.insert(key.as_str().into(), yaml);
            }
        }
    }
    if let Some(body) = &p.body {
        doc.body = body.clone();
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
    fn null_clears_and_absent_keeps() {
        let mut doc = Document::new(Kind::Task);
        apply(&mut doc, &patch(serde_json::json!({ "due": "2026-12-05", "priority": "high" }))).unwrap();
        apply(&mut doc, &patch(serde_json::json!({ "due": null }))).unwrap();
        assert_eq!(doc.due, None);
        assert_eq!(doc.priority, Some(Priority::High));
    }

    #[test]
    fn completing_stamps_and_reopening_clears() {
        let mut doc = Document::new(Kind::Task);
        apply(&mut doc, &patch(serde_json::json!({ "status": "done" }))).unwrap();
        assert!(doc.completed.is_some());
        apply(&mut doc, &patch(serde_json::json!({ "status": "todo" }))).unwrap();
        assert_eq!(doc.completed, None);
    }

    #[test]
    fn rejects_fields_for_the_wrong_kind() {
        let mut note = Document::new(Kind::Note);
        let err = apply(&mut note, &patch(serde_json::json!({ "due": "2026-12-05" }))).unwrap_err();
        assert!(matches!(err, ContentError::Invalid { code: "field_not_allowed", .. }));
    }

    #[test]
    fn extra_merges_and_protects_builtins() {
        let mut doc = Document::new(Kind::Note);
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
