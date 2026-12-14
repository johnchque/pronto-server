//! Pronto's data model: the kinds of item and the values their fields take.
//! Used by the API, the database and the Markdown format alike.

pub mod duration;
pub mod recurrence;
pub mod when;

pub use duration::Duration;
pub use when::{TimeInput, When};

/// The five kinds of item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Kind {
    Project,
    Task,
    Event,
    /// Any other Markdown, including files without frontmatter.
    #[default]
    Note,
    /// Something to do regularly, tracked day by day (check-ins).
    Habit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Status {
    #[default]
    Todo,
    Done,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Priority {
    Low,
    Medium,
    High,
    Urgent,
}

macro_rules! keyword_enum {
    // An optional description for the OpenAPI schema: `"…" Role { … }`.
    ($ty:ty { $($variant:ident => $text:literal),+ $(,)? }) => {
        keyword_enum!("" $ty { $($variant => $text),+ });
    };
    ($doc:literal $ty:ty { $($variant:ident => $text:literal),+ $(,)? }) => {
        impl $ty {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
        }
        impl std::str::FromStr for $ty {
            type Err = ();
            fn from_str(s: &str) -> Result<Self, ()> {
                match s.trim().to_ascii_lowercase().as_str() {
                    $($text => Ok(Self::$variant),)+
                    _ => Err(()),
                }
            }
        }
        impl std::fmt::Display for $ty {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
        impl serde::Serialize for $ty {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }
        impl utoipa::PartialSchema for $ty {
            fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
                utoipa::openapi::schema::ObjectBuilder::new()
                    .schema_type(utoipa::openapi::schema::Type::String)
                    .enum_values(Some([$($text),+]))
                    .description((!$doc.is_empty()).then_some($doc))
                    .into()
            }
        }
        impl utoipa::ToSchema for $ty {
            fn name() -> std::borrow::Cow<'static, str> {
                std::borrow::Cow::Borrowed(stringify!($ty))
            }
        }
        /// For database columns (`#[sqlx(try_from = "String")]`).
        impl TryFrom<String> for $ty {
            type Error = String;
            fn try_from(s: String) -> Result<Self, String> {
                s.parse().map_err(|()| format!("unknown {} {s:?}", stringify!($ty)))
            }
        }
        impl<'de> serde::Deserialize<'de> for $ty {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let s = String::deserialize(d)?;
                s.parse().map_err(|()| {
                    serde::de::Error::unknown_variant(&s, &[$($text),+])
                })
            }
        }
    };
}

/// Declares how a keyword enum is written (`as_str`, parsing, serde, the
/// OpenAPI schema, database values). Every keyword enum uses it.
pub(crate) use keyword_enum;

keyword_enum!(Kind { Project => "project", Task => "task", Event => "event", Note => "note", Habit => "habit" });
keyword_enum!(Status { Todo => "todo", Done => "done", Cancelled => "cancelled" });
keyword_enum!(Priority { Low => "low", Medium => "medium", High => "high", Urgent => "urgent" });

/// What a repeating task's next date counts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RepeatFrom {
    /// The fixed schedule (`recurrence_rule`, an RRULE).
    #[default]
    Schedule,
    /// The day it was last completed (`FREQ` and `INTERVAL` only).
    Completion,
}

keyword_enum!(RepeatFrom { Schedule => "schedule", Completion => "completion" });

/// The period of a "times per period" habit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Period {
    Week,
    Month,
}

keyword_enum!(Period { Week => "week", Month => "month" });

/// What a sync entry (and a change-log row) is: one of the kinds of item,
/// or a check-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncKind {
    Project,
    Task,
    Event,
    Note,
    Habit,
    Checkin,
}

keyword_enum!(
    "What a sync entry is: one of the five kinds of item, or a check-in."
    SyncKind {
        Project => "project",
        Task => "task",
        Event => "event",
        Note => "note",
        Habit => "habit",
        Checkin => "checkin",
    }
);

impl SyncKind {
    /// The kind of item, or `None` for a check-in.
    pub fn item_kind(self) -> Option<Kind> {
        Some(match self {
            SyncKind::Project => Kind::Project,
            SyncKind::Task => Kind::Task,
            SyncKind::Event => Kind::Event,
            SyncKind::Note => Kind::Note,
            SyncKind::Habit => Kind::Habit,
            SyncKind::Checkin => return None,
        })
    }
}

impl From<Kind> for SyncKind {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Project => SyncKind::Project,
            Kind::Task => SyncKind::Task,
            Kind::Event => SyncKind::Event,
            Kind::Note => SyncKind::Note,
            Kind::Habit => SyncKind::Habit,
        }
    }
}

/// A check-in: done, or skipped (a rest day; it doesn't break a streak).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckinState {
    Done,
    Skipped,
}

keyword_enum!("Done or skipped, for a check-in." CheckinState { Done => "done", Skipped => "skipped" });
