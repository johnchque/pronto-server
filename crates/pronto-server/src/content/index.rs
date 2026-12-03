//! `index.db`: a queryable copy of the vault, plus sync bookkeeping.
//!
//! It survives restarts; on start it is reconciled with the files (see
//! `Content::open`). Its schema lives here, in code. When [`SCHEMA_VERSION`]
//! changes, or the file is lost, it is rebuilt from the vault with a new
//! *epoch*, which tells devices to do a full resync. Nothing in it is
//! content: the vault stays the source of truth.
//!
//! One `items` table holds all four kinds ("single-table inheritance"): they
//! share most fields and are often queried together (search, project
//! contents, folder moves, sync). Per-kind rules are enforced with `CHECK`
//! constraints, and per-kind queries use partial indexes.
//!
//! Paths are relative to the vault root with `/` separators.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use chrono::{DateTime, Days, NaiveDate, Utc};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{QueryBuilder, Sqlite, SqlitePool};
use uuid::Uuid;

use pronto_vault::{Kind, Priority, Status, When};

use super::Item;
use super::hlc::Hlc;

/// Bump when the schema below changes: the index is then rebuilt.
const SCHEMA_VERSION: i64 = 2;

const SCHEMA: &str = r#"
CREATE TABLE items (
    id          TEXT PRIMARY KEY,
    kind        TEXT NOT NULL CHECK (kind IN ('project', 'task', 'event', 'note')),
    space       TEXT NOT NULL,          -- top-level vault folder
    path        TEXT NOT NULL UNIQUE,
    project_id  TEXT,                   -- for projects: the parent project
    title       TEXT NOT NULL,
    section     TEXT,
    -- tasks
    parent_id   TEXT,
    status      TEXT CHECK (status IN ('todo', 'done', 'cancelled')),
    priority    INTEGER CHECK (priority BETWEEN 1 AND 4),   -- 1 low … 4 urgent
    due         TEXT,
    scheduled   TEXT,
    completed   TEXT,
    -- events
    start_at    TEXT,
    end_at      TEXT,
    timezone    TEXT,
    location    TEXT,
    -- tasks and events
    repeat      TEXT,
    -- projects
    color       TEXT,
    sections    TEXT,                   -- JSON array, in display order
    -- all
    created     TEXT,
    updated_at  TEXT NOT NULL,
    etag        TEXT NOT NULL,
    extra       TEXT NOT NULL,          -- JSON object: properties Pronto doesn't interpret
    tags_text   TEXT NOT NULL,          -- tags joined by spaces, for full-text search only
    body        TEXT NOT NULL,

    CHECK (kind = 'task' OR (parent_id IS NULL AND status IS NULL AND priority IS NULL
                             AND due IS NULL AND scheduled IS NULL AND completed IS NULL)),
    CHECK (kind <> 'task' OR status IS NOT NULL),
    CHECK (kind = 'event' OR (start_at IS NULL AND end_at IS NULL AND timezone IS NULL AND location IS NULL)),
    CHECK (kind <> 'event' OR start_at IS NOT NULL),
    CHECK (kind IN ('task', 'event') OR repeat IS NULL),
    CHECK (kind = 'project' OR (color IS NULL AND sections IS NULL)),
    CHECK (kind <> 'project' OR section IS NULL)
);
CREATE INDEX items_space_kind ON items(space, kind);
CREATE INDEX items_project    ON items(project_id);
CREATE INDEX items_parent     ON items(parent_id) WHERE kind = 'task';
CREATE INDEX tasks_open_dated ON items(space, coalesce(scheduled, due)) WHERE kind = 'task' AND status = 'todo';
CREATE INDEX events_by_start  ON items(space, start_at) WHERE kind = 'event';

CREATE TABLE item_tags (
    item_id  TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    tag      TEXT NOT NULL,
    PRIMARY KEY (item_id, tag)
);
CREATE INDEX item_tags_tag ON item_tags(tag COLLATE NOCASE);

-- Full-text search over title, body and tags. Accents are ignored
-- (`cafe` finds `Café`). Kept in sync with `items` by the triggers below.
CREATE VIRTUAL TABLE items_fts USING fts5(
    title, body, tags_text,
    content = 'items', content_rowid = 'rowid',
    tokenize = 'unicode61 remove_diacritics 2'
);
CREATE TRIGGER items_ai AFTER INSERT ON items BEGIN
    INSERT INTO items_fts (rowid, title, body, tags_text) VALUES (new.rowid, new.title, new.body, new.tags_text);
END;
CREATE TRIGGER items_ad AFTER DELETE ON items BEGIN
    INSERT INTO items_fts (items_fts, rowid, title, body, tags_text)
    VALUES ('delete', old.rowid, old.title, old.body, old.tags_text);
END;
CREATE TRIGGER items_au AFTER UPDATE ON items BEGIN
    INSERT INTO items_fts (items_fts, rowid, title, body, tags_text)
    VALUES ('delete', old.rowid, old.title, old.body, old.tags_text);
    INSERT INTO items_fts (rowid, title, body, tags_text) VALUES (new.rowid, new.title, new.body, new.tags_text);
END;

-- Sync bookkeeping ----------------------------------------------------------

-- `epoch`: identifies this index; a rebuilt index gets a new one.
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);

-- The latest change of every item, ever: devices pull "changes after seq N".
-- Deleted items stay as tombstones so devices learn about the deletion.
CREATE TABLE changes (
    item_id TEXT PRIMARY KEY,
    seq     INTEGER NOT NULL UNIQUE,
    space   TEXT NOT NULL,
    kind    TEXT NOT NULL,
    deleted INTEGER NOT NULL
);
CREATE INDEX changes_space_seq ON changes(space, seq);

-- When each field of each item was last written (hybrid logical clock), so
-- concurrent edits merge field by field, latest edit winning.
CREATE TABLE field_clocks (
    item_id TEXT NOT NULL,
    field   TEXT NOT NULL,
    clock   TEXT NOT NULL,
    PRIMARY KEY (item_id, field)
);

-- The last pushed change applied for each device (makes pushes idempotent).
CREATE TABLE sync_clients (
    device_id        TEXT PRIMARY KEY,
    last_mutation_id INTEGER NOT NULL
);
"#;

pub struct Index {
    pool: SqlitePool,
    epoch: String,
}

/// One entry of the change log.
#[derive(Debug, Clone)]
pub struct Change {
    pub item_id: Uuid,
    pub seq: i64,
    pub kind: Kind,
    pub deleted: bool,
}

/// Which items to list. `None` means "don't filter on this".
#[derive(Debug, Default, Clone)]
pub struct Filter {
    pub spaces: Vec<String>,
    pub kind: Option<Kind>,
    /// `Some(None)`: items without a project (for projects: top-level ones).
    pub project: Option<Option<Uuid>>,
    /// Tasks: `Some(None)` = top-level tasks only.
    pub parent: Option<Option<Uuid>>,
    /// `Some(None)`: items without a section.
    pub section: Option<Option<String>>,
    pub status: Option<Status>,
    pub priority: Option<Priority>,
    /// Case-insensitive, like Obsidian tags.
    pub tag: Option<String>,
    /// Coarse date window (a day of slack each side, so time zones can be
    /// applied exactly afterwards): tasks by `scheduled`/`due`, events by the
    /// days they cover.
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    /// Load bodies (they can be large; lists leave them out by default).
    pub with_body: bool,
}

/// A search hit: the item and an excerpt of its body around the match,
/// with matches wrapped in `<mark>…</mark>`.
pub struct Hit {
    pub item: Item,
    pub snippet: String,
}

impl Index {
    /// Open the index, rebuilding it (with a new epoch) if it's missing or
    /// was made by a different schema version. Returns whether it's new.
    pub async fn open(path: &Path) -> anyhow::Result<(Self, bool)> {
        let pool = connect(path).await?;
        let version: i64 = sqlx::query_scalar("PRAGMA user_version").fetch_one(&pool).await?;
        let pool = if version == SCHEMA_VERSION {
            pool
        } else {
            pool.close().await;
            for suffix in ["", "-wal", "-shm"] {
                let file = format!("{}{suffix}", path.display());
                match std::fs::remove_file(&file) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        return Err(e).with_context(|| format!("removing old index {file}"));
                    }
                    _ => {}
                }
            }
            let pool = connect(path).await?;
            sqlx::raw_sql(SCHEMA).execute(&pool).await?;
            sqlx::query("INSERT INTO meta (key, value) VALUES ('epoch', ?)")
                .bind(Uuid::now_v7().simple().to_string())
                .execute(&pool)
                .await?;
            sqlx::raw_sql(&format!("PRAGMA user_version = {SCHEMA_VERSION}")).execute(&pool).await?;
            pool
        };
        let epoch: String = sqlx::query_scalar("SELECT value FROM meta WHERE key = 'epoch'").fetch_one(&pool).await?;
        Ok((Self { pool, epoch }, version != SCHEMA_VERSION))
    }

    /// Identifies this index. Cursors from another epoch mean "start over".
    pub fn epoch(&self) -> &str {
        &self.epoch
    }

    /// Every item, with bodies (used to reconcile with the vault on start).
    pub async fn all(&self) -> sqlx::Result<Vec<Item>> {
        let rows: Vec<Row> = sqlx::query_as(&select(true, "items i")).fetch_all(&self.pool).await?;
        rows.into_iter().map(Row::into_item).collect()
    }

    /// Insert or replace an item, and log the change.
    pub async fn upsert(&self, item: &Item) -> sqlx::Result<()> {
        let mut tx = self.pool.begin().await?;
        // A stale row may still claim this path (e.g. a file replaced on disk).
        sqlx::query("DELETE FROM items WHERE id = ?1 OR path = ?2")
            .bind(item.id.to_string())
            .bind(&item.path)
            .execute(&mut *tx)
            .await?;
        insert(&mut tx, item).await?;
        log_change(&mut tx, item.id, &item.space, item.kind, false).await?;
        tx.commit().await
    }

    pub async fn get(&self, id: Uuid, with_body: bool) -> sqlx::Result<Option<Item>> {
        let row: Option<Row> = sqlx::query_as(&format!("{} WHERE i.id = ?", select(with_body, "items i")))
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
        row.map(Row::into_item).transpose()
    }

    /// Matching items, in path order (callers sort for display).
    pub async fn list(&self, filter: &Filter) -> sqlx::Result<Vec<Item>> {
        if filter.spaces.is_empty() {
            return Ok(Vec::new());
        }
        let mut q: QueryBuilder<Sqlite> = QueryBuilder::new(select(filter.with_body, "items i"));
        q.push(" WHERE ");
        push_filter(&mut q, filter);
        q.push(" ORDER BY i.path");
        let rows: Vec<Row> = q.build_query_as().fetch_all(&self.pool).await?;
        rows.into_iter().map(Row::into_item).collect()
    }

    /// Full-text search, best matches first. `query` is FTS5 syntax; build it
    /// with [`fts_query`].
    pub async fn search(&self, query: &str, filter: &Filter, limit: u32) -> sqlx::Result<Vec<Hit>> {
        if filter.spaces.is_empty() {
            return Ok(Vec::new());
        }
        let mut q: QueryBuilder<Sqlite> = QueryBuilder::new(search_select(filter.with_body));
        q.push_bind(query.to_owned()).push(" AND ");
        push_filter(&mut q, filter);
        // Title matches count most, then tags, then body.
        q.push(" ORDER BY bm25(items_fts, 10.0, 1.0, 5.0) LIMIT ").push_bind(limit);
        let rows: Vec<HitRow> = q.build_query_as().fetch_all(&self.pool).await?;
        rows.into_iter().map(|r| Ok(Hit { snippet: r.snippet, item: r.row.into_item()? })).collect()
    }

    /// Ids of the direct subtasks of `id`.
    pub async fn children(&self, id: Uuid) -> sqlx::Result<Vec<Uuid>> {
        let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM items WHERE kind = 'task' AND parent_id = ?")
            .bind(id.to_string())
            .fetch_all(&self.pool)
            .await?;
        Ok(ids.iter().filter_map(|s| s.parse().ok()).collect())
    }

    /// Ancestor chain of a task via `parent_id`, nearest first (bounded, so a
    /// cycle made by hand-editing can't loop forever).
    pub async fn parent_chain(&self, start: Uuid) -> sqlx::Result<Vec<Uuid>> {
        let mut chain = Vec::new();
        let mut current = Some(start);
        while let Some(id) = current.take() {
            if chain.contains(&id) || chain.len() > 1000 {
                break;
            }
            chain.push(id);
            let parent: Option<Option<String>> = sqlx::query_scalar("SELECT parent_id FROM items WHERE id = ?")
                .bind(id.to_string())
                .fetch_optional(&self.pool)
                .await?;
            current = parent.flatten().and_then(|p| p.parse().ok());
        }
        Ok(chain)
    }

    /// Remove an item, leaving a tombstone in the change log.
    pub async fn delete(&self, id: Uuid) -> sqlx::Result<()> {
        let mut tx = self.pool.begin().await?;
        delete_one(&mut tx, id).await?;
        tx.commit().await
    }

    /// Remove everything inside folder `dir`, leaving tombstones.
    pub async fn delete_under(&self, dir: &str) -> sqlx::Result<()> {
        let mut tx = self.pool.begin().await?;
        let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM items WHERE substr(path, 1, length(?1)) = ?1")
            .bind(format!("{dir}/"))
            .fetch_all(&mut *tx)
            .await?;
        for id in ids.iter().filter_map(|s| s.parse().ok()) {
            delete_one(&mut tx, id).await?;
        }
        tx.commit().await
    }

    /// A folder was renamed or moved: rewrite the paths of everything in it
    /// (each counts as a change, since `path` is part of every item).
    pub async fn move_dir(&self, from: &str, to: &str) -> sqlx::Result<()> {
        let mut tx = self.pool.begin().await?;
        let moved: Vec<(String, String, String)> = sqlx::query_as(
            "UPDATE items SET path = ?2 || substr(path, length(?1) + 1) WHERE substr(path, 1, length(?1)) = ?1
             RETURNING id, space, kind",
        )
        .bind(format!("{from}/"))
        .bind(format!("{to}/"))
        .fetch_all(&mut *tx)
        .await?;
        for (id, space, kind) in moved {
            if let (Ok(id), Ok(kind)) = (id.parse(), kind.parse()) {
                log_change(&mut tx, id, &space, kind, false).await?;
            }
        }
        tx.commit().await
    }

    // ---------- sync ----------

    /// Highest change number so far (0 when empty).
    pub async fn max_seq(&self) -> sqlx::Result<i64> {
        sqlx::query_scalar("SELECT coalesce(max(seq), 0) FROM changes").fetch_one(&self.pool).await
    }

    /// Changes after `after` in `spaces`, oldest first.
    pub async fn changes_since(&self, after: i64, spaces: &[String], limit: u32) -> sqlx::Result<Vec<Change>> {
        if spaces.is_empty() {
            return Ok(Vec::new());
        }
        let mut q: QueryBuilder<Sqlite> =
            QueryBuilder::new("SELECT item_id, seq, kind, deleted FROM changes WHERE seq > ");
        q.push_bind(after).push(" AND space IN (");
        let mut list = q.separated(", ");
        for space in spaces {
            list.push_bind(space.clone());
        }
        q.push(") ORDER BY seq LIMIT ").push_bind(limit);
        let rows: Vec<(String, i64, String, bool)> = q.build_query_as().fetch_all(&self.pool).await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, seq, kind, deleted)| {
                Some(Change { item_id: id.parse().ok()?, seq, kind: kind.parse().ok()?, deleted })
            })
            .collect())
    }

    /// Whether `id` existed once and was deleted.
    pub async fn is_deleted(&self, id: Uuid) -> sqlx::Result<bool> {
        let deleted: Option<bool> = sqlx::query_scalar("SELECT deleted FROM changes WHERE item_id = ?")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
        Ok(deleted == Some(true))
    }

    /// When each field of `id` was last written.
    pub async fn clocks(&self, id: Uuid) -> sqlx::Result<HashMap<String, Hlc>> {
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT field, clock FROM field_clocks WHERE item_id = ?")
            .bind(id.to_string())
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().filter_map(|(field, clock)| Some((field, clock.parse().ok()?))).collect())
    }

    /// Record that `fields` of `id` were written at `clock`.
    pub async fn set_clocks(&self, id: Uuid, fields: &[&str], clock: &Hlc) -> sqlx::Result<()> {
        let mut tx = self.pool.begin().await?;
        for field in fields {
            sqlx::query(
                "INSERT INTO field_clocks (item_id, field, clock) VALUES (?, ?, ?)
                 ON CONFLICT (item_id, field) DO UPDATE SET clock = excluded.clock",
            )
            .bind(id.to_string())
            .bind(field)
            .bind(clock.to_string())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await
    }

    pub async fn last_mutation_id(&self, device_id: &str) -> sqlx::Result<i64> {
        let id: Option<i64> = sqlx::query_scalar("SELECT last_mutation_id FROM sync_clients WHERE device_id = ?")
            .bind(device_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(id.unwrap_or(0))
    }

    pub async fn set_last_mutation_id(&self, device_id: &str, id: i64) -> sqlx::Result<()> {
        sqlx::query(
            "INSERT INTO sync_clients (device_id, last_mutation_id) VALUES (?, ?)
             ON CONFLICT (device_id) DO UPDATE SET last_mutation_id = max(last_mutation_id, excluded.last_mutation_id)",
        )
        .bind(device_id)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

async fn connect(path: &Path) -> anyhow::Result<SqlitePool> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        // It holds sync state now, so writes must survive crashes. (A power
        // cut can still lose the last moments; cursors from "the future"
        // are detected and answered with a full resync.)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5));
    Ok(SqlitePoolOptions::new().max_connections(8).connect_with(options).await?)
}

/// Give `id` the next change number. Each item keeps only its latest change.
async fn log_change(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    id: Uuid,
    space: &str,
    kind: Kind,
    deleted: bool,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO changes (item_id, seq, space, kind, deleted)
         VALUES (?1, (SELECT coalesce(max(seq), 0) + 1 FROM changes), ?2, ?3, ?4)
         ON CONFLICT (item_id) DO UPDATE SET seq = excluded.seq, space = excluded.space,
                                             kind = excluded.kind, deleted = excluded.deleted",
    )
    .bind(id.to_string())
    .bind(space)
    .bind(kind.as_str())
    .bind(deleted)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn delete_one(tx: &mut sqlx::Transaction<'_, Sqlite>, id: Uuid) -> sqlx::Result<()> {
    let row: Option<(String, String)> = sqlx::query_as("DELETE FROM items WHERE id = ? RETURNING space, kind")
        .bind(id.to_string())
        .fetch_optional(&mut **tx)
        .await?;
    if let Some((space, kind)) = row
        && let Ok(kind) = kind.parse()
    {
        log_change(tx, id, &space, kind, true).await?;
    }
    sqlx::query("DELETE FROM field_clocks WHERE item_id = ?").bind(id.to_string()).execute(&mut **tx).await?;
    Ok(())
}

/// Every item column, selected from `from` (which must alias items as `i`).
const COLUMNS: &str = "i.id, i.kind, i.space, i.path, i.project_id, i.title, i.section, i.parent_id, i.status,
    i.priority, i.due, i.scheduled, i.completed, i.start_at, i.end_at, i.timezone, i.location, i.repeat,
    i.color, i.sections, i.created, i.updated_at, i.etag, i.extra,
    (SELECT json_group_array(tag) FROM
        (SELECT tag FROM item_tags t WHERE t.item_id = i.id ORDER BY t.position)) AS tags";

fn body_column(with_body: bool) -> &'static str {
    if with_body { "i.body" } else { "NULL" }
}

fn select(with_body: bool, from: &str) -> String {
    format!("SELECT {COLUMNS}, {} AS body FROM {from}", body_column(with_body))
}

/// Search query up to `MATCH `; the caller binds the query next.
fn search_select(with_body: bool) -> String {
    format!(
        "SELECT {COLUMNS}, {} AS body, snippet(items_fts, 1, '<mark>', '</mark>', '…', 16) AS snippet
         FROM items_fts JOIN items i ON i.rowid = items_fts.rowid
         WHERE items_fts MATCH ",
        body_column(with_body)
    )
}

/// `WHERE` conditions for `filter`, on table alias `i`.
fn push_filter(q: &mut QueryBuilder<Sqlite>, filter: &Filter) {
    q.push("i.space IN (");
    let mut spaces = q.separated(", ");
    for space in &filter.spaces {
        spaces.push_bind(space.clone());
    }
    q.push(")");
    if let Some(kind) = filter.kind {
        q.push(" AND i.kind = ").push_bind(kind.as_str());
    }
    match &filter.project {
        Some(Some(id)) => {
            q.push(" AND i.project_id = ").push_bind(id.to_string());
        }
        Some(None) => {
            q.push(" AND i.project_id IS NULL");
        }
        None => {}
    }
    match &filter.parent {
        Some(Some(id)) => {
            q.push(" AND i.parent_id = ").push_bind(id.to_string());
        }
        Some(None) => {
            q.push(" AND i.parent_id IS NULL");
        }
        None => {}
    }
    match &filter.section {
        Some(Some(name)) => {
            q.push(" AND i.section = ").push_bind(name.clone());
        }
        Some(None) => {
            q.push(" AND i.section IS NULL");
        }
        None => {}
    }
    if let Some(status) = filter.status {
        q.push(" AND i.status = ").push_bind(status.as_str());
    }
    if let Some(priority) = filter.priority {
        q.push(" AND i.priority = ").push_bind(priority_rank(priority));
    }
    if let Some(tag) = &filter.tag {
        q.push(" AND EXISTS (SELECT 1 FROM item_tags t WHERE t.item_id = i.id AND t.tag = ")
            .push_bind(tag.clone())
            .push(" COLLATE NOCASE)");
    }
    if filter.date_from.is_some() || filter.date_to.is_some() {
        let from = filter.date_from.and_then(|d| d.checked_sub_days(Days::new(1))).map(|d| d.to_string());
        let to = filter.date_to.and_then(|d| d.checked_add_days(Days::new(1))).map(|d| d.to_string());
        // Dates are stored in their written form, whose first 10 characters
        // are always the calendar date.
        let (first_day, last_day) = match filter.kind {
            Some(Kind::Event) => ("substr(i.start_at, 1, 10)", "substr(coalesce(i.end_at, i.start_at), 1, 10)"),
            _ => ("substr(coalesce(i.scheduled, i.due), 1, 10)", "substr(coalesce(i.scheduled, i.due), 1, 10)"),
        };
        q.push(format!(" AND {first_day} IS NOT NULL"));
        if let Some(from) = from {
            q.push(format!(" AND {last_day} >= ")).push_bind(from);
        }
        if let Some(to) = to {
            q.push(format!(" AND {first_day} <= ")).push_bind(to);
        }
    }
}

/// Turn what a person typed into a safe FTS5 query: every word must match,
/// and the last one may be a prefix (search as you type). FTS5 operators in
/// the input are treated as plain text. `None` if there's nothing to search.
pub fn fts_query(input: &str) -> Option<String> {
    let words: Vec<&str> = input.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).take(20).collect();
    let (last, rest) = words.split_last()?;
    let mut query: Vec<String> = rest.iter().map(|w| format!("\"{w}\"")).collect();
    query.push(format!("\"{last}\"*"));
    Some(query.join(" "))
}

fn priority_rank(p: Priority) -> i64 {
    match p {
        Priority::Low => 1,
        Priority::Medium => 2,
        Priority::High => 3,
        Priority::Urgent => 4,
    }
}

fn priority_from_rank(rank: i64) -> Option<Priority> {
    [Priority::Low, Priority::Medium, Priority::High, Priority::Urgent].get(usize::try_from(rank - 1).ok()?).copied()
}

#[derive(sqlx::FromRow)]
struct Row {
    id: String,
    kind: String,
    space: String,
    path: String,
    project_id: Option<String>,
    title: String,
    section: Option<String>,
    parent_id: Option<String>,
    status: Option<String>,
    priority: Option<i64>,
    due: Option<String>,
    scheduled: Option<String>,
    completed: Option<String>,
    start_at: Option<String>,
    end_at: Option<String>,
    timezone: Option<String>,
    location: Option<String>,
    repeat: Option<String>,
    color: Option<String>,
    sections: Option<String>,
    created: Option<String>,
    updated_at: DateTime<Utc>,
    etag: String,
    extra: String,
    tags: String,
    body: Option<String>,
}

#[derive(sqlx::FromRow)]
struct HitRow {
    #[sqlx(flatten)]
    row: Row,
    snippet: String,
}

fn decode<E: Into<Box<dyn std::error::Error + Send + Sync>>>(e: E) -> sqlx::Error {
    sqlx::Error::Decode(e.into())
}

impl Row {
    fn into_item(self) -> sqlx::Result<Item> {
        let when = |s: Option<String>| s.and_then(|s| s.parse::<When>().ok());
        let uuid = |s: Option<String>| s.and_then(|s| s.parse::<Uuid>().ok());
        Ok(Item {
            id: self.id.parse().map_err(decode)?,
            kind: self.kind.parse().map_err(|()| decode(format!("bad kind {:?}", self.kind)))?,
            title: self.title,
            space: self.space,
            path: self.path,
            project_id: uuid(self.project_id),
            parent_id: uuid(self.parent_id),
            status: self.status.and_then(|s| s.parse().ok()),
            priority: self.priority.and_then(priority_from_rank),
            due: when(self.due),
            scheduled: when(self.scheduled),
            completed: when(self.completed),
            start: when(self.start_at),
            end: when(self.end_at),
            timezone: self.timezone,
            location: self.location,
            repeat: self.repeat,
            section: self.section,
            color: self.color,
            sections: self.sections.map(|s| serde_json::from_str(&s)).transpose().map_err(decode)?.unwrap_or_default(),
            tags: serde_json::from_str(&self.tags).map_err(decode)?,
            extra: serde_json::from_str(&self.extra).map_err(decode)?,
            created: when(self.created),
            updated_at: self.updated_at,
            etag: self.etag,
            body: self.body,
        })
    }
}

async fn insert(tx: &mut sqlx::Transaction<'_, Sqlite>, item: &Item) -> sqlx::Result<()> {
    let text = |w: Option<When>| w.map(|w| w.to_string());
    let encode = |e: serde_json::Error| sqlx::Error::Encode(e.into());
    let sections = match item.kind {
        Kind::Project => Some(serde_json::to_string(&item.sections).map_err(encode)?),
        _ => None,
    };
    sqlx::query(
        "INSERT INTO items (id, kind, space, path, project_id, title, section, parent_id, status, priority,
                            due, scheduled, completed, start_at, end_at, timezone, location, repeat,
                            color, sections, created, updated_at, etag, extra, tags_text, body)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(item.id.to_string())
    .bind(item.kind.as_str())
    .bind(&item.space)
    .bind(&item.path)
    .bind(item.project_id.map(|id| id.to_string()))
    .bind(&item.title)
    .bind(&item.section)
    .bind(item.parent_id.map(|id| id.to_string()))
    .bind(item.status.map(Status::as_str))
    .bind(item.priority.map(priority_rank))
    .bind(text(item.due))
    .bind(text(item.scheduled))
    .bind(text(item.completed))
    .bind(text(item.start))
    .bind(text(item.end))
    .bind(&item.timezone)
    .bind(&item.location)
    .bind(&item.repeat)
    .bind(&item.color)
    .bind(sections)
    .bind(text(item.created))
    .bind(item.updated_at)
    .bind(&item.etag)
    .bind(serde_json::to_string(&item.extra).map_err(encode)?)
    .bind(item.tags.join(" "))
    .bind(item.body.as_deref().unwrap_or(""))
    .execute(&mut **tx)
    .await?;
    for (position, tag) in item.tags.iter().enumerate() {
        // OR IGNORE: a hand-edited file may list the same tag twice.
        sqlx::query("INSERT OR IGNORE INTO item_tags (item_id, position, tag) VALUES (?, ?, ?)")
            .bind(item.id.to_string())
            .bind(position as i64)
            .bind(tag)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{fts_query, priority_from_rank, priority_rank};
    use pronto_vault::Priority;

    #[test]
    fn builds_safe_prefix_queries() {
        assert_eq!(fts_query("book fli").unwrap(), r#""book" "fli"*"#);
        assert_eq!(fts_query(r#"a" OR title:x*"#).unwrap(), r#""a" "OR" "title" "x"*"#);
        assert_eq!(fts_query("Café").unwrap(), r#""Café"*"#);
        assert_eq!(fts_query("  -- ** "), None);
    }

    #[test]
    fn priority_ranks_roundtrip() {
        for p in [Priority::Low, Priority::Medium, Priority::High, Priority::Urgent] {
            assert_eq!(priority_from_rank(priority_rank(p)), Some(p));
        }
        assert_eq!(priority_from_rank(0), None);
        assert_eq!(priority_from_rank(5), None);
    }
}
