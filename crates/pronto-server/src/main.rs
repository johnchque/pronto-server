//! `pronto`: the Pronto server binary.

use anyhow::Context;
use pronto_server::config::Config;
use tracing::info;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // `pronto openapi`: print the API spec and exit (used to refresh
    // docs/openapi.json and to generate clients).
    if std::env::args().nth(1).as_deref() == Some("openapi") {
        println!("{}", pronto_server::api::openapi().to_pretty_json()?);
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let config = Config::from_env()?;
    let (bind, data_dir, signup) = (config.bind, config.data_dir.clone(), config.signup);
    let app = pronto_server::build(config).await?;

    let listener = tokio::net::TcpListener::bind(bind).await.with_context(|| format!("binding {bind}"))?;
    info!(addr = %bind, data = %data_dir.display(), ?signup, "pronto listening");
    axum::serve(listener, app).with_graceful_shutdown(shutdown_signal()).await?;
    Ok(())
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
