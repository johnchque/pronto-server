//! The five resources (`Project`, `Task`, `Event`, `Note`, `Habit`) as the
//! API shows them, and their create/update bodies. Each has its own type so
//! generated clients get exact types: a `Task` has `status` and `due`, an
//! `Event` has a required `start`, a `Note` has neither.
//!
//! All five are stored the same way (see `content::Item`); these types are
//! only the API's view of them.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::model::{Duration, Kind, Period, Priority, RepeatFrom, Status, TimeInput, When};

use crate::content::Item;
use crate::content::patch::{ItemPatch, Nullable, nullable};
use crate::content::store::{Checkin, CheckinState};

/// A resource type the API serves. `build` turns a stored item of `KIND`
/// into the API representation.
pub trait Resource: Serialize + Send + 'static {
    const KIND: Kind;
    fn build(item: Item) -> Self;
}

/// Declares a response type with the fields every resource shares, plus its
/// own. (A macro rather than `#[serde(flatten)]`, so the OpenAPI schema is
/// one flat object instead of an `allOf`, which client generators handle
/// better.)
macro_rules! resource {
    (
        $(#[$doc:meta])*
        $name:ident: $kind:expr,
        { $( $(#[$fdoc:meta])* $field:ident : $ty:ty = |$item:ident| $value:expr ),* $(,)? }
    ) => {
        $(#[$doc])*
        #[derive(Debug, Serialize, ToSchema)]
        pub struct $name {
            pub id: Uuid,
            /// The space it lives in (see `GET /me`).
            pub space_id: Uuid,
            pub title: String,
            $( $(#[$fdoc])* pub $field: $ty, )*
            pub tags: Vec<String>,
            /// Your own properties (e.g. extra frontmatter from your files),
            /// kept as-is.
            #[schema(value_type = Object)]
            pub extra: Map<String, Value>,
            #[schema(value_type = String, format = DateTime)]
            pub created_at: Timestamp,
            #[schema(value_type = String, format = DateTime)]
            pub updated_at: Timestamp,
            /// Changes on every write. Send it back as `If-Match` so you never
            /// overwrite an edit you haven't seen.
            pub etag: String,
            /// The Markdown body. Included for single items, and in lists
            /// with `include=body`.
            #[serde(skip_serializing_if = "Option::is_none")]
            pub body: Option<String>,
        }

        impl Resource for $name {
            const KIND: Kind = $kind;

            fn build(item: Item) -> Self {
                $( let $field = { let $item = &item; $value }; )*
                Self {
                    id: item.id,
                    space_id: item.space_id,
                    title: item.title,
                    $( $field, )*
                    tags: item.tags,
                    extra: item.extra,
                    created_at: item.created_at,
                    updated_at: item.updated_at,
                    etag: item.etag,
                    body: item.body,
                }
            }
        }
    };
}

resource!(
    /// A project. Its body is the project's overview.
    Project: Kind::Project,
    {
        /// The project this one is nested in, if any.
        project_id: Option<Uuid> = |i| i.project_id,
        color: Option<String> = |i| i.color.clone(),
        /// Section names, in display order.
        sections: Vec<String> = |i| i.sections.clone(),
    }
);

resource!(
    /// Something to do (iCalendar `VTODO`).
    Task: Kind::Task,
    {
        project_id: Option<Uuid> = |i| i.project_id,
        /// The parent task, for subtasks.
        parent_id: Option<Uuid> = |i| i.parent_id,
        section: Option<String> = |i| i.section.clone(),
        status: Status = |i| i.status.unwrap_or_default(),
        priority: Option<Priority> = |i| i.priority,
        /// When you plan to do it (iCal `DTSTART`). A task shows up on this
        /// day, else on `due`.
        start: Option<When> = |i| i.start,
        /// The deadline (iCal `DUE`).
        due: Option<When> = |i| i.due,
        /// IANA zone `start` and `due` are in; `null`: floating (the same
        /// wall-clock time anywhere).
        time_zone: Option<String> = |i| i.time_zone.clone(),
        /// How long the work takes (ISO 8601, PT1M–P7D). With a `start` time
        /// it's a block on the calendar. `null`: not set (apps pick their own
        /// default, e.g. 15 minutes).
        estimated_duration: Option<Duration> = |i| i.estimated_duration,
        /// When it was done or cancelled.
        #[schema(value_type = Option<String>, format = DateTime)]
        completed_at: Option<Timestamp> = |i| i.completed_at,
        /// Repeats it: iCalendar RRULE, e.g. `FREQ=WEEKLY;BYDAY=MO`.
        recurrence_rule: Option<String> = |i| i.recurrence_rule.clone(),
        /// What the next date counts from: `schedule` or `completion`.
        recurrence_from: Option<RepeatFrom> =
            |i| i.recurrence_rule.as_ref().map(|_| i.recurrence_from.unwrap_or_default()),
        /// For a repeating task: the rule date this open task stands for.
        /// Moving `start`/`due` moves only this occurrence; completing it
        /// moves the task to the next one.
        recurrence_id: Option<When> = |i| i.recurrence_id,
        /// iCalendar `UID` (the `id` unless it came from elsewhere).
        uid: String = |i| i.uid.clone().unwrap_or_else(|| i.id.to_string()),
    }
);

resource!(
    /// Something that happens at a time (iCalendar `VEVENT`).
    Event: Kind::Event,
    {
        project_id: Option<Uuid> = |i| i.project_id,
        section: Option<String> = |i| i.section.clone(),
        /// A date for all-day events, else a local time (iCal `DTSTART`).
        start: When = |i| i.start.expect("the database guarantees events have a start"),
        /// How long (ISO 8601, e.g. `PT1H`; all-day: `P1D` per day). The
        /// end is `start + duration`, exclusive.
        duration: Duration = |i| crate::content::dates::event_duration(i),
        /// IANA zone `start` is in; `null`: floating.
        time_zone: Option<String> = |i| i.time_zone.clone(),
        location: Option<String> = |i| i.location.clone(),
        /// Repeats it: iCalendar RRULE. In date-range lists, a series shows
        /// once per occurrence (with `recurrence_id` set).
        recurrence_rule: Option<String> = |i| i.recurrence_rule.clone(),
        /// Series: occurrences that don't happen, by original start (iCal
        /// `EXDATE`).
        excluded_recurrence_ids: Vec<When> = |i| i.excluded_recurrence_ids.clone(),
        /// Series: extra one-off occurrences (iCal `RDATE`).
        recurrence_dates: Vec<When> = |i| i.recurrence_dates.clone(),
        /// An override: the series it changes one occurrence of.
        series_id: Option<Uuid> = |i| i.series_id,
        /// The original start of this occurrence (iCal `RECURRENCE-ID`): on
        /// an override, the one it replaces; on an entry of an expanded
        /// series, which occurrence it is. `null` for a plain event or a
        /// series as stored.
        recurrence_id: Option<When> = |i| i.recurrence_id,
        /// iCalendar `UID` (the `id` unless it came from elsewhere).
        uid: String = |i| i.uid.clone().unwrap_or_else(|| i.id.to_string()),
    }
);

resource!(
    /// A document: meeting notes, references, anything to keep.
    Note: Kind::Note,
    {
        project_id: Option<Uuid> = |i| i.project_id,
        section: Option<String> = |i| i.section.clone(),
    }
);

resource!(
    /// Something to do regularly, tracked day by day with check-ins.
    Habit: Kind::Habit,
    {
        project_id: Option<Uuid> = |i| i.project_id,
        section: Option<String> = |i| i.section.clone(),
        /// "On certain days": an iCalendar RRULE, e.g.
        /// `FREQ=WEEKLY;BYDAY=MO,WE,FR`. `null` when `times` is set.
        recurrence_rule: Option<String> = |i| i.recurrence_rule.clone(),
        /// "`times` per `period`" (e.g. 3 a week), on any days. `null` when
        /// `recurrence_rule` is set.
        times: Option<u32> = |i| i.times,
        period: Option<Period> = |i| i.period,
        /// An amount per day (e.g. 8); a day is done when a check-in reaches
        /// it. `null`: simply done or not.
        goal: Option<u32> = |i| i.goal,
        /// The goal's unit, e.g. `glasses`.
        unit: Option<String> = |i| i.unit.clone(),
        /// The first day it counts.
        #[schema(value_type = String, format = Date)]
        starts_on: jiff::civil::Date = |i| i.starts_on.expect("the database guarantees habits have a start"),
        /// Paused or finished: kept with its history, never due.
        archived: bool = |i| i.archived,
    }
);

/// Any of the five, tagged with `kind`. Used where kinds are mixed (search).
#[derive(Debug, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum AnyItem {
    Project(Project),
    Task(Task),
    Event(Event),
    Note(Note),
    Habit(Habit),
}

impl AnyItem {
    pub fn id(&self) -> Uuid {
        match self {
            Self::Project(p) => p.id,
            Self::Task(t) => t.id,
            Self::Event(e) => e.id,
            Self::Note(n) => n.id,
            Self::Habit(h) => h.id,
        }
    }

    pub fn build(item: Item) -> Self {
        match item.kind {
            Kind::Project => Self::Project(Project::build(item)),
            Kind::Task => Self::Task(Task::build(item)),
            Kind::Event => Self::Event(Event::build(item)),
            Kind::Note => Self::Note(Note::build(item)),
            Kind::Habit => Self::Habit(Habit::build(item)),
        }
    }
}

/// Declares the create and update bodies of a resource. Updates follow JSON
/// Merge Patch: absent = keep, `null` = clear. Unknown fields are rejected,
/// so a typo (or a field of another kind) is an error, not silently ignored.
macro_rules! write_bodies {
    (
        $create:ident, $patch:ident,
        nullable { $( $(#[$ndoc:meta])* $nfield:ident : $nty:ty ),* $(,)? }
        plain { $( $(#[$pdoc:meta])* $pfield:ident : $pty:ty ),* $(,)? }
        create_only { $( $(#[$cdoc:meta])* $cfield:ident : $cty:ty ),* $(,)? }
        update_only { $( $(#[$udoc:meta])* $ufield:ident : $uty:ty ),* $(,)? }
    ) => {
        #[derive(Debug, Deserialize, ToSchema)]
        #[serde(deny_unknown_fields)]
        pub struct $create {
            pub title: String,
            /// Defaults to the project's space, else your personal space.
            pub space_id: Option<Uuid>,
            /// Markdown.
            pub body: Option<String>,
            $(
                $(#[$ndoc])*
                #[serde(default, deserialize_with = "nullable")]
                #[schema(value_type = Option<$nty>)]
                pub $nfield: Nullable<$nty>,
            )*
            $( $(#[$pdoc])* pub $pfield: $pty, )*
            $( $(#[$cdoc])* pub $cfield: Option<$cty>, )*
            pub tags: Option<Vec<String>>,
            /// Your own properties.
            #[schema(value_type = Option<Object>)]
            pub extra: Option<Map<String, Value>>,
        }

        #[derive(Debug, Default, Deserialize, ToSchema)]
        #[serde(deny_unknown_fields)]
        pub struct $patch {
            pub title: Option<String>,
            /// Move it, with everything under it, to another of your spaces.
            /// Needs a role that can delete in its current space (moving out
            /// removes it for the others there). Something inside a project or
            /// under a task moves with it, unless this change also sets
            /// `project_id`/`parent_id` to null.
            pub space_id: Option<Uuid>,
            /// Markdown; replaces the whole body.
            pub body: Option<String>,
            $(
                $(#[$ndoc])*
                #[serde(default, deserialize_with = "nullable")]
                #[schema(value_type = Option<$nty>)]
                pub $nfield: Nullable<$nty>,
            )*
            $( $(#[$pdoc])* pub $pfield: $pty, )*
            $( $(#[$udoc])* pub $ufield: Option<$uty>, )*
            pub tags: Option<Vec<String>>,
            /// Merged key by key; `null` removes a key.
            #[schema(value_type = Option<Object>)]
            pub extra: Option<Map<String, Value>>,
        }

        impl $create {
            /// The target space (if given) and the fields to set.
            pub fn into_parts(self) -> (Option<Uuid>, ItemPatch) {
                let patch = ItemPatch {
                    title: Some(self.title),
                    body: self.body,
                    $( $nfield: self.$nfield, )*
                    $( $pfield: self.$pfield, )*
                    $( $cfield: self.$cfield, )*
                    tags: self.tags,
                    extra: self.extra,
                    ..ItemPatch::default()
                };
                (self.space_id, patch)
            }
        }

        impl From<$patch> for ItemPatch {
            fn from(p: $patch) -> Self {
                ItemPatch {
                    title: p.title,
                    space_id: p.space_id,
                    body: p.body,
                    $( $nfield: p.$nfield, )*
                    $( $pfield: p.$pfield, )*
                    $( $ufield: p.$ufield, )*
                    tags: p.tags,
                    extra: p.extra,
                    ..ItemPatch::default()
                }
            }
        }
    };
}

write_bodies!(CreateProject, ProjectPatch,
    nullable {
        /// Nest inside this project; `null` moves it to the top level.
        project_id: Uuid,
        /// `#RRGGBB`.
        color: String,
    }
    plain {
        /// Section names, in display order.
        sections: Option<Vec<String>>,
    }
    create_only {}
    update_only {}
);

write_bodies!(CreateTask, TaskPatch,
    nullable {
        /// `null` moves it out of its project (to the Inbox).
        project_id: Uuid,
        /// Makes it a subtask. Without `project_id`, it joins the parent's project.
        parent_id: Uuid,
        section: String,
        /// Setting `done` or `cancelled` stamps `completed_at`; `todo` clears it.
        status: Status,
        priority: Priority,
        /// When you plan to do it.
        start: TimeInput,
        /// The deadline.
        due: TimeInput,
        /// IANA zone for `start` and `due`; `null`: floating. Times sent as
        /// instants without it use your `time_zone` setting (else UTC).
        time_zone: String,
        /// ISO 8601, PT1M–P7D.
        estimated_duration: Duration,
        /// Repeats it (iCalendar RRULE, e.g. `FREQ=WEEKLY;BYDAY=MO`). Needs
        /// `start` or `due`. Stored in canonical form.
        recurrence_rule: String,
        /// `schedule` (default): the next date follows the rule.
        /// `completion`: counted from the day it was last done (only
        /// `FREQ` and `INTERVAL` count, e.g. `FREQ=DAILY;INTERVAL=3`).
        recurrence_from: RepeatFrom,
    }
    plain {
        /// When it was done (an RFC 3339 instant); set by the server when
        /// `status` changes, unless sent too.
        #[serde(default, deserialize_with = "nullable")]
        #[schema(value_type = Option<String>, format = DateTime)]
        completed_at: Nullable<Timestamp>,
    }
    create_only {
        /// iCalendar `UID`, for items that come from another calendar.
        /// Default: the `id`.
        uid: String,
    }
    update_only {
        /// With `status` done or cancelled on a repeating task: the occurrence
        /// you complete or skip (the `recurrence_id` you have). Default: the
        /// current one. Send it from sync, so two devices completing the same
        /// occurrence move the task on once.
        recurrence_id: When,
    }
);

write_bodies!(CreateEvent, EventPatch,
    nullable {
        project_id: Uuid,
        section: String,
        /// Required when creating.
        start: TimeInput,
        /// ISO 8601. Default: `P1D` for all-day events, else zero.
        duration: Duration,
        /// IANA zone for `start`; `null`: floating. A `start` sent as an
        /// instant without it uses your `time_zone` setting (else UTC).
        time_zone: String,
        location: String,
        /// Repeats it (iCalendar RRULE). Stored in canonical form.
        recurrence_rule: String,
    }
    plain {
        /// Occurrences of the series that don't happen (their original
        /// starts). Replaces the list.
        excluded_recurrence_ids: Option<Vec<When>>,
        /// Extra one-off occurrences. Replaces the list.
        recurrence_dates: Option<Vec<When>>,
    }
    create_only {
        /// Makes this event the override of one occurrence of that series
        /// (a repeating event in the same space); needs `recurrence_id`.
        series_id: Uuid,
        /// With `series_id`: the original start of the occurrence this event
        /// replaces. Delete the override to bring the original back.
        recurrence_id: When,
        /// iCalendar `UID`, for events that come from another calendar.
        /// Default: the `id`.
        uid: String,
    }
    update_only {}
);

write_bodies!(CreateNote, NotePatch,
    nullable {
        project_id: Uuid,
        section: String,
    }
    plain {}
    create_only {}
    update_only {}
);

write_bodies!(CreateHabit, HabitPatch,
    nullable {
        project_id: Uuid,
        section: String,
        /// "On certain days" (an RRULE). A new habit with no schedule is
        /// daily. Clear it (`null`) when switching to `times`.
        recurrence_rule: String,
        /// 1–7 a week, 1–31 a month; with `period`.
        times: u32,
        period: Period,
        /// 1–1000000.
        goal: u32,
        unit: String,
    }
    plain {
        /// Default: today (send the user's today).
        #[schema(value_type = Option<String>, format = Date)]
        starts_on: Option<jiff::civil::Date>,
        archived: Option<bool>,
    }
    create_only {}
    update_only {}
);

/// One completion or skip of a repeating task (later also habit check-ins).
#[derive(Debug, Serialize, ToSchema)]
pub struct CheckinView {
    /// Stable: a UUIDv5 of the item id and day, the same on every device.
    pub id: Uuid,
    pub item_id: Uuid,
    /// The occurrence (day) it counts for, e.g. `2026-12-14`.
    #[schema(value_type = String, format = Date)]
    pub day: jiff::civil::Date,
    pub state: CheckinState,
    pub amount: Option<i32>,
    pub note: Option<String>,
    /// Who did it (in a shared space, it can be anyone in it).
    pub by_user: Option<Uuid>,
    /// When it was recorded.
    #[schema(value_type = String, format = DateTime)]
    pub recorded_at: Timestamp,
}

impl From<Checkin> for CheckinView {
    fn from(c: Checkin) -> Self {
        Self {
            id: c.id,
            item_id: c.item_id,
            day: c.day,
            state: c.state,
            amount: c.amount,
            note: c.note,
            by_user: c.by_user,
            recorded_at: c.at,
        }
    }
}
