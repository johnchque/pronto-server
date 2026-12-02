//! The Pronto server as a library: `main.rs` runs it, tests drive it directly.

mod accounts;
pub mod api;
mod auth;
pub mod config;
mod db;
mod error;

use std::sync::Arc;

use anyhow::Context;
use sqlx::SqlitePool;
use tracing::{info, warn};

use config::Config;

pub struct AppState {
    pub config: Config,
    pub db: SqlitePool,
    pub login_limiter: auth::LoginLimiter,
}

/// Prepare the data folder and accounts database, and return the app.
pub async fn build(config: Config) -> anyhow::Result<axum::Router> {
    std::fs::create_dir_all(config.vault_dir())
        .with_context(|| format!("creating vault folder {}", config.vault_dir().display()))?;
    let db = db::open_accounts(&config.accounts_db()).await?;
    let state = Arc::new(AppState { config, db, login_limiter: Default::default() });
    log_vault_scan(&state).await?;
    Ok(api::router(state))
}

/// Scan once at startup so problems in the vault show up in the logs.
/// (The content index built from this scan arrives in M2.)
async fn log_vault_scan(state: &AppState) -> anyhow::Result<()> {
    let vault = state.config.vault_dir();
    let report = tokio::task::spawn_blocking(move || pronto_vault::scan(&vault)).await??;
    info!(spaces = report.spaces.len(), files = report.files.len(), "vault scanned");
    for e in &report.errors {
        warn!(path = %e.path.display(), "skipped: {}", e.message);
    }
    for f in &report.files {
        for w in &f.warnings {
            warn!(path = %f.path.display(), "{w}");
        }
    }
    for (id, paths) in &report.duplicate_ids {
        warn!(%id, ?paths, "same id used by several files");
    }
    for folder in accounts::unclaimed_folders(&state.db, &report.spaces).await? {
        warn!(%folder, "vault folder isn't a space yet: nobody can see it (sign up with this username to adopt it)");
    }
    Ok(())
}
