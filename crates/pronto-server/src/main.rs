//! `pronto`: the Pronto server binary.

mod config;

use std::sync::Arc;

use anyhow::Context;
use axum::{Json, Router, extract::State, routing::get};
use serde::Serialize;
use tracing::{info, warn};

use config::Config;

struct AppState {
    config: Config,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let config = Config::from_env()?;
    std::fs::create_dir_all(config.vault_dir())
        .with_context(|| format!("creating vault folder {}", config.vault_dir().display()))?;

    log_vault_scan(&config).await?;

    let state = Arc::new(AppState { config });
    let app = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/v1/server", get(server_info))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind(state.config.bind)
        .await
        .with_context(|| format!("binding {}", state.config.bind))?;
    info!(addr = %state.config.bind, data = %state.config.data_dir.display(), "pronto listening");
    axum::serve(listener, app).with_graceful_shutdown(shutdown_signal()).await?;
    Ok(())
}

/// Scan once at startup so problems in the vault show up in the logs.
/// (The index built from this scan comes in the next milestone.)
async fn log_vault_scan(config: &Config) -> anyhow::Result<()> {
    let vault = config.vault_dir();
    let report = tokio::task::spawn_blocking(move || pronto_vault::scan(&vault)).await??;
    info!(spaces = report.spaces.len(), files = report.files.len(), "vault scanned");
    for e in &report.errors {
        warn!(path = %e.path.display(), "skipped: {}", e.message);
    }
    for f in report.files.iter().filter(|f| !f.warnings.is_empty()) {
        for w in &f.warnings {
            warn!(path = %f.path.display(), "{w}");
        }
    }
    for (id, paths) in &report.duplicate_ids {
        warn!(%id, ?paths, "same id used by several files");
    }
    Ok(())
}

#[derive(Serialize)]
struct ServerInfo {
    name: &'static str,
    version: &'static str,
    api: u32,
}

/// Lets clients check they're talking to a Pronto server and which API
/// version it speaks, before logging in.
async fn server_info(State(_state): State<Arc<AppState>>) -> Json<ServerInfo> {
    Json(ServerInfo { name: "pronto", version: env!("CARGO_PKG_VERSION"), api: 1 })
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = terminate => {} }
    info!("shutting down");
}
