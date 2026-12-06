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
pub mod hlc;
pub mod patch;
pub mod settings;
pub mod store;
pub mod sync;
pub mod transfer;

use jiff::Timestamp;
use serde_json::{Map, Value};
use tokio::sync::{Mutex, broadcast};
use uuid::Uuid;

use crate::model::{Kind, Priority, Status, When};

use hlc::{Clock, Hlc};
use patch::{FIELDS, ItemPatch, clean_title};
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
        let item = self.store.save(&item, FIELDS, at).await?;
        self.notify(Changed::Space(space_id));
        Ok(item)
    }

    /// Apply `patch`. With `if_match`, fails with [`ContentError::Conflict`]
    /// unless the item still has that etag, so edits made elsewhere are never
    /// silently overwritten.
    pub async fn update(&self, id: Uuid, patch: ItemPatch, if_match: Option<&str>) -> Result<Item> {
        let _guard = self.write_lock.lock().await;
        self.update_inner(id, patch, if_match, &self.clock.now()).await
    }

    /// Update (caller holds the write lock), stamping the written fields
    /// with `at`.
    async fn update_inner(&self, id: Uuid, patch: ItemPatch, if_match: Option<&str>, at: &Hlc) -> Result<Item> {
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
        item.updated_at = now();
        if space != from_space {
            let moving = self.store.descendants(id).await?;
            self.store.move_to_space(&moving, space).await?;
            self.notify(Changed::Space(from_space));
        }
        let item = self.store.save(&item, &patch.fields(), at).await?;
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
    pub async fn import_item(&self, item: &Item) -> Result<Imported> {
        let _guard = self.write_lock.lock().await;
        if self.store.is_deleted(item.id).await? {
            return Ok(Imported::Deleted);
        }
        let existing = self.store.get(item.id, false).await?;
        if existing.as_ref().is_some_and(|e| e.space_id != item.space_id) {
            return Ok(Imported::OtherSpace);
        }
        self.store.save(item, FIELDS, &self.clock.now()).await?;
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
