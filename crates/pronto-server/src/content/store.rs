//! The item store in Postgres: projects, tasks, events and notes (the source
//! of truth), plus sync bookkeeping (the change log and per-field clocks).
//!
//! The schema is in `migrations/` (0001 and the changes after it).

use std::collections::HashMap;

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::{Map, Value};
use sqlx::types::Json;
// Dynamic SQL here is built only from constants in this file; values are
// always bound.
use sqlx::{AssertSqlSafe, PgPool, Postgres, QueryBuilder, Transaction};
use uuid::Uuid;

pub use crate::model::{CheckinState, SyncKind};
use sqlx::postgres::types::PgInterval;

use crate::model::{Duration, Kind, Period, Priority, RepeatFrom, Status, When};

use super::Item;
use super::hlc::Hlc;

/// Advisory lock taken by every transaction that logs a change, before it
/// draws a sequence number, and held until it commits. Sequence numbers then
/// become visible in order, so a device pulling "after N" never skips one
/// that commits late. (Any constant unique in the app.)
const CHANGE_LOG_LOCK: i64 = 0x7072_6f6e_746f_0002;

pub struct Store {
    pool: PgPool,
    epoch: String,
}

/// One entry of the change log.
#[derive(Debug, Clone)]
pub struct Change {
    /// The item's id, or the check-in's.
    pub item_id: Uuid,
    pub seq: i64,
    pub kind: SyncKind,
    /// Gone from this space: deleted, or moved to another space.
    pub removed: bool,
}

/// One record per item and day: a repeating task's completion or skip (and
/// later a habit's check-in).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Checkin {
    pub id: Uuid,
    pub item_id: Uuid,
    #[sqlx(try_from = "jiff_sqlx::Date")]
    pub day: Date,
    #[sqlx(try_from = "String")]
    pub state: CheckinState,
    pub amount: Option<i32>,
    pub note: Option<String>,
    pub by_user: Option<Uuid>,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub at: Timestamp,
    pub clock: String,
}

/// Fixed namespace for check-in ids (UUIDv5 of item id and day). Never change.
const CHECKIN_IDS: Uuid = Uuid::from_u128(0x1c4e_7b2a_9f30_4d61_8a5e_0b7c_2d94_e613);

impl Checkin {
    /// The id every device computes for `item`'s check-in on `day`.
    pub fn id_for(item: Uuid, day: Date) -> Uuid {
        Uuid::new_v5(&CHECKIN_IDS, format!("{item}/{day}").as_bytes())
    }
}

/// An item's state in a space, as the change log records it.
#[derive(Debug, Clone, Copy)]
enum State {
    Present,
    Deleted,
    /// It left this space for another one.
    Moved,
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            State::Present => "present",
            State::Deleted => "deleted",
            State::Moved => "moved",
        }
    }
}

/// Which items to list. `None` means "don't filter on this".
#[derive(Debug, Default, Clone)]
pub struct Filter {
    pub spaces: Vec<Uuid>,
    pub kind: Option<Kind>,
    /// `Some(None)`: items without a project (for projects: top-level ones).
    pub project: Option<Option<Uuid>>,
    /// Tasks: `Some(None)` = top-level tasks only.
    pub parent: Option<Option<Uuid>>,
    /// `Some(None)`: items without a section.
    pub section: Option<Option<String>>,
    pub status: Option<Status>,
    pub priority: Option<Priority>,
    /// Habits: archived or active ones only.
    pub archived: Option<bool>,
    /// Case-insensitive, like Obsidian tags.
    pub tag: Option<String>,
    /// Coarse date window (a day of slack each side, so time zones can be
    /// applied exactly afterwards): tasks by `start`/`due`, events by the
    /// days they cover.
    pub date_from: Option<Date>,
    pub date_to: Option<Date>,
    /// Load bodies (they can be large; lists leave them out by default).
    pub with_body: bool,
}

/// A search hit: the item and an excerpt of its body around the match,
/// with matches wrapped in `<mark>…</mark>`.
pub struct Hit {
    pub item: Item,
    pub snippet: String,
}

/// Which link to follow when walking up from an item.
#[derive(Debug, Clone, Copy)]
pub enum Link {
    /// A task's parent task.
    Parent,
    /// The project an item (or a nested project) is in.
    Project,
}

impl Store {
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

    /// Insert or overwrite `item`, log the change, record that `fields`
    /// were written at `clock`, and store `checkins` (completing a repeating
    /// task: the check-in and the advanced task), all in one transaction.
    /// Returns the item as stored (with its new version and ETag).
    pub async fn save(&self, item: &Item, fields: &[&str], clock: &Hlc, checkins: &[Checkin]) -> sqlx::Result<Item> {
        let mut tx = self.begin_write().await?;
        let version = upsert_row(&mut tx, item).await?;
        log_change(&mut tx, item.id, item.space_id, SyncKind::from(item.kind), State::Present).await?;
        for c in checkins {
            write_checkin(&mut tx, c, item.space_id).await?;
        }
        sqlx::query(
            "INSERT INTO field_clocks (item_id, field, clock) SELECT $1, f, $3 FROM unnest($2::text[]) AS f
             ON CONFLICT (item_id, field) DO UPDATE SET clock = excluded.clock",
        )
        .bind(item.id)
        .bind(fields)
        .bind(clock.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Item { etag: version.to_string(), ..item.clone() })
    }

    pub async fn get(&self, id: Uuid, with_body: bool) -> sqlx::Result<Option<Item>> {
        let row: Option<Row> = sqlx::query_as(AssertSqlSafe(format!("{} WHERE i.id = $1", select(with_body))))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.map(Row::into_item).transpose()
    }

    /// The items with these ids that exist, with bodies, in one query.
    pub async fn get_many(&self, ids: &[Uuid]) -> sqlx::Result<Vec<Item>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<Row> = sqlx::query_as(AssertSqlSafe(format!("{} WHERE i.id = ANY($1)", select(true))))
            .bind(ids)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(Row::into_item).collect()
    }

    /// Matching items, in no particular order (callers sort for display).
    pub async fn list(&self, filter: &Filter) -> sqlx::Result<Vec<Item>> {
        if filter.spaces.is_empty() {
            return Ok(Vec::new());
        }
        let mut q: QueryBuilder<Postgres> = QueryBuilder::new(select(filter.with_body));
        q.push(" WHERE ");
        push_filter(&mut q, filter);
        q.push(" ORDER BY i.id");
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
        q.push(" ORDER BY ts_rank(i.search, q.query) DESC, i.id LIMIT ").push_bind(i64::from(limit));
        let rows: Vec<HitRow> = q.build_query_as().fetch_all(&self.pool).await?;
        rows.into_iter().map(|r| Ok(Hit { snippet: r.snippet, item: r.row.into_item()? })).collect()
    }

    /// `id` and everything under it: a project's contents (nested projects
    /// included), a task's subtasks, an event series' overrides, at any depth.
    pub async fn descendants(&self, id: Uuid) -> sqlx::Result<Vec<Uuid>> {
        // UNION (not UNION ALL) also stops at cycles.
        sqlx::query_scalar(
            "WITH RECURSIVE d(id) AS (
                 SELECT $1::uuid
                 UNION
                 SELECT i.id FROM items i JOIN d ON i.project_id = d.id OR i.parent_id = d.id OR i.series_id = d.id
             )
             SELECT id FROM d",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await
    }

    /// `start` and the items above it via `link`, nearest first.
    pub async fn ancestors(&self, start: Uuid, link: Link) -> sqlx::Result<Vec<Uuid>> {
        let column = match link {
            Link::Parent => "parent_id",
            Link::Project => "project_id",
        };
        // `CYCLE` stops the walk if links were ever made into a loop.
        sqlx::query_scalar(AssertSqlSafe(format!(
            "WITH RECURSIVE up(id, depth) AS (
                 SELECT $1::uuid, 0
                 UNION ALL
                 SELECT i.{column}, up.depth + 1 FROM items i JOIN up ON i.id = up.id WHERE i.{column} IS NOT NULL
             ) CYCLE id SET is_cycle USING path
             SELECT id FROM up WHERE NOT is_cycle ORDER BY depth"
        )))
        .bind(start)
        .fetch_all(&self.pool)
        .await
    }

    /// Delete `ids` in one transaction, leaving a marker in the change log
    /// for each. Their field clocks go with them.
    pub async fn delete(&self, ids: &[Uuid]) -> sqlx::Result<()> {
        let mut tx = self.begin_write().await?;
        // Their check-ins go with them (foreign key); devices learn it too.
        let checkins: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT c.id, i.space_id FROM checkins c JOIN items i ON i.id = c.item_id WHERE c.item_id = ANY($1)",
        )
        .bind(ids)
        .fetch_all(&mut *tx)
        .await?;
        for (id, space_id) in checkins {
            log_change(&mut tx, id, space_id, SyncKind::Checkin, State::Deleted).await?;
        }
        let removed: Vec<(Uuid, Uuid, String)> =
            sqlx::query_as("DELETE FROM items WHERE id = ANY($1) RETURNING id, space_id, kind")
                .bind(ids)
                .fetch_all(&mut *tx)
                .await?;
        for (id, space_id, kind) in removed {
            if let Ok(kind) = kind.parse::<SyncKind>() {
                log_change(&mut tx, id, space_id, kind, State::Deleted).await?;
            }
        }
        tx.commit().await
    }

    /// Move `ids` to `space` in one transaction. For each item that changes
    /// space, the log gets a `moved` entry for the old space first, then a
    /// `present` one for the new space.
    pub async fn move_to_space(&self, ids: &[Uuid], space: Uuid) -> sqlx::Result<()> {
        let mut tx = self.begin_write().await?;
        let moved: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
            "UPDATE items i SET space_id = $2, version = i.version + 1
             FROM items old WHERE old.id = i.id AND i.id = ANY($1) AND i.space_id <> $2
             RETURNING i.id, old.space_id, i.kind",
        )
        .bind(ids)
        .bind(space)
        .fetch_all(&mut *tx)
        .await?;
        let mut froms = Vec::new();
        for (id, from, kind) in moved {
            if let Ok(kind) = kind.parse::<SyncKind>() {
                log_change(&mut tx, id, from, kind, State::Moved).await?;
                log_change(&mut tx, id, space, kind, State::Present).await?;
                froms.push((id, from));
            }
        }
        // Check-ins move with their items.
        for (item, from) in froms {
            let checkins: Vec<Uuid> =
                sqlx::query_scalar("SELECT id FROM checkins WHERE item_id = $1").bind(item).fetch_all(&mut *tx).await?;
            for id in checkins {
                log_change(&mut tx, id, from, SyncKind::Checkin, State::Moved).await?;
                log_change(&mut tx, id, space, SyncKind::Checkin, State::Present).await?;
            }
        }
        tx.commit().await
    }

    /// Whether `item` has a check-in for `day`.
    /// Store one check-in of an item in `space_id` (insert or replace).
    pub async fn put_checkin(&self, c: &Checkin, space_id: Uuid) -> sqlx::Result<()> {
        let mut tx = self.begin_write().await?;
        write_checkin(&mut tx, c, space_id).await?;
        tx.commit().await
    }

    /// Remove a check-in, leaving a delete marker for devices.
    pub async fn delete_checkin(&self, id: Uuid, space_id: Uuid) -> sqlx::Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query("DELETE FROM checkins WHERE id = $1").bind(id).execute(&mut *tx).await?;
        log_change(&mut tx, id, space_id, SyncKind::Checkin, State::Deleted).await?;
        tx.commit().await
    }

    pub async fn checkin_exists(&self, item: Uuid, day: Date) -> sqlx::Result<bool> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM checkins WHERE item_id = $1 AND day = $2)")
            .bind(item)
            .bind(jiff_sqlx::Date::from(day))
            .fetch_one(&self.pool)
            .await
    }

    /// `item`'s check-ins from `from` to `to` (inclusive, open ends allowed),
    /// oldest first.
    pub async fn checkins_of(&self, item: Uuid, from: Option<Date>, to: Option<Date>) -> sqlx::Result<Vec<Checkin>> {
        sqlx::query_as(
            "SELECT * FROM checkins WHERE item_id = $1
               AND ($2::date IS NULL OR day >= $2) AND ($3::date IS NULL OR day <= $3)
             ORDER BY day",
        )
        .bind(item)
        .bind(from.map(jiff_sqlx::Date::from))
        .bind(to.map(jiff_sqlx::Date::from))
        .fetch_all(&self.pool)
        .await
    }

    /// The check-ins with these ids that exist.
    pub async fn checkins_by_id(&self, ids: &[Uuid]) -> sqlx::Result<Vec<Checkin>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        sqlx::query_as("SELECT * FROM checkins WHERE id = ANY($1)").bind(ids).fetch_all(&self.pool).await
    }

    /// The occurrences (original starts) of these series that have overrides.
    pub async fn overridden(&self, series: &[Uuid]) -> sqlx::Result<Vec<(Uuid, String)>> {
        if series.is_empty() {
            return Ok(Vec::new());
        }
        sqlx::query_as("SELECT series_id, recurrence_id FROM items WHERE series_id = ANY($1)")
            .bind(series)
            .fetch_all(&self.pool)
            .await
    }

    /// Every item in `space`.
    pub async fn ids_in(&self, space: Uuid) -> sqlx::Result<Vec<Uuid>> {
        sqlx::query_scalar("SELECT id FROM items WHERE space_id = $1").bind(space).fetch_all(&self.pool).await
    }

    /// A transaction for writes that log changes: it holds the change-log
    /// lock until it commits (see [`CHANGE_LOG_LOCK`]).
    async fn begin_write(&self) -> sqlx::Result<Transaction<'static, Postgres>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(CHANGE_LOG_LOCK).execute(&mut *tx).await?;
        Ok(tx)
    }

    // ---------- sync ----------

    /// Highest change number so far (0 when empty), counting cleared
    /// markers: clearing must not make recent cursors look "from the future".
    pub async fn max_seq(&self) -> sqlx::Result<i64> {
        sqlx::query_scalar(
            "SELECT greatest(
                 coalesce(max(seq), 0),
                 (SELECT value::bigint FROM meta WHERE key = 'purged_seq'),
                 (SELECT coalesce(max(seq), 0) FROM user_settings)
             )
             FROM changes",
        )
        .fetch_one(&self.pool)
        .await
    }

    /// The highest change number of a delete marker that was cleared. A
    /// cursor before it may have missed a delete.
    pub async fn purged_seq(&self) -> sqlx::Result<i64> {
        let value: String =
            sqlx::query_scalar("SELECT value FROM meta WHERE key = 'purged_seq'").fetch_one(&self.pool).await?;
        Ok(value.parse().unwrap_or(0))
    }

    /// Clear delete markers older than `days`. Returns how many were cleared.
    pub async fn purge_markers(&self, days: u32) -> sqlx::Result<u64> {
        let mut tx = self.begin_write().await?;
        let (count, max): (i64, Option<i64>) = sqlx::query_as(
            "WITH gone AS (
                 DELETE FROM changes WHERE state <> 'present' AND changed_at < now() - make_interval(days => $1)
                 RETURNING seq
             )
             SELECT count(*), max(seq) FROM gone",
        )
        .bind(i32::try_from(days).unwrap_or(i32::MAX))
        .fetch_one(&mut *tx)
        .await?;
        if let Some(max) = max {
            sqlx::query("UPDATE meta SET value = greatest(value::bigint, $1)::text WHERE key = 'purged_seq'")
                .bind(max)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    /// Changes after `after` in `spaces`, oldest first.
    pub async fn changes_since(&self, after: i64, spaces: &[Uuid], limit: u32) -> sqlx::Result<Vec<Change>> {
        if spaces.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<(Uuid, i64, String, bool)> = sqlx::query_as(
            "SELECT item_id, seq, kind, state <> 'present' FROM changes WHERE seq > $1 AND space_id = ANY($2)
             ORDER BY seq LIMIT $3",
        )
        .bind(after)
        .bind(spaces)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(item_id, seq, kind, removed)| {
                Some(Change { item_id, seq, kind: kind.parse::<SyncKind>().ok()?, removed })
            })
            .collect())
    }

    /// Whether `id` existed once and was deleted.
    pub async fn is_deleted(&self, id: Uuid) -> sqlx::Result<bool> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM changes WHERE item_id = $1 AND state = 'deleted')")
            .bind(id)
            .fetch_one(&self.pool)
            .await
    }

    /// When each field of `id` was last written.
    pub async fn clocks(&self, id: Uuid) -> sqlx::Result<HashMap<String, Hlc>> {
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT field, clock FROM field_clocks WHERE item_id = $1")
            .bind(id)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().filter_map(|(field, clock)| Some((field, clock.parse().ok()?))).collect())
    }

    /// `user`'s stored settings, if they ever changed any.
    pub async fn settings(&self, user: Uuid) -> sqlx::Result<Option<SettingsRow>> {
        sqlx::query_as(
            "SELECT theme, time_zone, week_start, seq, version, updated_at FROM user_settings WHERE user_id = $1",
        )
        .bind(user)
        .fetch_optional(&self.pool)
        .await
    }

    /// When each of `user`'s settings was last written.
    pub async fn setting_clocks(&self, user: Uuid) -> sqlx::Result<HashMap<String, Hlc>> {
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT field, clock FROM setting_clocks WHERE user_id = $1")
            .bind(user)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().filter_map(|(field, clock)| Some((field, clock.parse().ok()?))).collect())
    }

    /// Store `user`'s settings with a new change number and version, and
    /// record that `fields` were written at `clock`.
    pub async fn save_settings(
        &self,
        user: Uuid,
        row: &SettingsRow,
        fields: &[&str],
        clock: &Hlc,
    ) -> sqlx::Result<SettingsRow> {
        let mut tx = self.begin_write().await?;
        let saved = sqlx::query_as(
            "INSERT INTO user_settings (user_id, theme, time_zone, week_start, seq, version, updated_at)
             VALUES ($1, $2, $3, $4, nextval('change_seq'), 1, now())
             ON CONFLICT (user_id) DO UPDATE SET
                 theme = excluded.theme, time_zone = excluded.time_zone, week_start = excluded.week_start,
                 seq = excluded.seq, version = user_settings.version + 1, updated_at = excluded.updated_at
             RETURNING theme, time_zone, week_start, seq, version, updated_at",
        )
        .bind(user)
        .bind(&row.theme)
        .bind(&row.time_zone)
        .bind(&row.week_start)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO setting_clocks (user_id, field, clock) SELECT $1, f, $3 FROM unnest($2::text[]) AS f
             ON CONFLICT (user_id, field) DO UPDATE SET clock = excluded.clock",
        )
        .bind(user)
        .bind(fields)
        .bind(clock.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(saved)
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

/// A `user_settings` row.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SettingsRow {
    pub theme: String,
    pub time_zone: Option<String>,
    pub week_start: String,
    pub seq: i64,
    pub version: i64,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub updated_at: Timestamp,
}

/// Give `id` the next change number in `space_id`. Each item keeps only its
/// latest change per space.
async fn log_change(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    space_id: Uuid,
    kind: SyncKind,
    state: State,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO changes (item_id, seq, space_id, kind, state, changed_at)
         VALUES ($1, nextval('change_seq'), $2, $3, $4, now())
         ON CONFLICT (item_id, space_id) DO UPDATE SET seq = excluded.seq, kind = excluded.kind,
                                                       state = excluded.state, changed_at = excluded.changed_at",
    )
    .bind(id)
    .bind(space_id)
    .bind(kind.as_str())
    .bind(state.as_str())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn write_checkin(tx: &mut Transaction<'_, Postgres>, c: &Checkin, space_id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO checkins (id, item_id, day, state, amount, note, by_user, at, clock)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         ON CONFLICT (item_id, day) DO UPDATE SET state = excluded.state, amount = excluded.amount,
             note = excluded.note, by_user = excluded.by_user, at = excluded.at, clock = excluded.clock",
    )
    .bind(c.id)
    .bind(c.item_id)
    .bind(jiff_sqlx::Date::from(c.day))
    .bind(c.state.as_str())
    .bind(c.amount)
    .bind(&c.note)
    .bind(c.by_user)
    .bind(jiff_sqlx::Timestamp::from(c.at))
    .bind(&c.clock)
    .execute(&mut **tx)
    .await?;
    log_change(tx, c.id, space_id, SyncKind::Checkin, State::Present).await
}

/// Every item column, from `items i`.
const COLUMNS: &str = "i.id, i.kind, i.space_id, i.project_id, i.title, i.section, i.parent_id, i.status,
    i.priority, i.start_date, i.start_time, i.due_date, i.due_time, i.time_zone, i.duration, i.estimated_duration,
    i.completed_at, i.location, i.recurrence_rule, i.recurrence_from, i.recurrence_id, i.excluded_recurrence_ids,
    i.recurrence_dates, i.series_id, i.uid,
    i.habit_times, i.habit_period, i.habit_goal, i.habit_unit, i.starts_on, i.archived,
    i.color, i.sections, i.created_at, i.updated_at, i.version, i.extra, i.tags";

fn body_column(with_body: bool) -> &'static str {
    if with_body { "i.body" } else { "NULL" }
}

fn select(with_body: bool) -> String {
    format!("SELECT {COLUMNS}, {} AS body FROM items i", body_column(with_body))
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
    q.push("i.space_id = ANY(").push_bind(filter.spaces.clone()).push(")");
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
    if let Some(archived) = filter.archived {
        q.push(" AND i.archived = ").push_bind(archived);
    }
    if let Some(priority) = filter.priority {
        q.push(" AND i.priority = ").push_bind(priority_rank(priority));
    }
    if let Some(tag) = &filter.tag {
        q.push(" AND i.tag_keys @> ARRAY[").push_bind(tag.to_lowercase()).push("]");
    }
    if filter.date_from.is_some() || filter.date_to.is_some() {
        // A day of slack each side: callers apply time zones exactly.
        let from = filter.date_from.and_then(|d| d.yesterday().ok()).map(jiff_sqlx::Date::from);
        let to = filter.date_to.and_then(|d| d.tomorrow().ok()).map(jiff_sqlx::Date::from);
        let (first_day, last_day) = match filter.kind {
            // An event's last day: start plus its duration.
            Some(Kind::Event) => ("i.start_date", "(i.start_date + coalesce(i.duration, interval '1 day'))::date"),
            _ => ("coalesce(i.start_date, i.due_date)", "coalesce(i.start_date, i.due_date)"),
        };
        q.push(format!(" AND {first_day} IS NOT NULL"));
        if let Some(from) = from {
            // A repeating event can have occurrences long after its start.
            q.push(format!(" AND ({last_day} >= ")).push_bind(from).push(" OR i.recurrence_rule IS NOT NULL)");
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
    space_id: Uuid,
    project_id: Option<Uuid>,
    title: String,
    section: Option<String>,
    parent_id: Option<Uuid>,
    status: Option<String>,
    priority: Option<i16>,
    start_date: Option<jiff_sqlx::Date>,
    start_time: Option<jiff_sqlx::Time>,
    due_date: Option<jiff_sqlx::Date>,
    due_time: Option<jiff_sqlx::Time>,
    time_zone: Option<String>,
    duration: Option<PgInterval>,
    estimated_duration: Option<PgInterval>,
    completed_at: Option<jiff_sqlx::Timestamp>,
    location: Option<String>,
    recurrence_rule: Option<String>,
    recurrence_from: Option<String>,
    recurrence_id: Option<String>,
    excluded_recurrence_ids: Option<Vec<String>>,
    recurrence_dates: Option<Vec<String>>,
    series_id: Option<Uuid>,
    uid: Option<String>,
    habit_times: Option<i32>,
    habit_period: Option<String>,
    habit_goal: Option<i32>,
    habit_unit: Option<String>,
    starts_on: Option<jiff_sqlx::Date>,
    archived: bool,
    color: Option<String>,
    sections: Option<Vec<String>>,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    created_at: Timestamp,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    updated_at: Timestamp,
    version: i64,
    extra: Json<Map<String, Value>>,
    tags: Vec<String>,
    body: Option<String>,
}

/// A date and optional time from their two columns.
fn when(date: Option<jiff_sqlx::Date>, time: Option<jiff_sqlx::Time>) -> Option<When> {
    let date = date?.to_jiff();
    Some(match time {
        Some(t) => When::Local(date.to_datetime(t.to_jiff())),
        None => When::Date(date),
    })
}

/// The two columns of a date and optional time.
fn columns(w: Option<When>) -> (Option<jiff_sqlx::Date>, Option<jiff_sqlx::Time>) {
    match w {
        None => (None, None),
        Some(When::Date(d)) => (Some(d.into()), None),
        Some(When::Local(dt)) => (Some(dt.date().into()), Some(dt.time().into())),
    }
}

fn duration(i: Option<PgInterval>) -> Option<Duration> {
    let i = i?;
    let micros = i64::from(i.days).checked_mul(86_400_000_000)?.checked_add(i.microseconds)?;
    let seconds = u64::try_from(micros / 1_000_000).ok()?;
    Some(Duration { days: u32::try_from(seconds / 86_400).ok()?, seconds: u32::try_from(seconds % 86_400).ok()? })
}

fn interval(d: Option<Duration>) -> Option<PgInterval> {
    let d = d?;
    Some(PgInterval { months: 0, days: i32::try_from(d.days).ok()?, microseconds: i64::from(d.seconds) * 1_000_000 })
}

fn whens(list: Option<Vec<String>>) -> Vec<When> {
    list.unwrap_or_default().into_iter().filter_map(|s| s.parse().ok()).collect()
}

fn texts(list: &[When]) -> Option<Vec<String>> {
    (!list.is_empty()).then(|| list.iter().map(When::to_string).collect())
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
        Ok(Item {
            id: self.id,
            kind: self.kind.parse().map_err(|()| decode(format!("bad kind {:?}", self.kind)))?,
            title: self.title,
            space_id: self.space_id,
            project_id: self.project_id,
            parent_id: self.parent_id,
            status: self.status.and_then(|s| s.parse().ok()),
            priority: self.priority.and_then(priority_from_rank),
            start: when(self.start_date, self.start_time),
            due: when(self.due_date, self.due_time),
            time_zone: self.time_zone,
            duration: duration(self.duration),
            estimated_duration: duration(self.estimated_duration),
            completed_at: self.completed_at.map(jiff_sqlx::Timestamp::to_jiff),
            location: self.location,
            recurrence_rule: self.recurrence_rule,
            recurrence_from: self.recurrence_from.and_then(|r| r.parse().ok()),
            recurrence_id: self.recurrence_id.and_then(|r| r.parse().ok()),
            excluded_recurrence_ids: whens(self.excluded_recurrence_ids),
            recurrence_dates: whens(self.recurrence_dates),
            series_id: self.series_id,
            uid: self.uid,
            times: self.habit_times.and_then(|t| u32::try_from(t).ok()),
            period: self.habit_period.and_then(|p| p.parse().ok()),
            goal: self.habit_goal.and_then(|g| u32::try_from(g).ok()),
            unit: self.habit_unit,
            starts_on: self.starts_on.map(jiff_sqlx::Date::to_jiff),
            archived: self.archived,
            section: self.section,
            color: self.color,
            sections: self.sections.unwrap_or_default(),
            tags: self.tags,
            extra: self.extra.0,
            created_at: self.created_at,
            updated_at: self.updated_at,
            etag: self.version.to_string(),
            body: self.body,
        })
    }
}

/// Insert `item`, or overwrite the row with its id. Returns the row's new
/// version.
async fn upsert_row(tx: &mut Transaction<'_, Postgres>, item: &Item) -> sqlx::Result<i64> {
    let sections = (item.kind == Kind::Project).then(|| item.sections.clone());
    let tag_keys: Vec<String> = item.tags.iter().map(|t| t.to_lowercase()).collect();
    let (start_date, start_time) = columns(item.start);
    let (due_date, due_time) = columns(item.due);
    sqlx::query_scalar(
        "INSERT INTO items (id, kind, space_id, project_id, title, section, parent_id, status, priority,
                            start_date, start_time, due_date, due_time, time_zone, duration, estimated_duration,
                            completed_at, location, recurrence_rule, recurrence_from, recurrence_id,
                            excluded_recurrence_ids, recurrence_dates, series_id, uid,
                            habit_times, habit_period, habit_goal, habit_unit, starts_on, archived,
                            color, sections, created_at, updated_at, version, extra, tags, tag_keys, tags_text, body)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20,
                 $21, $22, $23, $24, $25, $26, $27, $28, $29, $30, $31, $32, $33, $34, $35, 1, $36, $37, $38, $39,
                 $40)
         ON CONFLICT (id) DO UPDATE SET
             kind = excluded.kind, space_id = excluded.space_id, project_id = excluded.project_id,
             title = excluded.title, section = excluded.section, parent_id = excluded.parent_id,
             status = excluded.status, priority = excluded.priority,
             start_date = excluded.start_date, start_time = excluded.start_time,
             due_date = excluded.due_date, due_time = excluded.due_time, time_zone = excluded.time_zone,
             duration = excluded.duration, estimated_duration = excluded.estimated_duration,
             completed_at = excluded.completed_at, location = excluded.location,
             recurrence_rule = excluded.recurrence_rule, recurrence_from = excluded.recurrence_from,
             recurrence_id = excluded.recurrence_id, excluded_recurrence_ids = excluded.excluded_recurrence_ids,
             recurrence_dates = excluded.recurrence_dates, series_id = excluded.series_id, uid = excluded.uid,
             habit_times = excluded.habit_times, habit_period = excluded.habit_period,
             habit_goal = excluded.habit_goal, habit_unit = excluded.habit_unit, starts_on = excluded.starts_on,
             archived = excluded.archived, color = excluded.color, sections = excluded.sections,
             created_at = excluded.created_at, updated_at = excluded.updated_at, version = items.version + 1,
             extra = excluded.extra, tags = excluded.tags, tag_keys = excluded.tag_keys,
             tags_text = excluded.tags_text, body = excluded.body
         RETURNING version",
    )
    .bind(item.id)
    .bind(item.kind.as_str())
    .bind(item.space_id)
    .bind(item.project_id)
    .bind(&item.title)
    .bind(&item.section)
    .bind(item.parent_id)
    .bind(item.status.map(Status::as_str))
    .bind(item.priority.map(priority_rank))
    .bind(start_date)
    .bind(start_time)
    .bind(due_date)
    .bind(due_time)
    .bind(&item.time_zone)
    .bind(interval(item.duration))
    .bind(interval(item.estimated_duration))
    .bind(item.completed_at.map(jiff_sqlx::Timestamp::from))
    .bind(&item.location)
    .bind(&item.recurrence_rule)
    .bind(item.recurrence_from.map(RepeatFrom::as_str))
    .bind(item.recurrence_id.map(|w| w.to_string()))
    .bind(texts(&item.excluded_recurrence_ids))
    .bind(texts(&item.recurrence_dates))
    .bind(item.series_id)
    .bind(&item.uid)
    .bind(item.times.and_then(|t| i32::try_from(t).ok()))
    .bind(item.period.map(Period::as_str))
    .bind(item.goal.and_then(|g| i32::try_from(g).ok()))
    .bind(&item.unit)
    .bind(item.starts_on.map(jiff_sqlx::Date::from))
    .bind(item.archived)
    .bind(&item.color)
    .bind(sections)
    .bind(jiff_sqlx::Timestamp::from(item.created_at))
    .bind(jiff_sqlx::Timestamp::from(item.updated_at))
    .bind(Json(&item.extra))
    .bind(&item.tags)
    .bind(tag_keys)
    .bind(item.tags.join(" "))
    .bind(item.body.as_deref().unwrap_or(""))
    .fetch_one(&mut **tx)
    .await
}

#[cfg(test)]
mod tests {
    use super::{fts_query, priority_from_rank, priority_rank};
    use crate::model::Priority;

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
