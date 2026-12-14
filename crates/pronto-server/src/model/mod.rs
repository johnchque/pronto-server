//! Pronto's data model: the kinds of item and the values their fields take.
//! Used by the API, the database and the Markdown format alike.

pub mod duration;
pub mod recurrence;
pub mod when;

use std::fmt;
use std::str::FromStr;

pub use when::When;

/// The four kinds of item.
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
    ($ty:ty { $($variant:ident => $text:literal),+ $(,)? }) => {
        impl $ty {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
        }
        impl FromStr for $ty {
            type Err = ();
            fn from_str(s: &str) -> Result<Self, ()> {
                match s.trim().to_ascii_lowercase().as_str() {
                    $($text => Ok(Self::$variant),)+
                    _ => Err(()),
                }
            }
        }
        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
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
                    .into()
            }
        }
        impl utoipa::ToSchema for $ty {
            fn name() -> std::borrow::Cow<'static, str> {
                std::borrow::Cow::Borrowed(stringify!($ty))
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

keyword_enum!(Kind { Project => "project", Task => "task", Event => "event", Note => "note", Habit => "habit" });
keyword_enum!(Status { Todo => "todo", Done => "done", Cancelled => "cancelled" });
keyword_enum!(Priority { Low => "low", Medium => "medium", High => "high", Urgent => "urgent" });

/// What a repeating task's next date counts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RepeatFrom {
    /// The fixed schedule (`repeat`, an RRULE).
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
