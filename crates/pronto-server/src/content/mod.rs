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
mod rules;

use rules::Write;
pub mod settings;
pub mod store;
pub mod streaks;
pub mod sync;
pub mod transfer;

use jiff::Timestamp;
use serde_json::{Map, Value};
use tokio::sync::{Mutex, broadcast};
use uuid::Uuid;

use crate::model::{Duration, Kind, Period, Priority, RepeatFrom, Status, When};

use crate::model::recurrence::Rule;
use hlc::{Clock, Hlc};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use patch::{FIELDS, ItemPatch, clean_title};
use store::Checkin;
use store::{Filter, Hit, Link, Store};

/// One project, task, event, note or habit. Fields that don't apply to the
/// item's kind are always empty (the database enforces this); the API turns
/// an `Item` into its typed resource (`Task`, `Event`, …).
///
/// Dates follow iCalendar and JSCalendar: `start`/`due` are a date or a
/// local time, read in `time_zone` (floating without one); instants
/// (`created_at`, `completed_at`) are UTC.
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
    /// Tasks and events: when it starts (tasks: when you plan to do it).
    pub start: Option<When>,
    /// Tasks: the deadline.
    pub due: Option<When>,
    /// Tasks and events: the IANA zone `start`/`due` are in; `None`: floating.
    pub time_zone: Option<String>,
    /// Events: how long; `None`: a day for all-day events, else zero.
    pub duration: Option<Duration>,
    /// Tasks: how long the work takes.
    pub estimated_duration: Option<Duration>,
    pub completed_at: Option<Timestamp>,
    pub location: Option<String>,
    /// Tasks, events and habits: an RRULE.
    pub recurrence_rule: Option<String>,
    /// Tasks: what the next date counts from (`None`: the schedule).
    pub recurrence_from: Option<RepeatFrom>,
    /// Tasks: the rule date the open task stands for. Events: the original
    /// start of the occurrence this override (or expanded entry) is.
    pub recurrence_id: Option<When>,
    /// Events: occurrences of the series that don't happen (iCal `EXDATE`).
    pub excluded_recurrence_ids: Vec<When>,
    /// Events: extra one-off occurrences (iCal `RDATE`). (A task always
    /// moves on to the rule's next date.)
    pub recurrence_dates: Vec<When>,
    /// Events: the series this event overrides one occurrence of.
    pub series_id: Option<Uuid>,
    /// Tasks and events: the iCalendar `UID`; `None`: the `id`.
    pub uid: Option<String>,
    /// Habits ("3 times a week"): how many times per `period`. Otherwise a
    /// habit's schedule is `recurrence_rule`.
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
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// Changes on every write. Send it back as `If-Match` to make sure you
    /// don't overwrite someone else's edit.
    pub etag: String,
    /// The Markdown body, when it was loaded.
    pub body: Option<String>,
}

impl Item {
    /// The item's recurrence rule, if it has one that can be followed. Rules
    /// are checked on every write; one saved before that (M12) that can't be
    /// read is logged and the item treated as not repeating, everywhere.
    pub fn rule(&self) -> Option<Rule> {
        let text = self.recurrence_rule.as_deref()?;
        match text.parse() {
            Ok(rule) => Some(rule),
            Err(e) => {
                tracing::warn!(item = %self.id, rule = text, "stored rule can't be followed: {e}");
                None
            }
        }
    }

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
            start: None,
            due: None,
            time_zone: None,
            duration: None,
            estimated_duration: None,
            completed_at: None,
            location: None,
            recurrence_rule: None,
            recurrence_from: None,
            recurrence_id: None,
            excluded_recurrence_ids: Vec::new(),
            recurrence_dates: Vec::new(),
            series_id: None,
            uid: None,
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
            created_at: now(),
            updated_at: now(),
            etag: String::new(),
            body: Some(String::new()),
        }
    }
}

/// Today in UTC.
pub(crate) fn today_utc() -> Date {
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

    /// Create an item in `space_id`, made by `by` (whose time zone reads
    /// times sent as instants).
    pub async fn create(&self, space_id: Uuid, kind: Kind, patch: ItemPatch, by: Option<Uuid>) -> Result<Item> {
        let _guard = self.write_lock.lock().await;
        self.create_inner(space_id, kind, patch, None, &self.clock.now(), by).await
    }

    /// The zone for times a patch sends as instants, when the item has none:
    /// the user's `time_zone` setting, else UTC.
    async fn fallback_zone(&self, by: Option<Uuid>, patch: &ItemPatch) -> Result<TimeZone> {
        let setting = match by {
            Some(user) if patch.has_instants() => self.settings(user).await?.time_zone,
            _ => None,
        };
        Ok(setting.and_then(|name| TimeZone::get(&name).ok()).unwrap_or(TimeZone::UTC))
    }

    /// Create (caller holds the write lock), stamping every field with `at`.
    async fn create_inner(
        &self,
        space_id: Uuid,
        kind: Kind,
        patch: ItemPatch,
        id: Option<Uuid>,
        at: &Hlc,
        by: Option<Uuid>,
    ) -> Result<Item> {
        let mut item = Item::new(id.unwrap_or_else(Uuid::now_v7), kind, space_id);
        if let Some(uid) = &patch.uid {
            let uid = uid.trim();
            if uid.is_empty() || uid.len() > 255 {
                return Err(ContentError::invalid("invalid_uid", "`uid` must be 1 to 255 characters."));
            }
            item.uid = Some(uid.to_owned());
        }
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
        patch::apply(&mut item, &patch, &self.fallback_zone(by, &patch).await?)?;
        let checkin = self.kind_rules(&mut item, &patch, Write::Create, at, by).await?;
        let item = self.store.save(&item, FIELDS, at, checkin.as_slice()).await?;
        self.notify(Changed::Space(space_id));
        Ok(item)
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
        if patch.uid.is_some() {
            return Err(ContentError::invalid("invalid_uid", "`uid` is set when the item is created."));
        }
        patch::apply(&mut item, &patch, &self.fallback_zone(by, &patch).await?)?;
        let rule_before = item.recurrence_rule.clone();
        let checkin = self.kind_rules(&mut item, &patch, Write::Update, at, by).await?;
        let mut fields = patch.fields();
        // The rules rewrote the rule (its `UNTIL`, or `COUNT` on completion).
        if item.recurrence_rule != rule_before && !fields.contains(&"recurrence_rule") {
            fields.push("recurrence_rule");
        }
        if checkin.is_some() {
            // Completing moved the task: its dates and rule were written too.
            for f in ["start", "due", "recurrence_rule", "completed_at"] {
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
    /// exact day rules), leaving out excluded and overridden ones. Each entry
    /// has `recurrence_id` set to its original start, and the series'
    /// duration. Other items stay as they are.
    pub async fn expand_series(&self, items: Vec<Item>, from: Option<Date>, to: Option<Date>) -> Result<Vec<Item>> {
        let series: Vec<Uuid> =
            items.iter().filter(|i| i.recurrence_rule.is_some() && i.series_id.is_none()).map(|i| i.id).collect();
        if series.is_empty() {
            return Ok(items);
        }
        let overridden = self.store.overridden(&series).await?;
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let (Some(rule), Some(start), None) = (item.rule(), item.start, item.series_id) else {
                out.push(item);
                continue;
            };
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
            // Long events that started before `from` still show: look back
            // by their length.
            let back = dates::event_duration(&item).days.saturating_add(1);
            let lo = from.checked_sub(jiff::ToSpan::days(i64::from(back))).unwrap_or(from);
            let lo = lo.to_datetime(jiff::civil::Time::midnight());
            let hi = to.tomorrow().unwrap_or(to).to_datetime(jiff::civil::Time::MAX);
            let not_happening: Vec<When> = item
                .excluded_recurrence_ids
                .iter()
                .copied()
                .chain(overridden.iter().filter(|(s, _)| *s == item.id).filter_map(|(_, o)| o.parse().ok()))
                .collect();
            let zone = dates::item_zone(&item);
            for occurrence in repeat::occurrences(start, &rule, zone.as_ref(), &item.recurrence_dates, lo, hi) {
                if not_happening.contains(&occurrence) {
                    continue;
                }
                out.push(Item { start: Some(occurrence), recurrence_id: Some(occurrence), ..item.clone() });
            }
        }
        Ok(out)
    }

    /// The next occurrences of a repeating task from its current one, up to
    /// `to`, at most `limit`.
    pub fn task_occurrences(&self, task: &Item, to: Date, limit: usize) -> Vec<When> {
        let (Some(rule), Some(current)) = (task.rule(), task.recurrence_id) else { return Vec::new() };
        let to = to.to_datetime(jiff::civil::Time::MAX);
        let zone = dates::item_zone(task);
        repeat::occurrences(current, &rule, zone.as_ref(), &task.recurrence_dates, current.civil(), to)
            .into_iter()
            .take(limit)
            .collect()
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
