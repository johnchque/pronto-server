//! `index.db`: a queryable copy of the vault. Disposable: it is deleted and
//! rebuilt from the files on every start, so it has no migrations.
//!
//! Paths are relative to the vault root with `/` separators.

use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{QueryBuilder, Sqlite, SqlitePool};
use uuid::Uuid;

use pronto_vault::{Kind, Priority, Status};

use super::Item;

const SCHEMA: &str = "
CREATE TABLE items (
    id         TEXT PRIMARY KEY,
    space      TEXT NOT NULL,      -- top-level vault folder
    path       TEXT NOT NULL UNIQUE,
    kind       TEXT NOT NULL,
    project_id TEXT,
    parent_id  TEXT,
    status     TEXT,
    title      TEXT NOT NULL,
    tags       TEXT NOT NULL,      -- space-separated, for search
    data       TEXT NOT NULL,      -- the Item as JSON
    body       TEXT NOT NULL
);
CREATE INDEX items_space   ON items(space, kind);
CREATE INDEX items_project ON items(project_id);
CREATE INDEX items_parent  ON items(parent_id);

-- Full-text search over title, body and tags. Accents are ignored
-- (`cafe` finds `Café`). Kept in sync with `items` by the triggers below.
CREATE VIRTUAL TABLE items_fts USING fts5(
    title, body, tags,
    content = 'items', content_rowid = 'rowid',
    tokenize = 'unicode61 remove_diacritics 2'
);
CREATE TRIGGER items_ai AFTER INSERT ON items BEGIN
    INSERT INTO items_fts (rowid, title, body, tags) VALUES (new.rowid, new.title, new.body, new.tags);
END;
CREATE TRIGGER items_ad AFTER DELETE ON items BEGIN
    INSERT INTO items_fts (items_fts, rowid, title, body, tags) VALUES ('delete', old.rowid, old.title, old.body, old.tags);
END;
CREATE TRIGGER items_au AFTER UPDATE ON items BEGIN
    INSERT INTO items_fts (items_fts, rowid, title, body, tags) VALUES ('delete', old.rowid, old.title, old.body, old.tags);
    INSERT INTO items_fts (rowid, title, body, tags) VALUES (new.rowid, new.title, new.body, new.tags);
END;
";

pub struct Index {
    pool: SqlitePool,
}

/// Which items to list. `None` means "don't filter on this".
#[derive(Debug, Default)]
pub struct Filter {
    pub spaces: Vec<String>,
    /// `Some(None)` = items without a project.
    pub project: Option<Option<Uuid>>,
    pub kind: Option<Kind>,
    pub status: Option<Status>,
    pub priority: Option<Priority>,
    /// Case-insensitive, like Obsidian tags.
    pub tag: Option<String>,
    pub parent: Option<Uuid>,
}

/// A search hit: the item and an excerpt of its body around the match,
/// with matches wrapped in `<mark>…</mark>`.
pub struct Hit {
    pub item: Item,
    pub snippet: String,
}

impl Index {
    /// Start from an empty index (any previous file is deleted).
    pub async fn create(path: &Path) -> anyhow::Result<Self> {
        for suffix in ["", "-wal", "-shm"] {
            let file = format!("{}{suffix}", path.display());
            match std::fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(e).with_context(|| format!("removing old index {file}"));
                }
                _ => {}
            }
        }
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            // It's a cache: losing the last writes in a power cut is fine.
            .synchronous(SqliteSynchronous::Off)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new().max_connections(8).connect_with(options).await?;
        sqlx::raw_sql(SCHEMA).execute(&pool).await?;
        Ok(Self { pool })
    }

    /// Replace the whole index in one transaction.
    pub async fn replace_all(&self, items: &[(Item, String)]) -> sqlx::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM items").execute(&mut *tx).await?;
        for (item, body) in items {
            insert(&mut tx, item, body).await?;
        }
        tx.commit().await
    }

    pub async fn upsert(&self, item: &Item, body: &str) -> sqlx::Result<()> {
        let mut tx = self.pool.begin().await?;
        // A stale row may still claim this path (e.g. a file replaced on disk).
        sqlx::query("DELETE FROM items WHERE id = ?1 OR path = ?2")
            .bind(item.id.to_string())
            .bind(&item.path)
            .execute(&mut *tx)
            .await?;
        insert(&mut tx, item, body).await?;
        tx.commit().await
    }

    pub async fn get(&self, id: Uuid) -> sqlx::Result<Option<Item>> {
        let row: Option<Row> = sqlx::query_as(&format!("SELECT {COLUMNS} FROM items i WHERE id = ?"))
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
        row.map(Row::into_item).transpose()
    }

    pub async fn body(&self, id: Uuid) -> sqlx::Result<Option<String>> {
        sqlx::query_scalar("SELECT body FROM items WHERE id = ?")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
    }

    pub async fn list(&self, filter: &Filter) -> sqlx::Result<Vec<Item>> {
        if filter.spaces.is_empty() {
            return Ok(Vec::new());
        }
        let mut q: QueryBuilder<Sqlite> = QueryBuilder::new(format!("SELECT {COLUMNS} FROM items i WHERE "));
        push_filter(&mut q, filter);
        q.push(" ORDER BY path");
        let rows: Vec<Row> = q.build_query_as().fetch_all(&self.pool).await?;
        rows.into_iter().map(Row::into_item).collect()
    }

    /// Full-text search, best matches first. `query` is FTS5 syntax; build it
    /// with [`fts_query`].
    pub async fn search(&self, query: &str, filter: &Filter, limit: u32) -> sqlx::Result<Vec<Hit>> {
        if filter.spaces.is_empty() {
            return Ok(Vec::new());
        }
        let mut q: QueryBuilder<Sqlite> = QueryBuilder::new(format!(
            "SELECT {COLUMNS}, snippet(items_fts, 1, '<mark>', '</mark>', '…', 16) AS snippet
             FROM items_fts JOIN items i ON i.rowid = items_fts.rowid
             WHERE items_fts MATCH "
        ));
        q.push_bind(query).push(" AND ");
        push_filter(&mut q, filter);
        // Title matches count most, then tags, then body.
        q.push(" ORDER BY bm25(items_fts, 10.0, 1.0, 5.0) LIMIT ").push_bind(limit);
        let rows: Vec<HitRow> = q.build_query_as().fetch_all(&self.pool).await?;
        rows.into_iter()
            .map(|r| Ok(Hit { snippet: r.snippet, item: r.row.into_item()? }))
            .collect()
    }

    /// Ids of the direct subtasks of `id`.
    pub async fn children(&self, id: Uuid) -> sqlx::Result<Vec<Uuid>> {
        let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM items WHERE parent_id = ?")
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

    pub async fn delete(&self, id: Uuid) -> sqlx::Result<()> {
        sqlx::query("DELETE FROM items WHERE id = ?").bind(id.to_string()).execute(&self.pool).await?;
        Ok(())
    }

    /// Remove everything inside folder `dir`.
    pub async fn delete_under(&self, dir: &str) -> sqlx::Result<()> {
        sqlx::query("DELETE FROM items WHERE substr(path, 1, length(?1)) = ?1")
            .bind(format!("{dir}/"))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// A folder was renamed or moved: rewrite the paths of everything in it.
    pub async fn move_dir(&self, from: &str, to: &str) -> sqlx::Result<()> {
        sqlx::query("UPDATE items SET path = ?2 || substr(path, length(?1) + 1) WHERE substr(path, 1, length(?1)) = ?1")
            .bind(format!("{from}/"))
            .bind(format!("{to}/"))
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

const COLUMNS: &str = "i.space, i.path, i.project_id, i.data";

/// `WHERE` conditions for `filter`, on table alias `i`.
fn push_filter(q: &mut QueryBuilder<Sqlite>, filter: &Filter) {
    q.push("i.space IN (");
    let mut spaces = q.separated(", ");
    for space in &filter.spaces {
        spaces.push_bind(space.clone());
    }
    q.push(")");
    match filter.project {
        Some(Some(id)) => {
            q.push(" AND i.project_id = ").push_bind(id.to_string());
        }
        Some(None) => {
            q.push(" AND i.project_id IS NULL");
        }
        None => {}
    }
    if let Some(kind) = filter.kind {
        q.push(" AND i.kind = ").push_bind(kind.as_str());
    }
    if let Some(status) = filter.status {
        q.push(" AND i.status = ").push_bind(status.as_str());
    }
    if let Some(priority) = filter.priority {
        q.push(" AND json_extract(i.data, '$.priority') = ").push_bind(priority.as_str());
    }
    if let Some(tag) = &filter.tag {
        q.push(" AND EXISTS (SELECT 1 FROM json_each(i.data, '$.tags') WHERE lower(value) = lower(")
            .push_bind(tag.clone())
            .push("))");
    }
    if let Some(parent) = filter.parent {
        q.push(" AND i.parent_id = ").push_bind(parent.to_string());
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

#[derive(sqlx::FromRow)]
struct HitRow {
    #[sqlx(flatten)]
    row: Row,
    snippet: String,
}

#[derive(sqlx::FromRow)]
struct Row {
    space: String,
    path: String,
    project_id: Option<String>,
    data: String,
}

impl Row {
    /// Location columns are authoritative: folder moves update them without
    /// rewriting `data`.
    fn into_item(self) -> sqlx::Result<Item> {
        let mut item: Item = serde_json::from_str(&self.data).map_err(|e| sqlx::Error::Decode(e.into()))?;
        item.space = self.space;
        item.path = self.path;
        item.project_id = self.project_id.and_then(|p| p.parse().ok());
        Ok(item)
    }
}

async fn insert(tx: &mut sqlx::Transaction<'_, Sqlite>, item: &Item, body: &str) -> sqlx::Result<()> {
    let data = serde_json::to_string(item).map_err(|e| sqlx::Error::Encode(e.into()))?;
    sqlx::query(
        "INSERT INTO items (id, space, path, kind, project_id, parent_id, status, title, tags, data, body)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(item.id.to_string())
    .bind(&item.space)
    .bind(&item.path)
    .bind(item.kind.as_str())
    .bind(item.project_id.map(|id| id.to_string()))
    .bind(item.parent_id.map(|id| id.to_string()))
    .bind(item.status.map(Status::as_str))
    .bind(&item.title)
    .bind(item.tags.join(" "))
    .bind(data)
    .bind(body)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::fts_query;

    #[test]
    fn builds_safe_prefix_queries() {
        assert_eq!(fts_query("book fli").unwrap(), r#""book" "fli"*"#);
        assert_eq!(fts_query(r#"a" OR title:x*"#).unwrap(), r#""a" "OR" "title" "x"*"#);
        assert_eq!(fts_query("Café").unwrap(), r#""Café"*"#);
        assert_eq!(fts_query("  -- ** "), None);
    }
}
