//! Content: projects, tasks, events and notes.
//!
//! The vault (Markdown files) is the source of truth; [`index::Index`] is a
//! queryable copy in Postgres. Every change writes the file first, then
//! updates the store. (From M6.5 phase 2 on, the database becomes the source
//! of truth and the server stops writing files.)
//! Writes are serialized by one lock, so file operations never interleave.
//!
//! Before changing an item, the file is re-read from disk, so edits made by
//! other tools (Obsidian, an editor, git) to other fields are kept.
//!
//! Every write also records, per field, *when* it was written (a hybrid
//! logical clock, see [`hlc`]) and notifies listeners, which is what sync
//! ([`sync`]) builds on.

pub mod dates;
pub mod hlc;
pub mod index;
pub mod patch;
pub mod sync;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use tokio::sync::{Mutex, broadcast};
use tracing::{info, warn};
use uuid::Uuid;

use pronto_vault::fs::{etag, free_dir, free_name, free_path, move_to_trash, write_atomic};
use pronto_vault::title::{file_stem, slug};
use pronto_vault::{Document, Kind, PROJECT_FILE, Priority, ScanReport, Status, When, set_id};

use hlc::{Clock, Hlc};
use index::{Filter, Hit, Index};
use patch::{FIELDS, ItemPatch, clean_title};

/// Where items without a project are created, inside each space.
pub const INBOX: &str = "Inbox";
/// Where deleted files go, inside each space (same as Obsidian).
pub const TRASH: &str = ".trash";

/// One vault file, as the server works with it. Fields that don't apply to
/// the item's kind are always empty (the index enforces this); the API turns
/// an `Item` into a typed `Project`, `Task`, `Event` or `Note`.
#[derive(Debug, Clone)]
pub struct Item {
    pub id: Uuid,
    pub kind: Kind,
    pub title: String,
    /// Space folder.
    pub space: String,
    /// File path relative to the vault root.
    pub path: String,
    pub project_id: Option<Uuid>,
    pub parent_id: Option<Uuid>,
    /// Tasks only; `todo` when the file doesn't say.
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
    /// Properties Pronto doesn't interpret.
    pub extra: Map<String, Value>,
    pub created: Option<When>,
    pub updated_at: DateTime<Utc>,
    /// Changes whenever the item's file changes. Send it back as `If-Match`
    /// to make sure you don't overwrite someone else's edit.
    pub etag: String,
    /// The Markdown body, when it was loaded.
    pub body: Option<String>,
}

impl Item {
    /// Build from a parsed file. Properties that don't apply to the kind
    /// (e.g. a `due` typed into a note by hand) stay in the file but aren't
    /// part of the item.
    fn new(doc: &Document, id: Uuid, space: String, path: String, project_id: Option<Uuid>, title: String) -> Self {
        let (task, event, project) = (doc.kind == Kind::Task, doc.kind == Kind::Event, doc.kind == Kind::Project);
        let only = |applies: bool, w: Option<When>| if applies { w } else { None };
        let only_text = |applies: bool, s: &Option<String>| if applies { s.clone() } else { None };
        Self {
            id,
            kind: doc.kind,
            title,
            space,
            path,
            project_id,
            parent_id: if task { doc.parent } else { None },
            status: task.then(|| doc.status()),
            priority: if task { doc.priority } else { None },
            due: only(task, doc.due),
            scheduled: only(task, doc.scheduled),
            duration: if task { doc.duration } else { None },
            completed: only(task, doc.completed),
            start: only(event, doc.start),
            end: only(event, doc.end),
            timezone: only_text(event, &doc.timezone),
            location: only_text(event, &doc.location),
            repeat: only_text(task || event, &doc.repeat),
            section: only_text(!project, &doc.section),
            color: only_text(project, &doc.color),
            sections: if project { doc.sections.clone() } else { Vec::new() },
            tags: doc.tags.clone(),
            extra: yaml_to_json(&doc.extra),
            created: doc.created,
            updated_at: Utc::now(),
            etag: String::new(),
            body: Some(doc.body.clone()),
        }
    }
}

/// Extra properties as JSON. Values JSON can't hold (non-string keys, YAML
/// tags) are left out of the API view but stay in the file.
fn yaml_to_json(map: &serde_yaml::Mapping) -> Map<String, Value> {
    map.iter().filter_map(|(k, v)| Some((k.as_str()?.to_owned(), serde_json::to_value(v).ok()?))).collect()
}

#[derive(Debug)]
pub enum ContentError {
    NotFound,
    /// The request is wrong; `code` is the API error code.
    Invalid {
        code: &'static str,
        message: String,
    },
    /// `If-Match` didn't match: the file changed since the client read it.
    Conflict,
    /// The file on disk can't be parsed any more (e.g. broken by hand). It is
    /// left untouched.
    Unreadable(String),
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
    vault: PathBuf,
    index: Index,
    write_lock: Mutex<()>,
    clock: Clock,
    /// Sends the space folder of every change.
    changed: broadcast::Sender<String>,
}

impl Content {
    /// Open the store in `pool` (already migrated) and bring it up to date
    /// with the vault. Files without an id (or with a copied one) get a new id
    /// written into their frontmatter.
    pub async fn open(vault: PathBuf, pool: sqlx::PgPool) -> anyhow::Result<(Self, ScanReport)> {
        let index = Index::open(pool).await?;
        let (changed, _) = broadcast::channel(256);
        let content = Self { vault, index, write_lock: Mutex::new(()), clock: Clock::new("server"), changed };
        let report = content.reconcile().await?;
        Ok((content, report))
    }

    /// Compare the vault with the index and apply the differences: files
    /// added, edited, moved or removed while the server wasn't watching.
    /// Each difference becomes a change devices will pull.
    pub async fn reconcile(&self) -> anyhow::Result<ScanReport> {
        let _guard = self.write_lock.lock().await;
        let vault = self.vault.clone();
        let (report, items) = tokio::task::spawn_blocking(move || load_vault(&vault)).await??;
        let mut known: HashMap<Uuid, Item> = self.index.all().await?.into_iter().map(|i| (i.id, i)).collect();
        let now = self.clock.now();
        let (mut added, mut changed) = (0, 0);
        for item in items {
            match known.remove(&item.id) {
                None => {
                    self.index.upsert(&item).await?;
                    self.index.set_clocks(item.id, FIELDS, &now).await?;
                    added += 1;
                }
                Some(old) => {
                    let fields = changed_fields(&old, &item);
                    if !fields.is_empty() || old.etag != item.etag || old.path != item.path || old.space != item.space {
                        self.index.upsert(&item).await?;
                        self.index.set_clocks(item.id, &fields, &now).await?;
                        changed += 1;
                    }
                }
            }
        }
        let removed = known.len();
        for id in known.into_keys() {
            self.index.delete(id).await?;
        }
        info!(added, changed, removed, "index is up to date with the vault");
        Ok(report)
    }

    /// Listen for changes: receives the space folder of each change.
    pub fn subscribe(&self) -> broadcast::Receiver<String> {
        self.changed.subscribe()
    }

    fn notify(&self, space: &str) {
        // No listeners is fine.
        let _ = self.changed.send(space.to_owned());
    }

    /// An item, with its body if `with_body`.
    pub async fn get(&self, id: Uuid, with_body: bool) -> Result<Option<Item>> {
        Ok(self.index.get(id, with_body).await?)
    }

    pub async fn list(&self, filter: &Filter) -> Result<Vec<Item>> {
        Ok(self.index.list(filter).await?)
    }

    /// Full-text search; see [`index::fts_query`] for how input is read.
    pub async fn search(&self, input: &str, filter: &Filter, limit: u32) -> Result<Vec<Hit>> {
        match index::fts_query(input) {
            Some(query) => Ok(self.index.search(&query, filter, limit).await?),
            None => Ok(Vec::new()),
        }
    }

    pub async fn create(&self, space: &str, kind: Kind, patch: ItemPatch) -> Result<Item> {
        let _guard = self.write_lock.lock().await;
        self.create_inner(space, kind, patch, None, &self.clock.now()).await
    }

    /// Create (caller holds the write lock), stamping every field with `at`.
    async fn create_inner(
        &self,
        space: &str,
        kind: Kind,
        patch: ItemPatch,
        id: Option<Uuid>,
        at: &Hlc,
    ) -> Result<Item> {
        let item = self.create_file(space, kind, patch, id).await?;
        self.index.set_clocks(item.id, FIELDS, at).await?;
        self.notify(space);
        Ok(item)
    }

    async fn create_file(&self, space: &str, kind: Kind, patch: ItemPatch, id: Option<Uuid>) -> Result<Item> {
        let title = clean_title(patch.title.as_deref().unwrap_or(""))?;
        if kind == Kind::Event && !matches!(patch.start, Some(Some(_))) {
            return Err(ContentError::invalid("start_required", "Events need a `start`."));
        }

        let mut project = match patch.project_id {
            Some(Some(id)) => Some(self.project_in(id, space).await?),
            _ => None,
        };
        if let Some(Some(parent_id)) = patch.parent_id {
            let parent = self.check_parent(parent_id, space, None).await?;
            // Subtasks live with their parent unless told otherwise.
            if patch.project_id.is_none()
                && let Some(pid) = parent.project_id
            {
                project = Some(self.project_in(pid, space).await?);
            }
        }

        let dir = match (&project, kind) {
            (Some(p), _) => self.own_dir(p),
            (None, Kind::Project) => self.vault.join(space),
            (None, _) => self.vault.join(space).join(INBOX),
        };
        let mut doc = Document::new(kind);
        if id.is_some() {
            doc.id = id;
        }
        patch::apply(&mut doc, &patch)?;

        let written = blocking({
            let title = title.clone();
            move || {
                let path = if kind == Kind::Project {
                    // The folder gets a slug now and keeps it, even when renamed.
                    let folder = free_dir(&dir, &slug(&title))?;
                    fs::create_dir_all(&folder)?;
                    folder.join(PROJECT_FILE)
                } else {
                    fs::create_dir_all(&dir)?;
                    free_path(&dir, &file_stem(&title))?
                };
                write_doc(doc, path, &title)
            }
        })
        .await?;
        self.index_written(written, &title, project.map(|p| p.id), space).await
    }

    /// Apply `patch`. With `if_match`, fails with [`ContentError::Conflict`]
    /// unless the file on disk still has that etag (so edits made elsewhere,
    /// including outside Pronto, are never silently overwritten).
    pub async fn update(&self, id: Uuid, patch: ItemPatch, if_match: Option<&str>) -> Result<Item> {
        let _guard = self.write_lock.lock().await;
        self.update_inner(id, patch, if_match, &self.clock.now()).await
    }

    /// Update (caller holds the write lock), stamping the written fields
    /// with `at`.
    async fn update_inner(&self, id: Uuid, patch: ItemPatch, if_match: Option<&str>, at: &Hlc) -> Result<Item> {
        let fields = patch.fields();
        let item = self.update_file(id, patch, if_match).await?;
        self.index.set_clocks(id, &fields, at).await?;
        self.notify(&item.space);
        Ok(item)
    }

    async fn update_file(&self, id: Uuid, patch: ItemPatch, if_match: Option<&str>) -> Result<Item> {
        let current = self.index.get(id, false).await?.ok_or(ContentError::NotFound)?;
        let (mut doc, disk_etag) = self.read_current(&current).await?;
        if if_match.is_some_and(|expected| expected != disk_etag) {
            return Err(ContentError::Conflict);
        }
        let path = self.abs(&current.path);
        let old_stem = file_stem_of(&path);
        let title = match &patch.title {
            Some(t) => clean_title(t)?,
            // From the file just read, not the index, which may be stale.
            None => doc.title.clone().unwrap_or_else(|| match doc.kind {
                Kind::Project => file_name(&parent_of(&path)),
                _ => old_stem.clone(),
            }),
        };
        if let Some(Some(parent_id)) = patch.parent_id {
            self.check_parent(parent_id, &current.space, Some(id)).await?;
        }
        patch::apply(&mut doc, &patch)?;
        if doc.kind == Kind::Event && doc.start.is_none() {
            return Err(ContentError::invalid("start_required", "Events need a `start`."));
        }

        // `None`: stays where it is. `Some(None)`: leaves its project.
        let target: Option<Option<Item>> = match patch.project_id {
            Some(Some(pid)) if Some(pid) == current.project_id => None,
            Some(Some(pid)) => Some(Some(self.project_in(pid, &current.space).await?)),
            Some(None) if current.project_id.is_some() => Some(None),
            _ => None,
        };
        if doc.kind == Kind::Project {
            return self.update_project(&current, doc, &title, target).await;
        }
        let relocate = patch.title.is_some() || target.is_some();

        let cur_dir = parent_of(&path);
        let (dir, project_id) = match target {
            None => (cur_dir.clone(), current.project_id),
            Some(None) => (self.vault.join(&current.space).join(INBOX), None),
            Some(Some(p)) => (self.own_dir(&p), Some(p.id)),
        };
        let written = blocking({
            let title = title.clone();
            move || {
                let desired = file_stem(&title);
                let new_path = if !relocate || (dir == cur_dir && desired == old_stem) {
                    path.clone()
                } else {
                    fs::create_dir_all(&dir)?;
                    free_name(&dir, &desired, ".md", (dir == cur_dir).then_some(path.as_path()))?
                };
                if new_path != path {
                    fs::rename(&path, &new_path)?;
                }
                write_doc(doc, new_path, &title)
            }
        })
        .await?;
        self.index_written(written, &title, project_id, &current.space).await
    }

    /// A project's folder keeps its name when the project is renamed (only
    /// `title` changes). Moving it into another project moves the folder.
    async fn update_project(
        &self,
        current: &Item,
        doc: Document,
        title: &str,
        target: Option<Option<Item>>,
    ) -> Result<Item> {
        let path = self.abs(&current.path);
        let old_dir = parent_of(&path);
        // Where the folder should end up (its parent folder), if it moves.
        let (dest, parent_project) = match target {
            None => (None, current.project_id),
            Some(None) => (Some(self.vault.join(&current.space)), None),
            Some(Some(p)) => {
                let dest = self.own_dir(&p);
                if dest.starts_with(&old_dir) {
                    return Err(ContentError::invalid("project_cycle", "A project can't be moved into itself."));
                }
                (Some(dest), Some(p.id))
            }
        };

        let (new_dir, written) = blocking({
            let (old_dir, title) = (old_dir.clone(), title.to_owned());
            move || {
                let new_dir = match dest {
                    Some(dest) => free_dir(&dest, &file_name(&old_dir))?,
                    None => old_dir.clone(),
                };
                if new_dir != old_dir {
                    fs::rename(&old_dir, &new_dir)?;
                }
                let file = new_dir.join(path.file_name().expect("project file has a name"));
                Ok((new_dir, write_doc(doc, file, &title)?))
            }
        })
        .await?;
        if new_dir != old_dir {
            self.index.move_dir(&self.rel(&old_dir)?, &self.rel(&new_dir)?).await?;
        }
        self.index_written(written, title, parent_project, &current.space).await
    }

    /// Move the item's file (or a project's whole folder) to the space's
    /// `.trash/`. Nothing is destroyed. A task's subtasks go with it.
    /// `if_match` works as in [`Content::update`].
    pub async fn delete(&self, id: Uuid, if_match: Option<&str>) -> Result<()> {
        let _guard = self.write_lock.lock().await;
        self.delete_inner(id, if_match).await
    }

    /// Delete (caller holds the write lock).
    async fn delete_inner(&self, id: Uuid, if_match: Option<&str>) -> Result<()> {
        let space = self.delete_files(id, if_match).await?;
        self.notify(&space);
        Ok(())
    }

    /// Returns the space the item was in.
    async fn delete_files(&self, id: Uuid, if_match: Option<&str>) -> Result<String> {
        let current = self.index.get(id, false).await?.ok_or(ContentError::NotFound)?;
        let space = current.space.clone();
        if let Some(expected) = if_match {
            let (_, disk_etag) = self.read_current(&current).await?;
            if expected != disk_etag {
                return Err(ContentError::Conflict);
            }
        }
        let trash = self.vault.join(&current.space).join(TRASH);

        if current.kind == Kind::Project {
            let dir = parent_of(&self.abs(&current.path));
            blocking({
                let dir = dir.clone();
                move || {
                    if dir.exists() {
                        move_to_trash(&dir, &trash)?;
                    }
                    Ok(())
                }
            })
            .await?;
            self.index.delete_under(&self.rel(&dir)?).await?;
            self.index.delete(id).await?;
            return Ok(space);
        }

        // The task and all its descendants (bounded against hand-made cycles).
        let mut doomed = vec![current];
        let mut next = 0;
        while next < doomed.len() && doomed.len() < 10_000 {
            for child in self.index.children(doomed[next].id).await? {
                if !doomed.iter().any(|d| d.id == child)
                    && let Some(item) = self.index.get(child, false).await?
                {
                    doomed.push(item);
                }
            }
            next += 1;
        }
        let paths: Vec<PathBuf> = doomed.iter().map(|i| self.abs(&i.path)).collect();
        blocking(move || {
            for path in paths {
                if path.exists() {
                    move_to_trash(&path, &trash)?;
                }
            }
            Ok(())
        })
        .await?;
        for item in doomed {
            self.index.delete(item.id).await?;
        }
        Ok(space)
    }

    // ---------- helpers ----------

    /// Record a freshly written file in the index.
    async fn index_written(
        &self,
        Written { path, doc, etag }: Written,
        title: &str,
        project_id: Option<Uuid>,
        space: &str,
    ) -> Result<Item> {
        let id = doc.id.expect("documents being written always have an id");
        let mut item = Item::new(&doc, id, space.to_owned(), self.rel(&path)?, project_id, title.to_owned());
        item.etag = etag;
        self.index.upsert(&item).await?;
        Ok(item)
    }

    /// Re-read an item's file, so changes made outside Pronto aren't lost.
    /// Returns the document and the file's current etag.
    async fn read_current(&self, item: &Item) -> Result<(Document, String)> {
        let path = self.abs(&item.path);
        let name = file_name(&path);
        let text = blocking(move || match fs::read_to_string(&path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        })
        .await?;
        let Some(text) = text else {
            self.index.delete(item.id).await?;
            return Err(ContentError::NotFound);
        };
        let doc = Document::parse(&text).map_err(|e| ContentError::Unreadable(format!("{}: {e}", item.path)))?.document;
        if doc.id != Some(item.id) {
            return Err(ContentError::Unreadable(format!("{} no longer has this item's id", item.path)));
        }
        Ok((doc, etag(&name, text.as_bytes())))
    }

    async fn project_in(&self, id: Uuid, space: &str) -> Result<Item> {
        match self.index.get(id, false).await? {
            Some(p) if p.kind == Kind::Project && p.space == space => Ok(p),
            _ => Err(ContentError::invalid("invalid_project", "No such project in this space.")),
        }
    }

    async fn check_parent(&self, parent: Uuid, space: &str, this: Option<Uuid>) -> Result<Item> {
        let item =
            self.index.get(parent, false).await?.filter(|p| p.kind == Kind::Task && p.space == space).ok_or_else(
                || ContentError::invalid("invalid_parent", "The parent must be a task in the same space."),
            )?;
        if let Some(this) = this
            && self.index.parent_chain(parent).await?.contains(&this)
        {
            return Err(ContentError::invalid("parent_cycle", "A task can't be its own ancestor."));
        }
        Ok(item)
    }

    fn abs(&self, rel: &str) -> PathBuf {
        self.vault.join(rel)
    }

    fn rel(&self, abs: &Path) -> Result<String> {
        abs.strip_prefix(&self.vault)
            .ok()
            .and_then(Path::to_str)
            .map(str::to_owned)
            .ok_or_else(|| ContentError::Internal(anyhow::anyhow!("path outside vault: {}", abs.display())))
    }

    /// A project's own folder.
    fn own_dir(&self, project: &Item) -> PathBuf {
        parent_of(&self.abs(&project.path))
    }
}

/// Which fields differ between two versions of an item (used when a file was
/// changed outside Pronto, to stamp only what actually changed).
fn changed_fields(old: &Item, new: &Item) -> Vec<&'static str> {
    let diffs = [
        ("title", old.title != new.title),
        ("body", old.body != new.body),
        ("project_id", old.project_id != new.project_id),
        ("parent_id", old.parent_id != new.parent_id),
        ("section", old.section != new.section),
        ("status", old.status != new.status),
        ("priority", old.priority != new.priority),
        ("due", old.due != new.due),
        ("scheduled", old.scheduled != new.scheduled),
        ("duration_minutes", old.duration != new.duration),
        ("completed", old.completed != new.completed),
        ("start", old.start != new.start),
        ("end", old.end != new.end),
        ("timezone", old.timezone != new.timezone),
        ("location", old.location != new.location),
        ("repeat", old.repeat != new.repeat),
        ("color", old.color != new.color),
        ("sections", old.sections != new.sections),
        ("tags", old.tags != new.tags),
        ("extra", old.extra != new.extra),
    ];
    diffs.into_iter().filter(|(_, differs)| *differs).map(|(name, _)| name).collect()
}

/// A file Pronto just wrote.
struct Written {
    path: PathBuf,
    doc: Document,
    etag: String,
}

/// Run file system work on the blocking pool, so slow disks never stall the
/// async worker threads that serve other requests.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|e| ContentError::Internal(e.into()))?
}

/// Write `doc` to `path` (blocking). Projects always store their `title`;
/// other items only when the file name can't carry it.
fn write_doc(mut doc: Document, path: PathBuf, title: &str) -> Result<Written> {
    let needs_title = doc.kind == Kind::Project || file_stem_of(&path) != title;
    doc.title = needs_title.then(|| title.to_owned());
    let text = doc.to_markdown();
    write_atomic(&path, text.as_bytes())?;
    let etag = etag(&file_name(&path), text.as_bytes());
    Ok(Written { path, doc, etag })
}

fn parent_of(path: &Path) -> PathBuf {
    path.parent().map(Path::to_path_buf).unwrap_or_default()
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn file_stem_of(path: &Path) -> String {
    path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Scan the vault, give ids to files that lack one, and turn every file into
/// an index row.
fn load_vault(vault: &Path) -> anyhow::Result<(ScanReport, Vec<Item>)> {
    let mut report = pronto_vault::scan(vault)?;

    // When files share an id, the oldest one is the original and keeps it;
    // the copies (e.g. "Duplicate file" in Obsidian) get new ids.
    let age = |rel: &PathBuf| {
        let meta = fs::metadata(vault.join(rel)).ok();
        let time = meta.and_then(|m| m.created().or_else(|_| m.modified()).ok());
        (time, rel.clone())
    };
    let copies: HashSet<PathBuf> = report
        .duplicate_ids
        .values()
        .flat_map(|paths| {
            let mut paths = paths.clone();
            paths.sort_by_key(age);
            paths.into_iter().skip(1)
        })
        .collect();
    for file in &mut report.files {
        if file.document.id.is_some() && !copies.contains(&file.path) {
            continue;
        }
        let full = vault.join(&file.path);
        let result = fs::read_to_string(&full).and_then(|text| {
            let id = Uuid::now_v7();
            let text = set_id(&text, id);
            write_atomic(&full, text.as_bytes()).map(|()| (id, etag(&file_name(&full), text.as_bytes())))
        });
        match result {
            Ok((id, new_etag)) => {
                info!(path = %file.path.display(), %id, "assigned id");
                file.document.id = Some(id);
                file.etag = new_etag;
            }
            Err(e) => warn!(path = %file.path.display(), "can't assign an id, skipping: {e}"),
        }
    }
    report.duplicate_ids.clear();

    let project_ids: HashMap<PathBuf, Uuid> =
        report.files.iter().filter_map(|f| Some((f.own_project_dir()?.to_path_buf(), f.document.id?))).collect();

    let mut items = Vec::with_capacity(report.files.len());
    let mut invalid = Vec::new();
    for f in &report.files {
        let Some(id) = f.document.id else { continue };
        if f.document.kind == Kind::Event && f.document.start.is_none() {
            invalid.push(pronto_vault::scan::ScanError {
                path: f.path.clone(),
                message: "event has no valid `start`; it's left out until one is added".into(),
            });
            continue;
        }
        let Some(path) = f.path.to_str() else {
            warn!(path = %f.path.display(), "file name isn't valid UTF-8, skipping");
            continue;
        };
        let project_id = f.project_dir.as_ref().and_then(|d| project_ids.get(d)).copied();
        let mut item = Item::new(&f.document, id, f.space.clone(), path.to_owned(), project_id, f.title.clone());
        item.etag = f.etag.clone();
        if let Ok(modified) = fs::metadata(vault.join(&f.path)).and_then(|m| m.modified()) {
            item.updated_at = modified.into();
        }
        items.push(item);
    }
    report.errors.extend(invalid);
    Ok((report, items))
}
