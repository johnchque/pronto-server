//! SQLite connection setup.

use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};

/// Open (creating if needed) the accounts database and apply migrations.
pub async fn open_accounts(path: &Path) -> anyhow::Result<SqlitePool> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        // WAL: readers don't block the writer; safe with `synchronous = NORMAL`.
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await
        .with_context(|| format!("opening {}", path.display()))?;
    // Before 1.0 the schema is edited in place instead of migrated (see
    // docs/ARCHITECTURE.md), so an older pronto.db may not match.
    sqlx::migrate!("./migrations").run(&pool).await.with_context(|| {
        format!(
            "setting up the accounts database {}. If it was created by an earlier pre-1.0 version of Pronto, \
             its schema may have changed: delete it and sign up again (your vault is not affected)",
            path.display()
        )
    })?;
    Ok(pool)
}
