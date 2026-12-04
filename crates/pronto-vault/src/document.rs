//! One vault file: typed frontmatter properties + Markdown body.
//!
//! Parsing is lenient: a known property with an invalid value is kept as-is
//! (in [`Document::extra`]) and reported as a [`Warning`], never dropped. This
//! matters because the user may edit files by hand, and Pronto must never
//! destroy data it doesn't understand.

use std::fmt;
use std::str::FromStr;

use serde_yaml::{Mapping, Value};
use uuid::Uuid;

use crate::When;

/// What a file represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Kind {
    Project,
    Task,
    Event,
    /// Any other Markdown, including files without frontmatter.
    #[default]
    Note,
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
        #[cfg(feature = "openapi")]
        impl utoipa::PartialSchema for $ty {
            fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
                utoipa::openapi::schema::ObjectBuilder::new()
                    .schema_type(utoipa::openapi::schema::Type::String)
                    .enum_values(Some([$($text),+]))
                    .into()
            }
        }
        #[cfg(feature = "openapi")]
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

keyword_enum!(Kind { Project => "project", Task => "task", Event => "event", Note => "note" });
keyword_enum!(Status { Todo => "todo", Done => "done", Cancelled => "cancelled" });
keyword_enum!(Priority { Low => "low", Medium => "medium", High => "high", Urgent => "urgent" });

/// The file Pronto writes to define a project. Any file with `type: project`
/// works; this is just the name Pronto picks.
pub const PROJECT_FILE: &str = "_project.md";

/// Every property name Pronto interprets. Anything else is user data.
pub const KNOWN_PROPERTIES: &[&str] = &[
    "id",
    "type",
    "title",
    "status",
    "priority",
    "due",
    "scheduled",
    "duration",
    "start",
    "end",
    "timezone",
    "repeat",
    "location",
    "section",
    "sections",
    "parent",
    "completed",
    "color",
    "tags",
    "created",
];

/// Set the `id` property in a file's text, touching nothing else: replaces an
/// existing top-level `id:` line, or inserts one (adding frontmatter if the
/// file has none). Used to give ids to files created outside Pronto without
/// reformatting them.
pub fn set_id(text: &str, id: Uuid) -> String {
    let (bom, rest) = match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    };
    let line = format!("id: {id}");
    let (Some(yaml), _) = split_frontmatter(rest) else {
        return format!("{bom}---\n{line}\n---\n{rest}");
    };
    // `yaml` is a slice of `rest`; find where it starts and ends.
    let start = yaml.as_ptr() as usize - rest.as_ptr() as usize;
    let end = start + yaml.len();
    let newline = if rest.starts_with("---\r\n") { "\r\n" } else { "\n" };

    let mut replaced = false;
    let new_yaml: String = yaml
        .split_inclusive('\n')
        .map(|l| {
            let key = l.split(':').next().unwrap_or("");
            if !replaced && key == "id" {
                replaced = true;
                format!("{line}{newline}")
            } else {
                l.to_owned()
            }
        })
        .collect();
    let new_yaml = if replaced { new_yaml } else { format!("{line}{newline}{new_yaml}") };
    format!("{bom}{}{new_yaml}{}", &rest[..start], &rest[end..])
}

/// A parsed vault file. Field names match the frontmatter properties.
///
/// `None` means "property absent"; absence is preserved when writing back.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Document {
    pub id: Option<Uuid>,
    pub kind: Kind,
    /// Only set when the file name cannot hold the real title.
    pub title: Option<String>,
    pub status: Option<Status>,
    pub priority: Option<Priority>,
    pub due: Option<When>,
    pub scheduled: Option<When>,
    /// Tasks: how long the work takes, in minutes (`duration: 1h30m`).
    pub duration: Option<u32>,
    pub start: Option<When>,
    pub end: Option<When>,
    pub timezone: Option<String>,
    pub repeat: Option<String>,
    pub location: Option<String>,
    pub section: Option<String>,
    pub parent: Option<Uuid>,
    pub completed: Option<When>,
    pub color: Option<String>,
    pub tags: Vec<String>,
    /// Projects: the order of their sections.
    pub sections: Vec<String>,
    pub created: Option<When>,
    /// Properties Pronto doesn't know (or couldn't parse), kept verbatim.
    pub extra: Mapping,
    /// Everything after the frontmatter.
    pub body: String,
}

/// A recoverable problem found while parsing. The file is still usable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub property: String,
    pub message: String,
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "property `{}`: {}", self.property, self.message)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    pub document: Document,
    pub warnings: Vec<Warning>,
}

/// The file can't be understood at all. Callers must not overwrite it.
#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("frontmatter is not valid YAML: {0}")]
    Yaml(#[from] serde_yaml::Error),
    #[error("frontmatter must be a set of `key: value` properties")]
    NotAMapping,
}

impl Document {
    /// A new item of `kind` with a fresh UUIDv7 and `created` set to now.
    pub fn new(kind: Kind) -> Self {
        Self { id: Some(Uuid::now_v7()), kind, created: Some(When::now()), ..Self::default() }
    }

    /// Task status, defaulting to `todo` when the property is absent.
    pub fn status(&self) -> Status {
        self.status.unwrap_or_default()
    }

    /// The title: the `title` property if present, otherwise the file stem.
    pub fn title<'a>(&'a self, file_stem: &'a str) -> &'a str {
        self.title.as_deref().unwrap_or(file_stem)
    }

    pub fn parse(text: &str) -> Result<Parsed, ParseError> {
        let (frontmatter, body) = split_frontmatter(text);
        let mut map = match frontmatter {
            None => Mapping::new(),
            Some(yaml) => match serde_yaml::from_str::<Value>(yaml)? {
                Value::Null => Mapping::new(),
                Value::Mapping(m) => m,
                _ => return Err(ParseError::NotAMapping),
            },
        };

        let mut p = PropertyReader { map: &mut map, warnings: Vec::new() };
        let document = Document {
            id: p.parsed("id", |s| s.parse::<Uuid>().ok()),
            kind: p.parsed("type", |s| s.parse::<Kind>().ok()).unwrap_or_default(),
            title: p.string("title"),
            status: p.parsed("status", |s| s.parse::<Status>().ok()),
            priority: p.parsed("priority", |s| s.parse::<Priority>().ok()),
            due: p.when("due"),
            scheduled: p.when("scheduled"),
            duration: p.parsed("duration", crate::duration::parse),
            start: p.when("start"),
            end: p.when("end"),
            timezone: p.string("timezone"),
            repeat: p.string("repeat"),
            location: p.string("location"),
            section: p.string("section"),
            parent: p.parsed("parent", |s| s.parse::<Uuid>().ok()),
            completed: p.when("completed"),
            color: p.string("color"),
            tags: p.list("tags", true),
            sections: p.list("sections", false),
            created: p.when("created"),
            extra: Mapping::new(),
            body: body.to_owned(),
        };
        let warnings = p.warnings;
        Ok(Parsed { document: Document { extra: map, ..document }, warnings })
    }

    /// Serialize to file contents. Known properties come first in a fixed
    /// order, then unknown ones in their original order.
    pub fn to_markdown(&self) -> String {
        let mut map = Mapping::new();
        let mut put = |key: &str, value: Option<Value>| {
            if let Some(v) = value {
                map.insert(Value::from(key), v);
            }
        };
        let s = |v: &dyn fmt::Display| Value::from(v.to_string());

        put("id", self.id.map(|v| s(&v)));
        // `type: note` is the default; omit it so plain notes stay plain.
        put("type", (self.kind != Kind::Note).then(|| s(&self.kind)));
        put("title", self.title.as_ref().map(|v| s(v)));
        put("status", self.status.map(|v| s(&v)));
        put("priority", self.priority.map(|v| s(&v)));
        put("due", self.due.map(|v| s(&v)));
        put("scheduled", self.scheduled.map(|v| s(&v)));
        put("duration", self.duration.map(|v| Value::from(crate::duration::format(v))));
        put("start", self.start.map(|v| s(&v)));
        put("end", self.end.map(|v| s(&v)));
        put("timezone", self.timezone.as_ref().map(|v| s(v)));
        put("repeat", self.repeat.as_ref().map(|v| s(v)));
        put("location", self.location.as_ref().map(|v| s(v)));
        put("section", self.section.as_ref().map(|v| s(v)));
        put("parent", self.parent.map(|v| s(&v)));
        put("completed", self.completed.map(|v| s(&v)));
        put("color", self.color.as_ref().map(|v| s(v)));
        let list = |items: &[String]| {
            (!items.is_empty()).then(|| Value::Sequence(items.iter().map(|t| Value::from(t.as_str())).collect()))
        };
        put("sections", list(&self.sections));
        put("tags", list(&self.tags));
        put("created", self.created.map(|v| s(&v)));
        for (k, v) in &self.extra {
            map.entry(k.clone()).or_insert_with(|| v.clone());
        }

        if map.is_empty() {
            return self.body.clone();
        }
        let yaml = serde_yaml::to_string(&map).expect("a mapping of strings always serializes");
        format!("---\n{yaml}---\n{}", self.body)
    }
}

/// Split `---\n<yaml>\n---\n<body>`. Without a closed frontmatter block the
/// whole text is body.
fn split_frontmatter(text: &str) -> (Option<&str>, &str) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = text.strip_prefix("---\n").or_else(|| text.strip_prefix("---\r\n")) else {
        return (None, text);
    };
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed == "---" || trimmed == "..." {
            return (Some(&rest[..offset]), &rest[offset + line.len()..]);
        }
        offset += line.len();
    }
    (None, text)
}

/// Pulls known properties out of the frontmatter map. A property that parses
/// is removed from the map; one that doesn't stays (so it is preserved) and
/// produces a warning.
struct PropertyReader<'a> {
    map: &'a mut Mapping,
    warnings: Vec<Warning>,
}

impl PropertyReader<'_> {
    fn parsed<T>(&mut self, key: &str, parse: impl FnOnce(&str) -> Option<T>) -> Option<T> {
        let value = self.map.get(key)?;
        let parsed = scalar_to_string(value).and_then(|s| parse(&s));
        match parsed {
            Some(v) => {
                self.map.remove(key);
                Some(v)
            }
            None => {
                if !value.is_null() {
                    self.warn(key, format!("unrecognized value {}", describe(value)));
                } else {
                    self.map.remove(key);
                }
                None
            }
        }
    }

    fn string(&mut self, key: &str) -> Option<String> {
        self.parsed(key, |s| (!s.trim().is_empty()).then(|| s.to_owned()))
    }

    fn when(&mut self, key: &str) -> Option<When> {
        self.parsed(key, |s| s.parse().ok())
    }

    /// A list of strings. Like Obsidian's `tags`, a single comma-separated
    /// string is accepted too. With `strip_hash`, a leading `#` is dropped.
    fn list(&mut self, key: &str, strip_hash: bool) -> Vec<String> {
        let Some(value) = self.map.get(key) else { return Vec::new() };
        let raw: Option<Vec<String>> = match value {
            Value::Null => Some(Vec::new()),
            Value::Sequence(items) => items.iter().map(scalar_to_string).collect(),
            other => scalar_to_string(other).map(|s| s.split(',').map(str::to_owned).collect()),
        };
        match raw {
            Some(tags) => {
                self.map.remove(key);
                tags.into_iter()
                    .map(|t| {
                        let t = t.trim();
                        if strip_hash { t.trim_start_matches('#').to_owned() } else { t.to_owned() }
                    })
                    .filter(|t| !t.is_empty())
                    .collect()
            }
            None => {
                self.warn(key, "expected a list".into());
                Vec::new()
            }
        }
    }

    fn warn(&mut self, property: &str, message: String) {
        self.warnings.push(Warning { property: property.to_owned(), message });
    }
}

fn scalar_to_string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn describe(value: &Value) -> String {
    scalar_to_string(value).map(|s| format!("{s:?}")).unwrap_or_else(|| "(not a single value)".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TASK: &str = "---
id: 0193a1f2-7c4e-7b3a-9d10-5f2e8c1a4b6d
type: task
status: todo
priority: high
due: 2026-12-05
scheduled: 2026-12-04T09:00
tags:
- errands
created: 2026-12-02T22:40:00Z
---
Bring the insurance card.
";

    #[test]
    fn parses_a_task() {
        let Parsed { document: d, warnings } = Document::parse(TASK).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(d.kind, Kind::Task);
        assert_eq!(d.status(), Status::Todo);
        assert_eq!(d.priority, Some(Priority::High));
        assert_eq!(d.due, Some("2026-12-05".parse().unwrap()));
        assert_eq!(d.scheduled, Some("2026-12-04T09:00".parse().unwrap()));
        assert_eq!(d.tags, vec!["errands"]);
        assert_eq!(d.body, "Bring the insurance card.\n");
        assert!(d.extra.is_empty());
    }

    #[test]
    fn writing_is_byte_stable() {
        let d = Document::parse(TASK).unwrap().document;
        assert_eq!(d.to_markdown(), TASK);
    }

    #[test]
    fn duration_reads_loosely_and_writes_short() {
        let text = "---\ntype: task\nscheduled: 2026-12-04T09:00\nduration: 1h30m\n---\n";
        let d = Document::parse(text).unwrap().document;
        assert_eq!(d.duration, Some(90));
        assert_eq!(d.to_markdown(), text);

        let d = Document::parse("---\ntype: task\nduration: 45\n---\n").unwrap().document;
        assert_eq!(d.duration, Some(45));
        assert_eq!(d.to_markdown(), "---\ntype: task\nduration: 45m\n---\n");

        let Parsed { document: d, warnings } = Document::parse("---\ntype: task\nduration: a while\n---\n").unwrap();
        assert_eq!(d.duration, None);
        assert_eq!(warnings.len(), 1);
        assert!(d.to_markdown().contains("duration: a while"), "kept verbatim");
    }

    #[test]
    fn plain_markdown_is_a_note() {
        let text = "# Meeting notes\n\nNo frontmatter here.\n";
        let d = Document::parse(text).unwrap().document;
        assert_eq!(d.kind, Kind::Note);
        assert_eq!(d.id, None);
        assert_eq!(d.body, text);
        assert_eq!(d.to_markdown(), text);
    }

    #[test]
    fn unknown_and_invalid_properties_are_preserved() {
        let text = "---\ntype: task\npriority: banana\nmood: great\nrating: 5\n---\nbody\n";
        let Parsed { document: d, warnings } = Document::parse(text).unwrap();
        assert_eq!(d.priority, None);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].property, "priority");

        let out = d.to_markdown();
        assert!(out.contains("priority: banana\n"), "{out}");
        assert!(out.contains("mood: great\n"), "{out}");
        assert!(out.contains("rating: 5\n"), "{out}");
        // And it parses back to the same thing.
        assert_eq!(Document::parse(&out).unwrap().document, d);
    }

    #[test]
    fn project_sections_keep_their_order() {
        let text = "---\ntype: project\ntitle: Move\nsections:\n- Packing\n- '#1 priority'\n- Admin\n---\n";
        let d = Document::parse(text).unwrap().document;
        assert_eq!(d.sections, vec!["Packing", "#1 priority", "Admin"]);
        assert_eq!(d.to_markdown(), text);
    }

    #[test]
    fn tags_accept_obsidian_variants() {
        let d = Document::parse("---\ntags: \"#home, errands\"\n---\n").unwrap().document;
        assert_eq!(d.tags, vec!["home", "errands"]);
    }

    #[test]
    fn unclosed_frontmatter_is_body() {
        let text = "---\nthis is a horizontal rule, not frontmatter\n";
        let d = Document::parse(text).unwrap().document;
        assert_eq!(d.body, text);
    }

    #[test]
    fn broken_yaml_is_an_error() {
        assert!(Document::parse("---\nkey: [unclosed\n---\n").is_err());
        assert!(matches!(Document::parse("---\n- a list\n---\n"), Err(ParseError::NotAMapping)));
    }

    #[test]
    fn empty_frontmatter_and_crlf() {
        assert_eq!(Document::parse("---\n---\nhi").unwrap().document.body, "hi");
        let d = Document::parse("---\r\ntype: event\r\nstart: 2026-12-24\r\n---\r\nParty").unwrap().document;
        assert_eq!(d.kind, Kind::Event);
        assert_eq!(d.start, Some("2026-12-24".parse().unwrap()));
        assert_eq!(d.body, "Party");
    }

    #[test]
    fn set_id_touches_only_the_id_line() {
        let id: Uuid = "0193a1f2-7c4e-7b3a-9d10-5f2e8c1a4b6d".parse().unwrap();
        let line = format!("id: {id}");

        let plain = "# Notes\n\nText.\n";
        assert_eq!(set_id(plain, id), format!("---\n{line}\n---\n{plain}"));

        let with_fm = "---\ntags: [a]   # my comment\nmood: great\n---\nBody\n";
        assert_eq!(set_id(with_fm, id), format!("---\n{line}\ntags: [a]   # my comment\nmood: great\n---\nBody\n"));

        let with_id = "---\ntype: task\nid: old-copy\n---\nBody\n";
        assert_eq!(set_id(with_id, id), format!("---\ntype: task\n{line}\n---\nBody\n"));

        let crlf = "---\r\ntype: task\r\n---\r\nBody";
        assert_eq!(set_id(crlf, id), format!("---\r\n{line}\r\ntype: task\r\n---\r\nBody"));

        for text in [plain, with_fm, with_id, crlf] {
            assert_eq!(Document::parse(&set_id(text, id)).unwrap().document.id, Some(id));
        }
    }

    #[test]
    fn new_documents_roundtrip() {
        let mut d = Document::new(Kind::Event);
        d.start = Some("2026-12-24T18:00".parse().unwrap());
        d.timezone = Some("Europe/Berlin".into());
        d.body = "Dinner at home.\n".into();
        assert_eq!(Document::parse(&d.to_markdown()).unwrap().document, d);
    }
}
