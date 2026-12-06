//! The four resources (`Project`, `Task`, `Event`, `Note`) as the API shows
//! them, and their create/update bodies. Each has its own type so generated
//! clients get exact types: a `Task` has `status` and `due`, an `Event` has a
//! required `start`, a `Note` has neither.
//!
//! All four are stored the same way (see `content::Item`); these types are
//! only the API's view of them.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::model::{Kind, Priority, Status, When};

use crate::content::Item;
use crate::content::patch::{ItemPatch, Nullable, nullable};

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
            pub created: Option<When>,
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
                    created: item.created,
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
    /// Something to do.
    Task: Kind::Task,
    {
        project_id: Option<Uuid> = |i| i.project_id,
        /// The parent task, for subtasks.
        parent_id: Option<Uuid> = |i| i.parent_id,
        section: Option<String> = |i| i.section.clone(),
        status: Status = |i| i.status.unwrap_or_default(),
        priority: Option<Priority> = |i| i.priority,
        /// Deadline.
        due: Option<When> = |i| i.due,
        /// When you plan to do it. A task shows up on this day, else on `due`.
        scheduled: Option<When> = |i| i.scheduled,
        /// How long it takes, in minutes (1–10080). With a `scheduled` time it's
        /// a block on the calendar; without one, an estimate. Missing: not set
        /// (apps pick their own default, e.g. 15).
        #[schema(minimum = 1, maximum = 10080)]
        duration_minutes: Option<u32> = |i| i.duration,
        /// When it was done or cancelled.
        completed: Option<When> = |i| i.completed,
        /// iCalendar RRULE, e.g. `FREQ=WEEKLY;BYDAY=MO`.
        repeat: Option<String> = |i| i.repeat.clone(),
    }
);

resource!(
    /// Something that happens at a time.
    Event: Kind::Event,
    {
        project_id: Option<Uuid> = |i| i.project_id,
        section: Option<String> = |i| i.section.clone(),
        /// A date for all-day events, else a time.
        start: When = |i| i.start.expect("the database guarantees events have a start"),
        /// Inclusive; missing means the same day as `start`.
        end: Option<When> = |i| i.end,
        /// IANA zone, e.g. `Europe/Berlin`. Missing: floating local time.
        timezone: Option<String> = |i| i.timezone.clone(),
        location: Option<String> = |i| i.location.clone(),
        /// iCalendar RRULE.
        repeat: Option<String> = |i| i.repeat.clone(),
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

/// Any of the four, tagged with `kind`. Used where kinds are mixed (search).
#[derive(Debug, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum AnyItem {
    Project(Project),
    Task(Task),
    Event(Event),
    Note(Note),
}

impl AnyItem {
    pub fn id(&self) -> Uuid {
        match self {
            Self::Project(p) => p.id,
            Self::Task(t) => t.id,
            Self::Event(e) => e.id,
            Self::Note(n) => n.id,
        }
    }

    pub fn build(item: Item) -> Self {
        match item.kind {
            Kind::Project => Self::Project(Project::build(item)),
            Kind::Task => Self::Task(Task::build(item)),
            Kind::Event => Self::Event(Event::build(item)),
            Kind::Note => Self::Note(Note::build(item)),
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
);

write_bodies!(CreateTask, TaskPatch,
    nullable {
        /// `null` moves it out of its project (to the Inbox).
        project_id: Uuid,
        /// Makes it a subtask. Without `project_id`, it joins the parent's project.
        parent_id: Uuid,
        section: String,
        /// Setting `done` or `cancelled` stamps `completed`; `todo` clears it.
        status: Status,
        priority: Priority,
        /// Deadline.
        due: When,
        /// When you plan to do it.
        scheduled: When,
        /// How long it takes, in minutes (1–10080).
        #[schema(minimum = 1, maximum = 10080)]
        duration_minutes: u32,
        completed: When,
        /// iCalendar RRULE, e.g. `FREQ=WEEKLY;BYDAY=MO`.
        repeat: String,
    }
    plain {}
);

write_bodies!(CreateEvent, EventPatch,
    nullable {
        project_id: Uuid,
        section: String,
        /// Required when creating.
        start: When,
        end: When,
        timezone: String,
        location: String,
        repeat: String,
    }
    plain {}
);

write_bodies!(CreateNote, NotePatch,
    nullable {
        project_id: Uuid,
        section: String,
    }
    plain {}
);
