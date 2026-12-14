//! Content: projects, tasks, events and notes.
//!
//! The database is the source of truth (see [`store::Store`]). Devices keep
//! their own copies (e.g. as Markdown files) and sync them through the API;
//! the server has no files.
//!
//! Every write records, per field, *when* it was written (a hybrid logical
//! clock, see [`hlc`]), logs the change and notifies listeners, which is what
//! sync ([`sync`]) builds on. Writes are serialized by one lock, so the
//! checks an operation makes (parents, projects, cycles) hold while it runs.

pub mod dates;
pub mod habits;
pub mod hlc;
pub mod patch;
pub mod repeat;
pub mod settings;
pub mod store;
pub mod streaks;
pub mod sync;
pub mod transfer;

use jiff::Timestamp;
use serde_json::{Map, Value};
use tokio::sync::{Mutex, broadcast};
use uuid::Uuid;

use crate::model::{Kind, Period, Priority, RepeatFrom, Status, When};

use crate::model::recurrence::Rule;
use hlc::{Clock, Hlc};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use patch::{FIELDS, ItemPatch, clean_title};
use store::{Checkin, CheckinState};
use store::{Filter, Hit, Link, Store};

/// One project, task, event or note. Fields that don't apply to the item's
/// kind are always empty (the database enforces this); the API turns an
/// `Item` into a typed `Project`, `Task`, `Event` or `Note`.
#[derive(Debug, Clone)]
pub struct Item {
    pub id: Uuid,
    pub kind: Kind,
    pub title: String,
    pub space_id: Uuid,
    pub project_id: Option<Uuid>,
    pub parent_id: Option<Uuid>,
    /// Tasks only.
    pub status: Option<Status>,
    pub priority: Option<Priority>,
    pub due: Option<When>,
    pub scheduled: Option<When>,
    /// Tasks: minutes.
    pub duration: Option<u32>,
    pub completed: Option<When>,
    pub start: Option<When>,
    pub end: Option<When>,
    pub timezone: Option<String>,
    pub location: Option<String>,
    pub repeat: Option<String>,
    /// Tasks: what the next date counts from (`None`: the schedule).
    pub repeat_from: Option<RepeatFrom>,
    /// Tasks: the rule date the open task stands for. Events: the original
    /// start of the occurrence this override (or expanded entry) is.
    pub occurrence: Option<When>,
    /// Events: occurrences of the series that don't happen.
    pub skip: Vec<When>,
    /// Events: the series this event overrides one occurrence of.
    pub series_id: Option<Uuid>,
    /// Habits ("3 times a week"): how many times per `period`. Otherwise a
    /// habit's schedule is `repeat`.
    pub times: Option<u32>,
    pub period: Option<Period>,
    /// Habits: an amount per day ("8 glasses"), and its unit.
    pub goal: Option<u32>,
    pub unit: Option<String>,
    /// Habits: the first day it counts.
    pub starts_on: Option<Date>,
    /// Habits: paused or finished; kept with its history, not due.
    pub archived: bool,
    pub section: Option<String>,
    pub color: Option<String>,
    /// Projects: the order of their sections.
    pub sections: Vec<String>,
    pub tags: Vec<String>,
    /// Properties Pronto doesn't interpret (e.g. from a device's files).
    pub extra: Map<String, Value>,
    pub created: Option<When>,
    pub updated_at: Timestamp,
    /// Changes on every write. Send it back as `If-Match` to make sure you
    /// don't overwrite someone else's edit.
    pub etag: String,
    /// The Markdown body, when it was loaded.
    pub body: Option<String>,
}

impl Item {
    /// A new, empty item of `kind` in `space_id`.
    pub(crate) fn new(id: Uuid, kind: Kind, space_id: Uuid) -> Self {
        Self {
            id,
            kind,
            title: String::new(),
            space_id,
            project_id: None,
            parent_id: None,
            status: (kind == Kind::Task).then_some(Status::Todo),
            priority: None,
            due: None,
            scheduled: None,
            duration: None,
            completed: None,
            start: None,
            end: None,
            timezone: None,
            location: None,
            repeat: None,
            repeat_from: None,
            occurrence: None,
            skip: Vec::new(),
            series_id: None,
            times: None,
            period: None,
            goal: None,
            unit: None,
            starts_on: None,
            archived: false,
            section: None,
            color: None,
            sections: Vec::new(),
            tags: Vec::new(),
            extra: Map::new(),
            created: Some(When::now()),
            updated_at: now(),
            etag: String::new(),
            body: Some(String::new()),
        }
    }
}

/// The shape of a habit, after a patch was applied: exactly one schedule
/// (`repeat`, or `times` per `period`; a new habit without one is daily), a
/// first day (default: today, UTC; apps send the user's), a unit only with a
/// goal.
fn habit_rules(item: &mut Item, creating: bool) -> Result<()> {
    if item.kind != Kind::Habit {
        return Ok(());
    }
    let invalid = |message: &str| Err(ContentError::invalid("invalid_habit", message.to_owned()));
    if item.times.is_some() != item.period.is_some() {
        return invalid("`times` and `period` go together: e.g. `times: 3, period: week`.");
    }
    match (item.repeat.is_some(), item.times.is_some()) {
        (true, true) => {
            return invalid("A habit has one schedule: `repeat`, or `times` per `period`. Clear the other.");
        }
        (false, false) if creating => item.repeat = Some("FREQ=DAILY".into()),
        (false, false) => return invalid("A habit needs a schedule: `repeat`, or `times` per `period`."),
        _ => {}
    }
    if item.period == Some(Period::Week) && item.times.is_some_and(|t| t > 7) {
        return invalid("At most 7 times a week.");
    }
    if item.goal.is_none() {
        item.unit = None;
    }
    if item.starts_on.is_none() {
        item.starts_on = Some(today_utc());
    }
    Ok(())
}

/// Today in UTC.
fn today_utc() -> Date {
    TimeZone::UTC.to_datetime(Timestamp::now()).date()
}

/// What [`Content::import_item`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Imported {
    Created,
    Updated,
    /// Skipped: this id was deleted, and deleted ids aren't recreated.
    Deleted,
    /// Skipped: this id belongs to an item in another space.
    OtherSpace,
}

/// The current time at the precision Postgres stores (microseconds), so an
/// item returned right after a write equals the same item read back later.
fn now() -> Timestamp {
    let now = Timestamp::now();
    now.round(jiff::Unit::Microsecond).unwrap_or(now)
}

/// What changed, as told to listeners (the `/sync/events` streams).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Changed {
    /// Items in this space.
    Space(Uuid),
    /// This user's settings.
    Settings(Uuid),
    /// This user's spaces (joined, left, role changed, space deleted).
    Spaces(Uuid),
}

#[derive(Debug)]
pub enum ContentError {
    NotFound,
    /// The request is wrong; `code` is the API error code.
    Invalid {
        code: &'static str,
        message: String,
    },
    /// `If-Match` didn't match: the item changed since the client read it.
    Conflict,
    Internal(anyhow::Error),
}

impl ContentError {
    pub fn invalid(code: &'static str, message: impl Into<String>) -> Self {
        Self::Invalid { code, message: message.into() }
    }
}

impl<E: Into<anyhow::Error>> From<E> for ContentError {
    fn from(e: E) -> Self {
        Self::Internal(e.into())
    }
}

type Result<T, E = ContentError> = std::result::Result<T, E>;

pub struct Content {
    store: Store,
    write_lock: Mutex<()>,
    clock: Clock,
    changed: broadcast::Sender<Changed>,
}

impl Content {
    /// Use the store in `pool` (already migrated).
    pub async fn open(pool: sqlx::PgPool) -> anyhow::Result<Self> {
        let store = Store::open(pool).await?;
        let (changed, _) = broadcast::channel(256);
        Ok(Self { store, write_lock: Mutex::new(()), clock: Clock::new("server"), changed })
    }

    /// Listen for changes.
    pub fn subscribe(&self) -> broadcast::Receiver<Changed> {
        self.changed.subscribe()
    }

    fn notify(&self, what: Changed) {
        // No listeners is fine.
        let _ = self.changed.send(what);
    }

    /// An item, with its body if `with_body`.
    pub async fn get(&self, id: Uuid, with_body: bool) -> Result<Option<Item>> {
        Ok(self.store.get(id, with_body).await?)
    }

    pub async fn list(&self, filter: &Filter) -> Result<Vec<Item>> {
        Ok(self.store.list(filter).await?)
    }

    /// Full-text search; see [`store::fts_query`] for how input is read.
    pub async fn search(&self, input: &str, filter: &Filter, limit: u32) -> Result<Vec<Hit>> {
        match store::fts_query(input) {
            Some(query) => Ok(self.store.search(&query, filter, limit).await?),
            None => Ok(Vec::new()),
        }
    }

    pub async fn create(&self, space_id: Uuid, kind: Kind, patch: ItemPatch) -> Result<Item> {
        let _guard = self.write_lock.lock().await;
        self.create_inner(space_id, kind, patch, None, &self.clock.now()).await
    }

    /// Create (caller holds the write lock), stamping every field with `at`.
    async fn create_inner(
        &self,
        space_id: Uuid,
        kind: Kind,
        patch: ItemPatch,
        id: Option<Uuid>,
        at: &Hlc,
    ) -> Result<Item> {
        let mut item = Item::new(id.unwrap_or_else(Uuid::now_v7), kind, space_id);
        item.title = clean_title(patch.title.as_deref().unwrap_or(""))?;
        if let Some(Some(project_id)) = patch.project_id {
            self.project_in(project_id, space_id).await?;
            item.project_id = Some(project_id);
        }
        if let Some(Some(parent_id)) = patch.parent_id {
            let parent = self.check_parent(parent_id, space_id, None).await?;
            // Subtasks join their parent's project unless told otherwise.
            if patch.project_id.is_none() {
                item.project_id = parent.project_id;
            }
        }
        patch::apply(&mut item, &patch)?;
        if kind == Kind::Event && item.start.is_none() {
            return Err(ContentError::invalid("start_required", "Events need a `start`."));
        }
        if let Some(series) = patch.series_id {
            self.attach_override(&mut item, series, patch.occurrence).await?;
        }
        habit_rules(&mut item, true)?;
        let checkin = self.repeat_rules(&mut item, &patch, at, None, true).await?;
        let item = self.store.save(&item, FIELDS, at, checkin.as_slice()).await?;
        self.notify(Changed::Space(space_id));
        Ok(item)
    }

    /// Make `item` (a new event) the override of one occurrence of `series`.
    async fn attach_override(&self, item: &mut Item, series: Uuid, occurrence: Option<When>) -> Result<()> {
        let invalid = |message: &str| ContentError::invalid("invalid_override", message.to_owned());
        if item.kind != Kind::Event {
            return Err(ContentError::invalid("field_not_allowed", "`series_id` is for events."));
        }
        let occurrence =
            occurrence.ok_or_else(|| invalid("An override needs `occurrence`: the original start it replaces."))?;
        let series = self
            .store
            .get(series, false)
            .await?
            .filter(|s| s.kind == Kind::Event && s.space_id == item.space_id && s.series_id.is_none())
            .ok_or_else(|| invalid("`series_id` must be a repeating event in the same space."))?;
        let (Some(rule), Some(start)) = (series.repeat.as_deref(), series.start) else {
            return Err(invalid("`series_id` must be a repeating event in the same space."));
        };
        let rule: Rule = rule.parse().map_err(|e| {
            ContentError::invalid("invalid_override", format!("The series' `repeat` can't be followed ({e})."))
        })?;
        let tz = series.timezone.as_deref().and_then(|t| TimeZone::get(t).ok());
        if !repeat::is_occurrence(start, &rule, tz.as_ref(), occurrence) {
            return Err(invalid("`occurrence` isn't one of the series' occurrences."));
        }
        if item.repeat.is_some() || !item.skip.is_empty() {
            return Err(invalid("An override is one occurrence: it can't repeat or skip."));
        }
        item.series_id = Some(series.id);
        item.occurrence = Some(occurrence);
        Ok(())
    }

    /// The rules for repeating items, after a patch was applied to `item`:
    ///
    /// - A repeating task needs a date; `occurrence` tracks the rule date it
    ///   stands for (re-anchored when `repeat` changes).
    /// - Completing (`done`) or skipping (`cancelled`) it records a check-in
    ///   and moves it to the next occurrence, still `todo`; when the rule has
    ///   ended, it stays completed. A check-in that already exists (another
    ///   device completed the same occurrence) changes nothing; one for a past
    ///   occurrence is recorded without moving the task.
    ///
    /// Returns the check-in to save with the item.
    async fn repeat_rules(
        &self,
        item: &mut Item,
        patch: &ItemPatch,
        at: &Hlc,
        by: Option<Uuid>,
        creating: bool,
    ) -> Result<Option<Checkin>> {
        if item.kind == Kind::Event {
            if !creating && (patch.series_id.is_some() || patch.occurrence.is_some()) {
                return Err(ContentError::invalid(
                    "invalid_override",
                    "An override stays tied to its occurrence: delete it and create a new one.",
                ));
            }
            if item.series_id.is_some() && (item.repeat.is_some() || !item.skip.is_empty()) {
                return Err(ContentError::invalid(
                    "invalid_override",
                    "An override is one occurrence: it can't repeat or skip.",
                ));
            }
            return Ok(None);
        }
        if item.kind != Kind::Task {
            if patch.occurrence.is_some() || patch.series_id.is_some() {
                return Err(ContentError::invalid(
                    "field_not_allowed",
                    "`occurrence` and `series_id` are for tasks and events.",
                ));
            }
            return Ok(None);
        }
        if patch.series_id.is_some() {
            return Err(ContentError::invalid("field_not_allowed", "`series_id` is for events."));
        }
        let completing = matches!(patch.status, Some(Some(Status::Done | Status::Cancelled)));
        let Some(rule_text) = item.repeat.clone() else {
            item.occurrence = None;
            item.repeat_from = None;
            if patch.occurrence.is_some() {
                return Err(ContentError::invalid("not_repeating", "`occurrence` is for repeating tasks."));
            }
            return Ok(None);
        };
        let date = item.scheduled.or(item.due).ok_or_else(|| {
            ContentError::invalid("repeat_needs_date", "A repeating task needs a date (`scheduled` or `due`).")
        })?;
        if patch.repeat.is_some() || item.occurrence.is_none() {
            item.occurrence = Some(date);
        }
        if patch.occurrence.is_some() && !completing {
            return Err(ContentError::invalid(
                "occurrence_needs_status",
                "`occurrence` names the occurrence you complete: send it with `status`.",
            ));
        }
        if !completing {
            return Ok(None);
        }
        let reopen = |item: &mut Item| {
            item.status = Some(Status::Todo);
            item.completed = None;
        };
        let current = item.occurrence.unwrap_or(date);
        let target = patch.occurrence.unwrap_or(current);
        let day = repeat::to_civil(target, None).date();
        if self.store.checkin_exists(item.id, day).await? {
            reopen(item);
            return Ok(None);
        }
        let recorded_at =
            Timestamp::from_millisecond(i64::try_from(at.ms).unwrap_or(i64::MAX)).unwrap_or_else(|_| Timestamp::now());
        let checkin = Checkin {
            id: Checkin::id_for(item.id, day),
            item_id: item.id,
            day,
            state: if patch.status == Some(Some(Status::Done)) { CheckinState::Done } else { CheckinState::Skipped },
            amount: None,
            note: None,
            by_user: by,
            at: recorded_at,
            clock: at.to_string(),
        };
        if day != repeat::to_civil(current, None).date() {
            // A past occurrence: remember it, the task stays where it is.
            reopen(item);
            return Ok(Some(checkin));
        }
        // Rules saved before M12 were barely checked: ask for a valid one.
        let mut rule: Rule = rule_text.parse().map_err(|e| {
            ContentError::invalid(
                "invalid_repeat",
                format!("This task's `repeat` can't be followed ({e}): set a new one."),
            )
        })?;
        let tz = match by {
            Some(user) => self.settings(user).await?.timezone.and_then(|t| TimeZone::get(&t).ok()),
            None => None,
        };
        let completed_on = repeat::today(&tz.unwrap_or(TimeZone::UTC), recorded_at);
        let from_completion = item.repeat_from == Some(RepeatFrom::Completion);
        if let Some(next) = repeat::next_for_task(current, &rule, from_completion, completed_on) {
            let days = repeat::days_between(current, next);
            if item.scheduled.is_some() {
                item.scheduled = Some(next);
                item.due = item.due.and_then(|d| repeat::shift_days(d, days));
            } else {
                item.due = Some(next);
            }
            item.occurrence = Some(next);
            // COUNT counts from the current occurrence: one used up.
            if let Some(count) = rule.count {
                rule.count = Some(count.saturating_sub(1).max(1));
                item.repeat = Some(rule.to_string());
            }
            reopen(item);
        }
        Ok(Some(checkin))
    }

    /// Apply `patch`. With `if_match`, fails with [`ContentError::Conflict`]
    /// unless the item still has that etag, so edits made elsewhere are never
    /// silently overwritten.
    pub async fn update(&self, id: Uuid, patch: ItemPatch, if_match: Option<&str>, by: Uuid) -> Result<Item> {
        let _guard = self.write_lock.lock().await;
        self.update_inner(id, patch, if_match, &self.clock.now(), Some(by)).await
    }

    /// Update (caller holds the write lock), stamping the written fields
    /// with `at`.
    async fn update_inner(
        &self,
        id: Uuid,
        patch: ItemPatch,
        if_match: Option<&str>,
        at: &Hlc,
        by: Option<Uuid>,
    ) -> Result<Item> {
        let mut item = self.store.get(id, true).await?.ok_or(ContentError::NotFound)?;
        if if_match.is_some_and(|expected| expected != item.etag) {
            return Err(ContentError::Conflict);
        }
        if let Some(title) = &patch.title {
            item.title = clean_title(title)?;
        }
        // Moving to another space: the item takes everything under it along,
        // but something inside a project (or under a parent task) can only
        // move with it, unless this same change takes it out.
        let from_space = item.space_id;
        let space = patch.space_id.unwrap_or(from_space);
        if space != from_space {
            let stays_in_project = item.project_id.is_some() && patch.project_id.is_none();
            let stays_under_parent = item.parent_id.is_some() && patch.parent_id.is_none();
            if stays_in_project || stays_under_parent {
                return Err(ContentError::invalid(
                    "move_with_parent",
                    "This item is inside a project or under a task: move that instead, or take the item out \
                     of it in the same change (`project_id`/`parent_id`: null).",
                ));
            }
            item.space_id = space;
        }
        if let Some(target) = patch.project_id {
            if let Some(project_id) = target {
                self.project_in(project_id, item.space_id).await?;
                if item.kind == Kind::Project
                    && self.store.ancestors(project_id, Link::Project).await?.contains(&item.id)
                {
                    return Err(ContentError::invalid("project_cycle", "A project can't be moved into itself."));
                }
            }
            item.project_id = target;
        }
        if let Some(Some(parent_id)) = patch.parent_id {
            self.check_parent(parent_id, item.space_id, Some(id)).await?;
        }
        patch::apply(&mut item, &patch)?;
        if item.kind == Kind::Event && item.start.is_none() {
            return Err(ContentError::invalid("start_required", "Events need a `start`."));
        }
        habit_rules(&mut item, false)?;
        let checkin = self.repeat_rules(&mut item, &patch, at, by, false).await?;
        let mut fields = patch.fields();
        if checkin.is_some() {
            // Completing moved the task: its dates and rule were written too.
            for f in ["due", "scheduled", "repeat", "completed"] {
                if !fields.contains(&f) {
                    fields.push(f);
                }
            }
        }
        item.updated_at = now();
        if space != from_space {
            let moving = self.store.descendants(id).await?;
            self.store.move_to_space(&moving, space).await?;
            self.notify(Changed::Space(from_space));
        }
        let item = self.store.save(&item, &fields, at, checkin.as_slice()).await?;
        self.notify(Changed::Space(item.space_id));
        Ok(item)
    }

    /// Delete an item, and everything under it: a project's contents (nested
    /// projects included), a task's subtasks. Devices learn about it from the
    /// markers left in the change log. `if_match` works as in
    /// [`Content::update`].
    pub async fn delete(&self, id: Uuid, if_match: Option<&str>) -> Result<()> {
        let _guard = self.write_lock.lock().await;
        self.delete_inner(id, if_match).await
    }

    /// Delete (caller holds the write lock).
    async fn delete_inner(&self, id: Uuid, if_match: Option<&str>) -> Result<()> {
        let item = self.store.get(id, false).await?.ok_or(ContentError::NotFound)?;
        if if_match.is_some_and(|expected| expected != item.etag) {
            return Err(ContentError::Conflict);
        }
        let doomed = self.store.descendants(id).await?;
        self.store.delete(&doomed).await?;
        self.notify(Changed::Space(item.space_id));
        Ok(())
    }

    /// Store `item` as it is (an import): overwrite the row if this id is
    /// already in the same space. Not for ids that were deleted or that belong
    /// to another space. Stamps every field with the server clock.
    pub async fn import_item(&self, item: &Item, checkins: &[transfer::DayRecord]) -> Result<Imported> {
        let _guard = self.write_lock.lock().await;
        if self.store.is_deleted(item.id).await? {
            return Ok(Imported::Deleted);
        }
        let existing = self.store.get(item.id, false).await?;
        if existing.as_ref().is_some_and(|e| e.space_id != item.space_id) {
            return Ok(Imported::OtherSpace);
        }
        let at = self.clock.now();
        let checkins: Vec<Checkin> = checkins
            .iter()
            .map(|(day, state, amount, note)| Checkin {
                id: Checkin::id_for(item.id, *day),
                item_id: item.id,
                day: *day,
                state: *state,
                amount: *amount,
                note: note.clone(),
                by_user: None,
                at: item.updated_at,
                clock: at.to_string(),
            })
            .collect();
        self.store.save(item, FIELDS, &at, &checkins).await?;
        self.notify(Changed::Space(item.space_id));
        Ok(if existing.is_some() { Imported::Updated } else { Imported::Created })
    }

    /// Every item in `space_id`, with bodies.
    pub async fn all_in(&self, space_id: Uuid) -> Result<Vec<Item>> {
        Ok(self.store.list(&Filter { spaces: vec![space_id], with_body: true, ..Filter::default() }).await?)
    }

    /// Delete everything in `space` (before the space itself is deleted), so
    /// devices get delete markers.
    pub async fn delete_space_contents(&self, space: Uuid) -> Result<()> {
        let _guard = self.write_lock.lock().await;
        let ids = self.store.ids_in(space).await?;
        self.store.delete(&ids).await?;
        self.notify(Changed::Space(space));
        Ok(())
    }

    /// Tell `user`'s devices their spaces changed (they pull, and resync).
    pub fn spaces_changed(&self, user: Uuid) {
        self.notify(Changed::Spaces(user));
    }

    /// Replace each repeating event (a series) in `items` by its occurrences
    /// between `from` and `to` (a day of slack each side; callers apply the
    /// exact day rules), leaving out skipped and overridden ones. Each entry
    /// has `occurrence` set to its original start. Other items stay as they
    /// are.
    pub async fn expand_series(&self, items: Vec<Item>, from: Option<Date>, to: Option<Date>) -> Result<Vec<Item>> {
        let series: Vec<Uuid> =
            items.iter().filter(|i| i.repeat.is_some() && i.series_id.is_none()).map(|i| i.id).collect();
        if series.is_empty() {
            return Ok(items);
        }
        let overridden = self.store.overridden(&series).await?;
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let (Some(rule), Some(start), None) = (item.repeat.as_deref(), item.start, item.series_id) else {
                out.push(item);
                continue;
            };
            let Ok(rule) = rule.parse::<Rule>() else {
                out.push(item);
                continue;
            };
            let tz = item.timezone.as_deref().and_then(|t| TimeZone::get(t).ok());
            let year = jiff::ToSpan::days(366);
            let (from, to) = match (from, to) {
                (Some(f), Some(t)) => (f, t),
                (Some(f), None) => (f, f.checked_add(year).unwrap_or(f)),
                (None, Some(t)) => (t.checked_sub(year).unwrap_or(t), t),
                (None, None) => {
                    out.push(item);
                    continue;
                }
            };
            let lo = from.yesterday().unwrap_or(from).to_datetime(jiff::civil::Time::midnight());
            let hi = to.tomorrow().unwrap_or(to).to_datetime(jiff::civil::Time::MAX);
            let civil = |w: When| repeat::to_civil(w, tz.as_ref());
            let not_happening: Vec<jiff::civil::DateTime> = item
                .skip
                .iter()
                .copied()
                .chain(overridden.iter().filter(|(s, _)| *s == item.id).filter_map(|(_, o)| o.parse().ok()))
                .map(civil)
                .collect();
            let first = civil(start);
            for occurrence in repeat::occurrences(start, &rule, tz.as_ref(), lo, hi) {
                let at = civil(occurrence);
                if not_happening.contains(&at) {
                    continue;
                }
                // The end keeps its distance from the start.
                let end = match (item.end, first.until(at)) {
                    (Some(end), Ok(span)) => {
                        civil(end).checked_add(span).ok().and_then(|e| repeat::from_civil(end, e, tz.as_ref()))
                    }
                    _ => None,
                };
                out.push(Item { start: Some(occurrence), end, occurrence: Some(occurrence), ..item.clone() });
            }
        }
        Ok(out)
    }

    /// The next occurrences of a repeating task from its current one, up to
    /// `to`, at most `limit`.
    pub fn task_occurrences(&self, task: &Item, to: Date, limit: usize) -> Vec<When> {
        let (Some(rule), Some(current)) = (task.repeat.as_deref(), task.occurrence) else { return Vec::new() };
        let Ok(rule) = rule.parse::<Rule>() else { return Vec::new() };
        let from = repeat::to_civil(current, None);
        let to = to.to_datetime(jiff::civil::Time::MAX);
        repeat::occurrences(current, &rule, None, from, to).into_iter().take(limit).collect()
    }

    /// A task's check-ins between two days (open ends allowed).
    pub async fn checkins(&self, item: Uuid, from: Option<Date>, to: Option<Date>) -> Result<Vec<Checkin>> {
        Ok(self.store.checkins_of(item, from, to).await?)
    }

    /// Clear delete markers older than `days`; devices whose cursor is older
    /// do a full sync.
    pub async fn purge_markers(&self, days: u32) -> Result<u64> {
        Ok(self.store.purge_markers(days).await?)
    }

    // ---------- helpers ----------

    async fn project_in(&self, id: Uuid, space_id: Uuid) -> Result<Item> {
        match self.store.get(id, false).await? {
            Some(p) if p.kind == Kind::Project && p.space_id == space_id => Ok(p),
            _ => Err(ContentError::invalid("invalid_project", "No such project in this space.")),
        }
    }

    async fn check_parent(&self, parent: Uuid, space_id: Uuid, this: Option<Uuid>) -> Result<Item> {
        let item = self
            .store
            .get(parent, false)
            .await?
            .filter(|p| p.kind == Kind::Task && p.space_id == space_id)
            .ok_or_else(|| ContentError::invalid("invalid_parent", "The parent must be a task in the same space."))?;
        if let Some(this) = this
            && self.store.ancestors(parent, Link::Parent).await?.contains(&this)
        {
            return Err(ContentError::invalid("parent_cycle", "A task can't be its own ancestor."));
        }
        Ok(item)
    }
}
