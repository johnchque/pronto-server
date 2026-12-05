//! The Pronto server as a library: `main.rs` runs it, tests drive it directly.

mod accounts;
pub mod api;
mod auth;
pub mod config;
mod content;
mod db;
mod error;
pub mod model;
mod vault;

use std::sync::{Arc, Weak};
use std::time::Duration;

use sqlx::PgPool;
use tracing::{info, warn};

use config::Config;

pub use content::transfer::{ExportReport, ImportReport};

pub struct AppState {
    pub config: Config,
    pub db: PgPool,
    pub content: content::Content,
    pub login_limiter: auth::LoginLimiter,
    pub passwords: auth::Passwords,
    pub shutdown: Shutdown,
}

/// The app: its routes, and a handle to tell it that the server is stopping.
pub struct App {
    pub router: axum::Router,
    pub shutdown: Shutdown,
}

/// Tells long-lived responses (the `/sync/events` streams) that the server is
/// stopping, so they end and graceful shutdown doesn't wait for them forever.
#[derive(Clone)]
pub struct Shutdown(tokio::sync::watch::Sender<bool>);

impl Shutdown {
    fn new() -> Self {
        Self(tokio::sync::watch::Sender::new(false))
    }

    /// The server is stopping: end the event streams.
    pub fn trigger(&self) {
        self.0.send_replace(true);
    }

    /// Resolves once [`Shutdown::trigger`] was called (or the app is gone).
    pub fn stopping(&self) -> impl std::future::Future<Output = ()> + Send + use<> {
        let mut rx = self.0.subscribe();
        async move {
            let _ = rx.wait_for(|stopping| *stopping).await;
        }
    }
}

/// Connect to the database (for the `import`/`export` commands).
pub async fn connect(config: &Config) -> anyhow::Result<PgPool> {
    db::connect(config).await
}

/// Connect to the database and return the app.
pub async fn build(config: Config) -> anyhow::Result<App> {
    let db = db::connect(&config).await?;
    build_with(config, db).await
}

/// Like [`build`], with a database pool made by the caller (tests use one
/// fresh database per test). Applies migrations.
pub async fn build_with(config: Config, db: PgPool) -> anyhow::Result<App> {
    db::migrate(&db).await?;
    let content = content::Content::open(db.clone()).await?;
    let passwords = auth::Passwords::new(config.max_password_hashes);
    let shutdown = Shutdown::new();
    let state = Arc::new(AppState {
        config,
        db,
        content,
        login_limiter: Default::default(),
        passwords,
        shutdown: shutdown.clone(),
    });
    purge_markers(&state).await;
    tokio::spawn(purge_markers_daily(Arc::downgrade(&state)));
    Ok(App { router: api::router(state), shutdown })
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

/// `pronto import` / `pronto export`: Markdown vaults in and out.
pub mod transfer {
    use std::collections::HashSet;
    use std::path::Path;

    use anyhow::Context;
    use sqlx::PgPool;

    use crate::{ExportReport, ImportReport, accounts, content, db};

    /// Import the vault at `vault` into `username`'s personal space. Files are
    /// only read. Importing the same vault again updates instead of
    /// duplicating.
    pub async fn import(pool: &PgPool, vault: &Path, username: &str) -> anyhow::Result<ImportReport> {
        db::migrate(pool).await?;
        let user = accounts::find_user_by_username(pool, username)
            .await?
            .with_context(|| format!("no user named {username:?}; sign up first"))?;
        let space = accounts::list_spaces(pool, user.id)
            .await?
            .into_iter()
            .find(|s| s.personal)
            .with_context(|| format!("{username} has no personal space"))?;
        let content = content::Content::open(pool.clone()).await?;
        content::transfer::import(&content, vault, space.id).await
    }

    /// Export every space (or `username`'s) as a vault in `dir`, which must not
    /// exist yet or be empty. A personal space's folder is its owner's
    /// username; a shared space's is a slug of its name.
    pub async fn export(pool: &PgPool, dir: &Path, username: Option<&str>) -> anyhow::Result<ExportReport> {
        db::migrate(pool).await?;
        let user = match username {
            None => None,
            Some(name) => Some(
                accounts::find_user_by_username(pool, name)
                    .await?
                    .with_context(|| format!("no user named {name:?}"))?
                    .id,
            ),
        };
        let mut taken = HashSet::new();
        let spaces = accounts::spaces_for_export(pool, user)
            .await?
            .into_iter()
            .map(|s| {
                let base = s.owner.unwrap_or_else(|| crate::vault::title::slug(&s.name));
                let folder = (1..)
                    .map(|n| if n == 1 { base.clone() } else { format!("{base}-{n}") })
                    .find(|f| taken.insert(f.to_lowercase()))
                    .expect("a free name");
                (folder, s.id)
            })
            .collect();
        let content = content::Content::open(pool.clone()).await?;
        content::transfer::export(&content, dir, spaces).await
    }
}
