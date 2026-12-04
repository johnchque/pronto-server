//! Postgres connection setup.

use std::time::Duration;

use anyhow::Context;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

use crate::config::Config;

/// Connect to the database. Migrations are applied separately ([`migrate`]).
pub async fn connect(config: &Config) -> anyhow::Result<PgPool> {
    PgPoolOptions::new()
        .max_connections(config.database_max_connections)
        .acquire_timeout(Duration::from_secs(10))
        .connect(&config.database_url)
        .await
        .context("connecting to the database (PRONTO_DATABASE_URL)")
}

/// Bring the schema up to date. sqlx holds an advisory lock while it
/// migrates, so several servers starting at once don't race.
pub async fn migrate(pool: &PgPool) -> anyhow::Result<()> {
    // Before 1.0 the schema is edited in place instead of migrated (see
    // docs/CONVENTIONS.md), so a database made by an older build may not match.
    sqlx::migrate!("./migrations").run(pool).await.context(
        "setting up the database schema. If the database was created by an earlier pre-1.0 version of \
         Pronto, its schema may have changed: drop and recreate the database (your vault is not affected)",
    )
}
