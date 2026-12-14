//! Markdown vaults in and out of the database: `pronto import` and
//! `pronto export`. The layout and properties follow docs/VAULT_FORMAT.md.
//!
//! Importing never changes the files it reads. Files without an `id` (and
//! copies that share one) get an id derived from their path, so importing
//! the same vault again updates the same items instead of duplicating them.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use jiff::Timestamp;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::model::recurrence::Rule;
use crate::model::{Kind, Period};
use crate::vault::fs::{free_dir, free_path, write_atomic};
use crate::vault::title::{file_stem, slug};
use crate::vault::{Document, PROJECT_FILE, ScanReport, ScannedFile, log, scan};

use super::patch::clean_title;
use super::store::{Checkin, CheckinState};
use super::{Content, Imported, Item};

/// A day of an item's history: day, state, amount, note.
pub type DayRecord = (jiff::civil::Date, CheckinState, Option<i32>, Option<String>);

/// Repeating tasks' and habits' check-ins, by item.
type Checkins = HashMap<Uuid, Vec<Checkin>>;

/// Where items without a project go in an exported space.
pub const INBOX: &str = "Inbox";

/// Namespace for the ids of files that have none: UUIDv5 of the file's path
/// in the vault. (A fixed, random value; never change it.)
const PATH_IDS: Uuid = Uuid::from_u128(0x6a1f_0c3e_8d2b_4f7a_9e15_2c4b_7d8e_0f31);

#[derive(Debug, Default)]
pub struct ImportReport {
    pub created: usize,
    pub updated: usize,
    /// Files not imported, and why. They are left as they are.
    pub skipped: Vec<(PathBuf, String)>,
    /// Imported, with something to know (e.g. a property kept in `extra`).
    pub warnings: Vec<(PathBuf, String)>,
}

/// Import every Markdown file of the vault at `vault` (its top-level folders
/// are spaces) into `space_id`.
pub async fn import(content: &Content, vault: &Path, space_id: Uuid) -> anyhow::Result<ImportReport> {
    let (scanned, times) = {
        let vault = vault.to_path_buf();
        tokio::task::spawn_blocking(move || read_vault(&vault)).await??
    };
    let mut report = ImportReport {
        skipped: scanned.errors.iter().map(|e| (e.path.clone(), e.message.clone())).collect(),
        ..ImportReport::default()
    };
    if scanned.spaces.len() > 1 {
        let folders = scanned.spaces.join(", ");
        report.warnings.push((vault.to_path_buf(), format!("several space folders ({folders}) go into one space")));
    }

    // When files share an id, the oldest keeps it; the copies get their own.
    let copies: HashSet<&PathBuf> = scanned
        .duplicate_ids
        .values()
        .flat_map(|paths| {
            let mut paths: Vec<&PathBuf> = paths.iter().collect();
            paths.sort_by_key(|p| (times.get(*p).map(|t| t.created), (*p).clone()));
            paths.into_iter().skip(1)
        })
        .collect();
    let id_of = |f: &ScannedFile| match f.document.id {
        Some(id) if !copies.contains(&f.path) => id,
        _ => Uuid::new_v5(&PATH_IDS, f.path.to_string_lossy().as_bytes()),
    };
    let project_ids: HashMap<&Path, Uuid> =
        scanned.files.iter().filter_map(|f| Some((f.own_project_dir()?, id_of(f)))).collect();
    let task_ids: HashSet<Uuid> = scanned.files.iter().filter(|f| f.document.kind == Kind::Task).map(&id_of).collect();

    for f in &scanned.files {
        report.warnings.extend(f.warnings.iter().map(|w| (f.path.clone(), format!("{w}; kept in `extra`"))));
        let project_id = f.project_dir.as_deref().and_then(|d| project_ids.get(d)).copied();
        let updated_at = times.get(&f.path).map_or_else(Timestamp::now, |t| t.modified);
        let mut notes = Vec::new();
        let (item, checkins) = match to_item(f, id_of(f), project_id, space_id, updated_at, &task_ids, &mut notes) {
            Ok(parsed) => parsed,
            Err(reason) => {
                report.skipped.push((f.path.clone(), reason));
                continue;
            }
        };
        report.warnings.extend(notes.into_iter().map(|n| (f.path.clone(), n)));
        match content.import_item(&item, &checkins).await.map_err(|e| anyhow::anyhow!("{e:?}"))? {
            Imported::Created => report.created += 1,
            Imported::Updated => report.updated += 1,
            Imported::Deleted => {
                report.skipped.push((f.path.clone(), format!("item {} was deleted; deleted ids stay deleted", item.id)))
            }
            Imported::OtherSpace => {
                report.skipped.push((f.path.clone(), format!("id {} belongs to an item in another space", item.id)))
            }
        }
    }
    Ok(report)
}

struct FileTimes {
    created: SystemTime,
    modified: Timestamp,
}

fn read_vault(vault: &Path) -> io::Result<(ScanReport, HashMap<PathBuf, FileTimes>)> {
    if !vault.is_dir() {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("{} is not a folder", vault.display())));
    }
    let report = scan(vault)?;
    let times = report
        .files
        .iter()
        .filter_map(|f| {
            let meta = fs::metadata(vault.join(&f.path)).ok()?;
            let modified = meta.modified().ok()?;
            let created = meta.created().unwrap_or(modified);
            Some((f.path.clone(), FileTimes { created, modified: Timestamp::try_from(modified).ok()? }))
        })
        .collect();
    Ok((report, times))
}

/// Keep `value` if the property applies to this kind; otherwise note it, so
/// it goes to `extra` instead of being lost.
fn keep<T: std::fmt::Display>(
    applies: bool,
    name: &'static str,
    value: Option<T>,
    misplaced: &mut Vec<(&'static str, String)>,
) -> Option<T> {
    match value {
        Some(v) if !applies => {
            misplaced.push((name, v.to_string()));
            None
        }
        v => v,
    }
}

fn to_item(
    f: &ScannedFile,
    id: Uuid,
    project_id: Option<Uuid>,
    space_id: Uuid,
    updated_at: Timestamp,
    tasks: &HashSet<Uuid>,
    notes: &mut Vec<String>,
) -> Result<(Item, Vec<DayRecord>), String> {
    let doc = &f.document;
    let (task, event, project) = (doc.kind == Kind::Task, doc.kind == Kind::Event, doc.kind == Kind::Project);
    let habit = doc.kind == Kind::Habit;
    if event && doc.start.is_none() {
        return Err("event has no valid `start`".into());
    }
    let title = clean_title(&f.title).map_err(|_| "the title is empty or longer than 500 characters".to_owned())?;

    let mut misplaced = Vec::new();
    let m = &mut misplaced;
    let mut item = Item::new(id, doc.kind, space_id);
    item.title = title;
    item.project_id = project_id;
    item.status = if task { Some(doc.status()) } else { keep(false, "status", doc.status, m) };
    item.priority = keep(task, "priority", doc.priority, m);
    item.due = keep(task, "due", doc.due, m);
    item.scheduled = keep(task, "scheduled", doc.scheduled, m);
    item.duration = if task {
        doc.duration
    } else {
        keep(false, "duration", doc.duration.map(crate::model::duration::format), m);
        None
    };
    item.completed = keep(task, "completed", doc.completed, m);
    item.parent_id = keep(task, "parent", doc.parent, m);
    item.start = keep(event, "start", doc.start, m);
    item.end = keep(event, "end", doc.end, m);
    item.timezone = keep(event, "timezone", doc.timezone.clone(), m);
    item.location = keep(event, "location", doc.location.clone(), m);
    item.repeat = keep(task || event, "repeat", doc.repeat.clone(), m);
    item.repeat_from = keep(task, "repeat_from", doc.repeat_from, m);
    item.series_id = keep(event, "series", doc.series, m);
    // A task's current occurrence, or the one an override replaces.
    item.occurrence = keep(task || item.series_id.is_some(), "occurrence", doc.occurrence, m);
    if event && item.series_id.is_none() {
        item.skip = doc.skip.clone();
    } else if !doc.skip.is_empty() {
        m.push(("skip", doc.skip.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")));
    }
    for (name, days) in [("done", &doc.done), ("skipped", &doc.skipped)] {
        if !task && !days.is_empty() {
            m.push((name, days.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")));
        }
    }
    if let Some(rule) = &item.repeat {
        match rule.parse::<Rule>() {
            Ok(rule) => item.repeat = Some(rule.to_string()),
            Err(e) => {
                notes.push(format!("`repeat` isn't a rule Pronto can follow ({e}); kept in `extra`"));
                m.push(("repeat", rule.clone()));
                item.repeat = None;
            }
        }
    }
    if item.repeat.is_none() {
        item.repeat_from = None;
        if task {
            item.occurrence = None;
        }
    } else if task {
        match item.scheduled.or(item.due) {
            None => {
                notes.push("a repeating task needs `scheduled` or `due`; `repeat` kept in `extra`".into());
                m.push(("repeat", item.repeat.take().unwrap_or_default()));
                item.repeat_from = None;
                item.occurrence = None;
            }
            Some(date) => {
                item.occurrence.get_or_insert(date);
            }
        }
    }
    if item.series_id.is_some() && item.repeat.is_some() {
        notes.push("an override (`series`) doesn't repeat; `series` dropped".into());
        item.series_id = None;
        item.occurrence = None;
    } else if item.series_id.is_some() && item.occurrence.is_none() {
        notes.push("an override (`series`) needs `occurrence`; `series` dropped".into());
        item.series_id = None;
    }
    item.section = keep(!project, "section", doc.section.clone(), m);
    item.color = keep(project, "color", doc.color.clone(), m);
    if project {
        item.sections = doc.sections.clone();
    } else if !doc.sections.is_empty() {
        m.push(("sections", doc.sections.join(", ")));
    }
    let mut tags: Vec<String> = Vec::new();
    for tag in &doc.tags {
        if !tags.contains(tag) {
            tags.push(tag.clone());
        }
    }
    item.tags = tags;
    item.created = doc.created;
    item.updated_at = updated_at;
    item.body = Some(doc.body.clone());

    // History: a repeating task's `done`/`skipped` days, a habit's log.
    let mut history: Vec<DayRecord> = Vec::new();
    if task {
        history.extend(doc.done.iter().map(|d| (*d, CheckinState::Done, None, None)));
        history.extend(doc.skipped.iter().map(|d| (*d, CheckinState::Skipped, None, None)));
    }
    if habit {
        match log::split(&doc.body) {
            Ok((rest, entries)) => {
                item.body = Some(rest);
                history.extend(entries.into_iter().map(|e| {
                    let state = if e.done { CheckinState::Done } else { CheckinState::Skipped };
                    (e.day, state, e.amount.and_then(|a| i32::try_from(a).ok()), e.note)
                }));
            }
            Err(e) => notes.push(format!("{e}; the `## Log` stays in the body, without check-ins")),
        }
        habit_properties(doc, &mut item, history.first().map(|h| h.0), notes, m);
    } else {
        for (name, value) in [
            ("habit", doc.habit.clone()),
            ("goal", doc.goal.map(|g| g.to_string())),
            ("unit", doc.unit.clone()),
            ("starts", doc.starts.map(|d| d.to_string())),
            ("archived", doc.archived.then(|| "true".to_owned())),
        ] {
            keep(false, name, value, m);
        }
    }

    item.extra = yaml_to_json(&doc.extra);
    for (name, value) in misplaced {
        notes.push(format!("`{name}` doesn't apply to a {}; kept in `extra`", doc.kind));
        item.extra.entry(name.to_owned()).or_insert(Value::String(value));
    }
    if let Some(parent) = item.parent_id
        && (parent == id || !tasks.contains(&parent))
    {
        notes.push(format!("`parent` {parent} isn't another task in this vault; dropped"));
        item.parent_id = None;
    }
    Ok((item, history))
}

/// A habit's definition from its properties. Like the API, a habit always
/// has one schedule (daily when missing) and a first day.
fn habit_properties(
    doc: &Document,
    item: &mut Item,
    first_check_in: Option<jiff::civil::Date>,
    notes: &mut Vec<String>,
    misplaced: &mut Vec<(&'static str, String)>,
) {
    let schedule = doc.habit.as_deref().map(str::trim);
    let times = schedule.and_then(|s| {
        let (n, period) = s.split_once('/')?;
        let n: u32 = n.trim().parse().ok()?;
        let period: Period = period.trim().parse().ok()?;
        let max = if period == Period::Week { 7 } else { 31 };
        (1..=max).contains(&n).then_some((n, period))
    });
    match (schedule, times) {
        (_, Some((n, period))) => {
            item.times = Some(n);
            item.period = Some(period);
        }
        (Some(text), None) => match text.parse::<Rule>() {
            Ok(rule) => item.repeat = Some(rule.to_string()),
            Err(e) => {
                notes.push(format!("`habit` isn't a schedule Pronto can follow ({e}); daily, and kept in `extra`"));
                misplaced.push(("habit", text.to_owned()));
                item.repeat = Some("FREQ=DAILY".into());
            }
        },
        (None, None) => item.repeat = Some("FREQ=DAILY".into()),
    }
    item.goal = doc.goal.filter(|g| (1..=1_000_000).contains(g));
    item.unit = doc.unit.clone().filter(|_| item.goal.is_some());
    item.archived = doc.archived;
    let created = doc.created.map(|c| super::repeat::to_civil(c, None).date());
    item.starts_on = doc.starts.or(created).or(first_check_in).or_else(|| Some(super::today_utc()));
}

/// Frontmatter properties as JSON. Values JSON can't hold (non-string keys,
/// YAML tags) are left out.
fn yaml_to_json(map: &serde_yaml::Mapping) -> Map<String, Value> {
    map.iter().filter_map(|(k, v)| Some((k.as_str()?.to_owned(), serde_json::to_value(v).ok()?))).collect()
}

fn json_to_yaml(map: &Map<String, Value>) -> serde_yaml::Mapping {
    map.iter().filter_map(|(k, v)| Some((serde_yaml::Value::from(k.as_str()), serde_yaml::to_value(v).ok()?))).collect()
}

// ---------- export ----------

#[derive(Debug, Default)]
pub struct ExportReport {
    pub spaces: usize,
    pub files: usize,
}

/// Write each `(folder name, space)` as a vault folder under `dir`, which
/// must not exist yet or be empty.
pub async fn export(content: &Content, dir: &Path, spaces: Vec<(String, Uuid)>) -> anyhow::Result<ExportReport> {
    let mut all = Vec::with_capacity(spaces.len());
    for (folder, space_id) in spaces {
        let items = content.all_in(space_id).await.map_err(|e| anyhow::anyhow!("{e:?}"))?;
        let mut checkins = HashMap::new();
        let has_history = |i: &&Item| i.kind == Kind::Habit || (i.kind == Kind::Task && i.repeat.is_some());
        for task in items.iter().filter(has_history) {
            let history = content.checkins(task.id, None, None).await.map_err(|e| anyhow::anyhow!("{e:?}"))?;
            if !history.is_empty() {
                checkins.insert(task.id, history);
            }
        }
        all.push((folder, items, checkins));
    }
    let dir = dir.to_path_buf();
    Ok(tokio::task::spawn_blocking(move || write_vault(&dir, all)).await??)
}

fn write_vault(dir: &Path, spaces: Vec<(String, Vec<Item>, Checkins)>) -> io::Result<ExportReport> {
    if fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some()) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} isn't empty; export into a new folder", dir.display()),
        ));
    }
    let mut report = ExportReport::default();
    for (folder, items, checkins) in spaces {
        report.files += write_space(&dir.join(folder), items, &checkins)?;
        report.spaces += 1;
    }
    Ok(report)
}

/// Write one space. Projects become folders (nested projects inside their
/// parent's folder) with a `_project.md`; other items become files in their
/// project's folder, or in `Inbox/`. Returns the number of files written.
fn write_space(root: &Path, mut items: Vec<Item>, checkins: &Checkins) -> io::Result<usize> {
    fs::create_dir_all(root)?;
    // A fixed order, so the same data always gets the same file names.
    items.sort_by(|a, b| (a.title.to_lowercase(), a.id).cmp(&(b.title.to_lowercase(), b.id)));
    let projects: HashMap<Uuid, &Item> = items.iter().filter(|i| i.kind == Kind::Project).map(|i| (i.id, i)).collect();
    let parent_of = |p: &Item| p.project_id.filter(|id| projects.contains_key(id) && *id != p.id);

    // Parents before children: start from top-level projects. Projects only
    // reachable through a cycle (made by hand) are written at the top level.
    let mut order: Vec<&Item> = Vec::new();
    let mut queue: VecDeque<&Item> =
        items.iter().filter(|i| i.kind == Kind::Project && parent_of(i).is_none()).collect();
    let mut placed: HashSet<Uuid> = HashSet::new();
    loop {
        while let Some(p) = queue.pop_front() {
            if placed.insert(p.id) {
                order.push(p);
                queue.extend(items.iter().filter(|c| c.kind == Kind::Project && parent_of(c) == Some(p.id)));
            }
        }
        match items.iter().find(|i| i.kind == Kind::Project && !placed.contains(&i.id)) {
            Some(stray) => queue.push_back(stray),
            None => break,
        }
    }

    let mut folders: HashMap<Uuid, PathBuf> = HashMap::new();
    let mut written = 0;
    for p in order {
        let parent_dir = parent_of(p).and_then(|id| folders.get(&id)).map_or(root, PathBuf::as_path);
        let folder = free_dir(parent_dir, &slug(&p.title))?;
        fs::create_dir_all(&folder)?;
        write_item(&folder.join(PROJECT_FILE), p, &[])?;
        folders.insert(p.id, folder);
        written += 1;
    }
    for item in items.iter().filter(|i| i.kind != Kind::Project) {
        let dir = match item.project_id.and_then(|id| folders.get(&id)) {
            Some(folder) => folder.clone(),
            None => root.join(INBOX),
        };
        fs::create_dir_all(&dir)?;
        let history = checkins.get(&item.id).map_or(&[][..], Vec::as_slice);
        write_item(&free_path(&dir, &file_stem(&item.title))?, item, history)?;
        written += 1;
    }
    Ok(written)
}

/// Write `item` to `path`. Projects always store their `title`; other items
/// only when the file name can't carry it exactly.
fn write_item(path: &Path, item: &Item, checkins: &[Checkin]) -> io::Result<()> {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let needs_title = item.kind == Kind::Project || stem != item.title;
    let habit = item.kind == Kind::Habit;
    let days = |state: CheckinState| -> Vec<jiff::civil::Date> {
        if habit {
            return Vec::new();
        }
        checkins.iter().filter(|c| c.state == state).map(|c| c.day).collect()
    };
    let body = item.body.clone().unwrap_or_default();
    // A habit's check-ins go in its `## Log`.
    let body = if habit {
        let entries: Vec<log::Entry> = checkins
            .iter()
            .map(|c| log::Entry {
                day: c.day,
                done: c.state == CheckinState::Done,
                amount: c.amount.and_then(|a| u32::try_from(a).ok()),
                note: c.note.clone(),
            })
            .collect();
        log::join(&body, &entries)
    } else {
        body
    };
    let schedule = match (&item.repeat, item.times, item.period) {
        (Some(rule), ..) => Some(rule.clone()),
        (None, Some(times), Some(period)) => Some(format!("{times}/{period}")),
        _ => None,
    };
    let doc = Document {
        habit: if habit { schedule } else { None },
        goal: item.goal,
        unit: item.unit.clone(),
        starts: item.starts_on,
        archived: item.archived,
        repeat_from: item.repeat_from,
        occurrence: item.occurrence,
        skip: item.skip.clone(),
        series: item.series_id,
        done: days(CheckinState::Done),
        skipped: days(CheckinState::Skipped),
        id: Some(item.id),
        kind: item.kind,
        title: needs_title.then(|| item.title.clone()),
        status: item.status,
        priority: item.priority,
        due: item.due,
        scheduled: item.scheduled,
        duration: item.duration,
        start: item.start,
        end: item.end,
        timezone: item.timezone.clone(),
        repeat: if habit { None } else { item.repeat.clone() },
        location: item.location.clone(),
        section: item.section.clone(),
        parent: item.parent_id,
        completed: item.completed,
        color: item.color.clone(),
        tags: item.tags.clone(),
        sections: item.sections.clone(),
        created: item.created,
        extra: json_to_yaml(&item.extra),
        body,
    };
    write_atomic(path, doc.to_markdown().as_bytes())
}
