//! The item store in Postgres: a queryable copy of the vault, plus sync
//! bookkeeping (the change log and per-field clocks).
//!
//! The schema is in `migrations/0001_init.sql`. Until M6.5 phase 2 the vault
//! is still the source of truth: on start the store is reconciled with the
//! files (see `Content::open`).
//!
//! Paths are relative to the vault root with `/` separators.

use std::collections::HashMap;

use chrono::{DateTime, Days, NaiveDate, Utc};
use serde_json::{Map, Value};
use sqlx::types::Json;
// Dynamic SQL here is built only from constants in this file; values are
// always bound.
use sqlx::{AssertSqlSafe, PgPool, Postgres, QueryBuilder, Transaction};
use uuid::Uuid;

use pronto_vault::{Kind, Priority, Status, When};

use super::Item;
use super::hlc::Hlc;

/// Advisory lock taken by every transaction that logs a change, before it
/// draws a sequence number, and held until it commits. Sequence numbers then
/// become visible in order, so a device pulling "after N" never skips one
/// that commits late. (Any constant unique in the app.)
const CHANGE_LOG_LOCK: i64 = 0x7072_6f6e_746f_0002;

pub struct Index {
    pool: PgPool,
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
    /// Use the store in `pool` (already migrated).
    pub async fn open(pool: PgPool) -> anyhow::Result<Self> {
        let epoch: String = sqlx::query_scalar("SELECT value FROM meta WHERE key = 'epoch'").fetch_one(&pool).await?;
        Ok(Self { pool, epoch })
    }

    /// Identifies this database's history. Cursors from another epoch mean
    /// "start over".
    pub fn epoch(&self) -> &str {
        &self.epoch
    }

    /// Every item, with bodies (used to reconcile with the vault on start).
    pub async fn all(&self) -> sqlx::Result<Vec<Item>> {
        let rows: Vec<Row> = sqlx::query_as(AssertSqlSafe(select(true, "items i"))).fetch_all(&self.pool).await?;
        rows.into_iter().map(Row::into_item).collect()
    }

    /// Insert or replace an item, and log the change.
    pub async fn upsert(&self, item: &Item) -> sqlx::Result<()> {
        let mut tx = self.begin_write().await?;
        // A stale row may still claim this path (e.g. a file replaced on disk).
        sqlx::query("DELETE FROM items WHERE path = $1 AND id <> $2")
            .bind(&item.path)
            .bind(item.id)
            .execute(&mut *tx)
            .await?;
        upsert_row(&mut tx, item).await?;
        log_change(&mut tx, item.id, &item.space, item.kind, false).await?;
        tx.commit().await
    }

    pub async fn get(&self, id: Uuid, with_body: bool) -> sqlx::Result<Option<Item>> {
        let row: Option<Row> =
            sqlx::query_as(AssertSqlSafe(format!("{} WHERE i.id = $1", select(with_body, "items i"))))
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        row.map(Row::into_item).transpose()
    }

    /// Matching items, in path order (callers sort for display).
    pub async fn list(&self, filter: &Filter) -> sqlx::Result<Vec<Item>> {
        if filter.spaces.is_empty() {
            return Ok(Vec::new());
        }
        let mut q: QueryBuilder<Postgres> = QueryBuilder::new(select(filter.with_body, "items i"));
        q.push(" WHERE ");
        push_filter(&mut q, filter);
        q.push(" ORDER BY i.path");
        let rows: Vec<Row> = q.build_query_as().fetch_all(&self.pool).await?;
        rows.into_iter().map(Row::into_item).collect()
    }

    /// Full-text search, best matches first. `query` is `tsquery` syntax;
    /// build it with [`fts_query`].
    pub async fn search(&self, query: &str, filter: &Filter, limit: u32) -> sqlx::Result<Vec<Hit>> {
        if filter.spaces.is_empty() {
            return Ok(Vec::new());
        }
        let mut q: QueryBuilder<Postgres> = QueryBuilder::new("WITH q AS (SELECT to_tsquery('pronto', ");
        q.push_bind(query.to_owned()).push(") AS query) ");
        q.push(search_select(filter.with_body));
        q.push(" WHERE i.search @@ q.query AND ");
        push_filter(&mut q, filter);
        // Title matches count most, then tags, then body (weights A, B, C).
        q.push(" ORDER BY ts_rank(i.search, q.query) DESC, i.path LIMIT ").push_bind(i64::from(limit));
        let rows: Vec<HitRow> = q.build_query_as().fetch_all(&self.pool).await?;
        rows.into_iter().map(|r| Ok(Hit { snippet: r.snippet, item: r.row.into_item()? })).collect()
    }

    /// Ids of the direct subtasks of `id`.
    pub async fn children(&self, id: Uuid) -> sqlx::Result<Vec<Uuid>> {
        sqlx::query_scalar("SELECT id FROM items WHERE kind = 'task' AND parent_id = $1")
            .bind(id)
            .fetch_all(&self.pool)
            .await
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
            let parent: Option<Option<Uuid>> = sqlx::query_scalar("SELECT parent_id FROM items WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
            current = parent.flatten();
        }
        Ok(chain)
    }

    /// Remove an item, leaving a tombstone in the change log.
    pub async fn delete(&self, id: Uuid) -> sqlx::Result<()> {
        let mut tx = self.begin_write().await?;
        delete_one(&mut tx, id).await?;
        tx.commit().await
    }

    /// Remove everything inside folder `dir`, leaving tombstones.
    pub async fn delete_under(&self, dir: &str) -> sqlx::Result<()> {
        let mut tx = self.begin_write().await?;
        let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM items WHERE starts_with(path, $1)")
            .bind(format!("{dir}/"))
            .fetch_all(&mut *tx)
            .await?;
        for id in ids {
            delete_one(&mut tx, id).await?;
        }
        tx.commit().await
    }

    /// A folder was renamed or moved: rewrite the paths of everything in it
    /// (each counts as a change, since `path` is part of every item).
    pub async fn move_dir(&self, from: &str, to: &str) -> sqlx::Result<()> {
        let mut tx = self.begin_write().await?;
        let moved: Vec<(Uuid, String, String)> = sqlx::query_as(
            "UPDATE items SET path = $2 || substr(path, length($1) + 1) WHERE starts_with(path, $1)
             RETURNING id, space, kind",
        )
        .bind(format!("{from}/"))
        .bind(format!("{to}/"))
        .fetch_all(&mut *tx)
        .await?;
        for (id, space, kind) in moved {
            if let Ok(kind) = kind.parse() {
                log_change(&mut tx, id, &space, kind, false).await?;
            }
        }
        tx.commit().await
    }

    /// A transaction for writes that log changes: it holds the change-log
    /// lock until it commits (see [`CHANGE_LOG_LOCK`]).
    async fn begin_write(&self) -> sqlx::Result<Transaction<'static, Postgres>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(CHANGE_LOG_LOCK).execute(&mut *tx).await?;
        Ok(tx)
    }

    // ---------- sync ----------

    /// Highest change number so far (0 when empty).
    pub async fn max_seq(&self) -> sqlx::Result<i64> {
        sqlx::query_scalar("SELECT coalesce(max(seq), 0)::bigint FROM changes").fetch_one(&self.pool).await
    }

    /// Changes after `after` in `spaces`, oldest first.
    pub async fn changes_since(&self, after: i64, spaces: &[String], limit: u32) -> sqlx::Result<Vec<Change>> {
        if spaces.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<(Uuid, i64, String, bool)> = sqlx::query_as(
            "SELECT item_id, seq, kind, deleted FROM changes WHERE seq > $1 AND space = ANY($2) ORDER BY seq LIMIT $3",
        )
        .bind(after)
        .bind(spaces)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(item_id, seq, kind, deleted)| {
                Some(Change { item_id, seq, kind: kind.parse().ok()?, deleted })
            })
            .collect())
    }

    /// Whether `id` existed once and was deleted.
    pub async fn is_deleted(&self, id: Uuid) -> sqlx::Result<bool> {
        let deleted: Option<bool> = sqlx::query_scalar("SELECT deleted FROM changes WHERE item_id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(deleted == Some(true))
    }

    /// When each field of `id` was last written.
    pub async fn clocks(&self, id: Uuid) -> sqlx::Result<HashMap<String, Hlc>> {
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT field, clock FROM field_clocks WHERE item_id = $1")
            .bind(id)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().filter_map(|(field, clock)| Some((field, clock.parse().ok()?))).collect())
    }

    /// Record that `fields` of `id` were written at `clock`.
    pub async fn set_clocks(&self, id: Uuid, fields: &[&str], clock: &Hlc) -> sqlx::Result<()> {
        sqlx::query(
            "INSERT INTO field_clocks (item_id, field, clock) SELECT $1, f, $3 FROM unnest($2::text[]) AS f
             ON CONFLICT (item_id, field) DO UPDATE SET clock = excluded.clock",
        )
        .bind(id)
        .bind(fields)
        .bind(clock.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn last_mutation_id(&self, device_id: Uuid) -> sqlx::Result<i64> {
        let id: Option<i64> = sqlx::query_scalar("SELECT last_mutation_id FROM sync_clients WHERE device_id = $1")
            .bind(device_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(id.unwrap_or(0))
    }

    pub async fn set_last_mutation_id(&self, device_id: Uuid, id: i64) -> sqlx::Result<()> {
        sqlx::query(
            "INSERT INTO sync_clients (device_id, last_mutation_id) VALUES ($1, $2)
             ON CONFLICT (device_id) DO UPDATE
             SET last_mutation_id = greatest(sync_clients.last_mutation_id, excluded.last_mutation_id)",
        )
        .bind(device_id)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

/// Give `id` the next change number. Each item keeps only its latest change.
async fn log_change(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    space: &str,
    kind: Kind,
    deleted: bool,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO changes (item_id, seq, space, kind, deleted) VALUES ($1, nextval('change_seq'), $2, $3, $4)
         ON CONFLICT (item_id) DO UPDATE SET seq = excluded.seq, space = excluded.space,
                                             kind = excluded.kind, deleted = excluded.deleted",
    )
    .bind(id)
    .bind(space)
    .bind(kind.as_str())
    .bind(deleted)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Remove a row and log the deletion. Its field clocks go with it.
async fn delete_one(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> sqlx::Result<()> {
    let row: Option<(String, String)> = sqlx::query_as("DELETE FROM items WHERE id = $1 RETURNING space, kind")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    if let Some((space, kind)) = row
        && let Ok(kind) = kind.parse()
    {
        log_change(tx, id, &space, kind, true).await?;
    }
    Ok(())
}

/// Every item column, selected from `from` (which must alias items as `i`).
const COLUMNS: &str = "i.id, i.kind, i.space, i.path, i.project_id, i.title, i.section, i.parent_id, i.status,
    i.priority, i.due, i.scheduled, i.duration, i.completed, i.start_at, i.end_at, i.timezone, i.location, i.repeat,
    i.color, i.sections, i.created, i.updated_at, i.etag, i.extra, i.tags";

fn body_column(with_body: bool) -> &'static str {
    if with_body { "i.body" } else { "NULL" }
}

fn select(with_body: bool, from: &str) -> String {
    format!("SELECT {COLUMNS}, {} AS body FROM {from}", body_column(with_body))
}

/// Search select over `items i` and the query `q.query`; the caller adds the
/// conditions. The snippet is a short excerpt of the body around the match.
fn search_select(with_body: bool) -> String {
    format!(
        "SELECT {COLUMNS}, {} AS body,
                ts_headline('pronto', i.body, q.query,
                    'StartSel=<mark>, StopSel=</mark>, MaxWords=16, MinWords=6, MaxFragments=1, FragmentDelimiter=…')
                    AS snippet
         FROM items i, q",
        body_column(with_body)
    )
}

/// `WHERE` conditions for `filter`, on table alias `i`.
fn push_filter(q: &mut QueryBuilder<Postgres>, filter: &Filter) {
    q.push("i.space = ANY(").push_bind(filter.spaces.clone()).push(")");
    if let Some(kind) = filter.kind {
        q.push(" AND i.kind = ").push_bind(kind.as_str());
    }
    match &filter.project {
        Some(Some(id)) => {
            q.push(" AND i.project_id = ").push_bind(*id);
        }
        Some(None) => {
            q.push(" AND i.project_id IS NULL");
        }
        None => {}
    }
    match &filter.parent {
        Some(Some(id)) => {
            q.push(" AND i.parent_id = ").push_bind(*id);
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
        q.push(" AND i.tag_keys @> ARRAY[").push_bind(tag.to_lowercase()).push("]");
    }
    if filter.date_from.is_some() || filter.date_to.is_some() {
        let from = filter.date_from.and_then(|d| d.checked_sub_days(Days::new(1))).map(|d| d.to_string());
        let to = filter.date_to.and_then(|d| d.checked_add_days(Days::new(1))).map(|d| d.to_string());
        // Dates are stored in their written form, whose first 10 characters
        // are always the calendar date.
        let (first_day, last_day) = match filter.kind {
            Some(Kind::Event) => ("left(i.start_at, 10)", "left(coalesce(i.end_at, i.start_at), 10)"),
            _ => ("left(coalesce(i.scheduled, i.due), 10)", "left(coalesce(i.scheduled, i.due), 10)"),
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

/// Turn what a person typed into a safe `tsquery`: every word must match,
/// and the last one may be a prefix (search as you type). Only letters and
/// digits are kept, so operators in the input are treated as plain text.
/// `None` if there's nothing to search.
pub fn fts_query(input: &str) -> Option<String> {
    let words: Vec<&str> = input.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).take(20).collect();
    let (last, rest) = words.split_last()?;
    let mut query: Vec<String> = rest.iter().map(|w| format!("'{w}'")).collect();
    query.push(format!("'{last}':*"));
    Some(query.join(" & "))
}

fn priority_rank(p: Priority) -> i16 {
    match p {
        Priority::Low => 1,
        Priority::Medium => 2,
        Priority::High => 3,
        Priority::Urgent => 4,
    }
}

fn priority_from_rank(rank: i16) -> Option<Priority> {
    [Priority::Low, Priority::Medium, Priority::High, Priority::Urgent].get(usize::try_from(rank - 1).ok()?).copied()
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    kind: String,
    space: String,
    path: String,
    project_id: Option<Uuid>,
    title: String,
    section: Option<String>,
    parent_id: Option<Uuid>,
    status: Option<String>,
    priority: Option<i16>,
    due: Option<String>,
    scheduled: Option<String>,
    duration: Option<i32>,
    completed: Option<String>,
    start_at: Option<String>,
    end_at: Option<String>,
    timezone: Option<String>,
    location: Option<String>,
    repeat: Option<String>,
    color: Option<String>,
    sections: Option<Vec<String>>,
    created: Option<String>,
    updated_at: DateTime<Utc>,
    etag: String,
    extra: Json<Map<String, Value>>,
    tags: Vec<String>,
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
        Ok(Item {
            id: self.id,
            kind: self.kind.parse().map_err(|()| decode(format!("bad kind {:?}", self.kind)))?,
            title: self.title,
            space: self.space,
            path: self.path,
            project_id: self.project_id,
            parent_id: self.parent_id,
            status: self.status.and_then(|s| s.parse().ok()),
            priority: self.priority.and_then(priority_from_rank),
            due: when(self.due),
            scheduled: when(self.scheduled),
            duration: self.duration.and_then(|d| u32::try_from(d).ok()),
            completed: when(self.completed),
            start: when(self.start_at),
            end: when(self.end_at),
            timezone: self.timezone,
            location: self.location,
            repeat: self.repeat,
            section: self.section,
            color: self.color,
            sections: self.sections.unwrap_or_default(),
            tags: self.tags,
            extra: self.extra.0,
            created: when(self.created),
            updated_at: self.updated_at,
            etag: self.etag,
            body: self.body,
        })
    }
}

/// Insert `item`, or overwrite the row with its id.
async fn upsert_row(tx: &mut Transaction<'_, Postgres>, item: &Item) -> sqlx::Result<()> {
    let text = |w: Option<When>| w.map(|w| w.to_string());
    let sections = (item.kind == Kind::Project).then(|| item.sections.clone());
    let tag_keys: Vec<String> = item.tags.iter().map(|t| t.to_lowercase()).collect();
    sqlx::query(
        "INSERT INTO items (id, kind, space, path, project_id, title, section, parent_id, status, priority,
                            due, scheduled, duration, completed, start_at, end_at, timezone, location, repeat,
                            color, sections, created, updated_at, etag, extra, tags, tag_keys, tags_text, body)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20,
                 $21, $22, $23, $24, $25, $26, $27, $28, $29)
         ON CONFLICT (id) DO UPDATE SET
             kind = excluded.kind, space = excluded.space, path = excluded.path,
             project_id = excluded.project_id, title = excluded.title, section = excluded.section,
             parent_id = excluded.parent_id, status = excluded.status, priority = excluded.priority,
             due = excluded.due, scheduled = excluded.scheduled, duration = excluded.duration,
             completed = excluded.completed, start_at = excluded.start_at, end_at = excluded.end_at,
             timezone = excluded.timezone, location = excluded.location, repeat = excluded.repeat,
             color = excluded.color, sections = excluded.sections, created = excluded.created,
             updated_at = excluded.updated_at, etag = excluded.etag, extra = excluded.extra,
             tags = excluded.tags, tag_keys = excluded.tag_keys, tags_text = excluded.tags_text,
             body = excluded.body",
    )
    .bind(item.id)
    .bind(item.kind.as_str())
    .bind(&item.space)
    .bind(&item.path)
    .bind(item.project_id)
    .bind(&item.title)
    .bind(&item.section)
    .bind(item.parent_id)
    .bind(item.status.map(Status::as_str))
    .bind(item.priority.map(priority_rank))
    .bind(text(item.due))
    .bind(text(item.scheduled))
    .bind(item.duration.and_then(|d| i32::try_from(d).ok()))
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
    .bind(Json(&item.extra))
    .bind(&item.tags)
    .bind(tag_keys)
    .bind(item.tags.join(" "))
    .bind(item.body.as_deref().unwrap_or(""))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{fts_query, priority_from_rank, priority_rank};
    use pronto_vault::Priority;

    #[test]
    fn builds_safe_prefix_queries() {
        assert_eq!(fts_query("book fli").unwrap(), "'book' & 'fli':*");
        assert_eq!(fts_query("a' | !title:x*").unwrap(), "'a' & 'title' & 'x':*");
        assert_eq!(fts_query("Café").unwrap(), "'Café':*");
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
