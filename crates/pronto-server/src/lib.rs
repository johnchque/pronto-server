//! The Pronto server as a library: `main.rs` runs it, tests drive it directly.

mod accounts;
pub mod api;
mod auth;
pub mod config;
mod content;
mod db;
mod error;

use std::sync::{Arc, Weak};
use std::time::Duration;

use sqlx::PgPool;
use tracing::{info, warn};

use config::Config;

pub struct AppState {
    pub config: Config,
    pub db: PgPool,
    pub content: content::Content,
    pub login_limiter: auth::LoginLimiter,
}

/// Connect to the database and return the app.
pub async fn build(config: Config) -> anyhow::Result<axum::Router> {
    let db = db::connect(&config).await?;
    build_with(config, db).await
}

/// Like [`build`], with a database pool made by the caller (tests use one
/// fresh database per test). Applies migrations.
pub async fn build_with(config: Config, db: PgPool) -> anyhow::Result<axum::Router> {
    db::migrate(&db).await?;
    let content = content::Content::open(db.clone()).await?;
    let state = Arc::new(AppState { config, db, content, login_limiter: Default::default() });
    purge_markers(&state).await;
    tokio::spawn(purge_markers_daily(Arc::downgrade(&state)));
    Ok(api::router(state))
}

/// Clear delete markers older than `PRONTO_TOMBSTONE_DAYS`.
async fn purge_markers(state: &AppState) {
    match state.content.purge_markers(state.config.tombstone_days).await {
        Ok(0) => {}
        Ok(n) => info!(markers = n, days = state.config.tombstone_days, "cleared old delete markers"),
        Err(e) => warn!("clearing old delete markers failed: {e:?}"),
    }
}

/// Runs until the app is dropped (it only holds a weak reference, so it
/// doesn't keep the app and its database connections alive).
async fn purge_markers_daily(state: Weak<AppState>) {
    let mut every_day = tokio::time::interval(Duration::from_secs(24 * 60 * 60));
    every_day.tick().await; // The first tick is immediate; startup already ran it.
    loop {
        every_day.tick().await;
        let Some(state) = state.upgrade() else { return };
        purge_markers(&state).await;
    }
}
