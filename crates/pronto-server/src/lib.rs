//! The Pronto server as a library: `main.rs` runs it, tests drive it directly.

mod accounts;
pub mod api;
mod auth;
pub mod config;
mod content;
mod db;
mod error;

use std::sync::Arc;

use anyhow::Context;
use sqlx::PgPool;
use tracing::{info, warn};

use config::Config;

pub struct AppState {
    pub config: Config,
    pub db: PgPool,
    pub content: content::Content,
    pub login_limiter: auth::LoginLimiter,
}

/// Connect to the database, prepare the data folder, and return the app.
pub async fn build(config: Config) -> anyhow::Result<axum::Router> {
    let db = db::connect(&config).await?;
    build_with(config, db).await
}

/// Like [`build`], with a database pool made by the caller (tests use one
/// fresh database per test). Applies migrations.
pub async fn build_with(config: Config, db: PgPool) -> anyhow::Result<axum::Router> {
    db::migrate(&db).await?;
    std::fs::create_dir_all(config.vault_dir())
        .with_context(|| format!("creating vault folder {}", config.vault_dir().display()))?;
    let (content, report) = content::Content::open(config.vault_dir(), db.clone()).await?;
    log_vault_report(&db, &report).await?;
    let state = Arc::new(AppState { config, db, content, login_limiter: Default::default() });
    Ok(api::router(state))
}

/// Report problems found while indexing the vault.
async fn log_vault_report(db: &PgPool, report: &pronto_vault::ScanReport) -> anyhow::Result<()> {
    info!(spaces = report.spaces.len(), files = report.files.len(), "vault indexed");
    for e in &report.errors {
        warn!(path = %e.path.display(), "skipped: {}", e.message);
    }
    for f in &report.files {
        for w in &f.warnings {
            warn!(path = %f.path.display(), "{w}");
        }
    }
    for folder in accounts::unclaimed_folders(db, &report.spaces).await? {
        warn!(%folder, "vault folder isn't a space yet: nobody can see it (sign up with this username to adopt it)");
    }
    Ok(())
}
