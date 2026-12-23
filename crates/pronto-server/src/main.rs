//! `pronto`: the Pronto server binary.
//!
//! ```text
//! pronto                                   run the server
//! pronto openapi                           print the API spec
//! pronto healthcheck                       exit 0 if the server on PRONTO_BIND answers (for Docker)
//! pronto import <vault-dir> --user <name>  load a Markdown vault into a user's personal space
//! pronto export <dir> [--user <name>]      write every space (or one user's) as Markdown
//! ```

use std::path::PathBuf;

use anyhow::{Context, bail};
use pronto_server::config::Config;
use tracing::info;

const USAGE: &str = "usage:
  pronto                                   run the server
  pronto openapi                           print the API spec
  pronto healthcheck                       exit 0 if the local server answers (for Docker)
  pronto import <vault-dir> --user <name>  load a Markdown vault into a user's personal space
  pronto export <dir> [--user <name>]      write every space (or one user's) as Markdown

The server, import and export read PRONTO_DATABASE_URL (see docs/DEPLOY.md).";

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Serve,
    OpenApi,
    HealthCheck,
    Import { vault: PathBuf, user: String },
    Export { dir: PathBuf, user: Option<String> },
}

fn parse(args: &[String]) -> anyhow::Result<Command> {
    let mut words = args.iter().map(String::as_str);
    let command = words.next();
    let mut path: Option<PathBuf> = None;
    let mut user: Option<String> = None;
    while let Some(word) = words.next() {
        match word {
            "--user" => user = Some(words.next().context("--user needs a username")?.to_owned()),
            flag if flag.starts_with('-') => bail!("unknown option {flag}"),
            _ if path.is_some() => bail!("unexpected argument {word:?}"),
            _ => path = Some(PathBuf::from(word)),
        }
    }
    let no_extras = |name: &str| -> anyhow::Result<()> {
        if path.is_some() || user.is_some() {
            bail!("`{name}` takes no arguments");
        }
        Ok(())
    };
    Ok(match command {
        None => Command::Serve,
        Some("openapi") => {
            no_extras("openapi")?;
            Command::OpenApi
        }
        Some("healthcheck") => {
            no_extras("healthcheck")?;
            Command::HealthCheck
        }
        Some("import") => Command::Import {
            vault: path.context("import needs the vault folder")?,
            user: user.context("import needs --user <name>: the account to import into")?,
        },
        Some("export") => Command::Export { dir: path.context("export needs a folder to write to")?, user },
        Some("help" | "--help" | "-h") => {
            println!("{USAGE}");
            std::process::exit(0);
        }
        Some(other) => bail!("unknown command {other:?}"),
    })
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match parse(&args) {
        Ok(command) => command,
        Err(e) => {
            eprintln!("{e}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    // `pronto openapi`: print the API spec and exit (used to refresh
    // docs/openapi.json and to generate clients). Needs no database.
    if command == Command::OpenApi {
        println!("{}", pronto_server::api::openapi().to_pretty_json()?);
        return Ok(());
    }
    // `pronto healthcheck`: the image has no shell or curl, so Docker's
    // HEALTHCHECK runs the binary itself. Needs no database settings.
    if command == Command::HealthCheck {
        let healthy = health_check().await;
        std::process::exit(if healthy { 0 } else { 1 });
    }

    // Postgres notices (e.g. "relation already exists, skipping" while
    // migrating) are noise. The import/export commands print their own
    // summary, so they only log problems.
    let default_filter = if command == Command::Serve {
        "info,sqlx::postgres::notice=warn"
    } else {
        "warn,sqlx::postgres::notice=error"
    };
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| default_filter.into()),
        )
        .init();
    let config = Config::from_env()?;

    match command {
        Command::Serve => serve(config).await,
        Command::Import { vault, user } => {
            let pool = pronto_server::connect(&config).await?;
            let report = pronto_server::transfer::import(&pool, &vault, &user).await?;
            for (path, message) in &report.warnings {
                println!("note    {}: {message}", path.display());
            }
            for (path, message) in &report.skipped {
                println!("skipped {}: {message}", path.display());
            }
            println!(
                "Imported into {user}'s space: {} new, {} updated, {} skipped.",
                report.created,
                report.updated,
                report.skipped.len()
            );
            Ok(())
        }
        Command::Export { dir, user } => {
            let pool = pronto_server::connect(&config).await?;
            let report = pronto_server::transfer::export(&pool, &dir, user.as_deref()).await?;
            println!("Exported to {}: {} space(s), {} file(s).", dir.display(), report.spaces, report.files);
            Ok(())
        }
        Command::OpenApi | Command::HealthCheck => unreachable!("handled above"),
    }
}

async fn serve(config: Config) -> anyhow::Result<()> {
    let (bind, signup) = (config.bind, config.signup);
    let app = pronto_server::build(config).await?;
    let listener = tokio::net::TcpListener::bind(bind).await.with_context(|| format!("binding {bind}"))?;
    info!(addr = %bind, ?signup, "pronto listening");
    let shutdown = app.shutdown.clone();
    let stop = async move {
        shutdown_signal().await;
        // End the event streams; otherwise graceful shutdown waits for them.
        shutdown.trigger();
    };
    axum::serve(listener, app.router).with_graceful_shutdown(stop).await?;
    Ok(())
}

/// Ask the server on `PRONTO_BIND`'s port for `/healthz` over plain HTTP.
async fn health_check() -> bool {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let port = std::env::var("PRONTO_BIND")
        .ok()
        .and_then(|b| b.parse::<std::net::SocketAddr>().ok())
        .map_or(8080, |addr| addr.port());
    let attempt = async {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.ok()?;
        stream.write_all(b"GET /healthz HTTP/1.0\r\nHost: localhost\r\n\r\n").await.ok()?;
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.ok()?;
        Some(response.starts_with(b"HTTP/1.0 200") || response.starts_with(b"HTTP/1.1 200"))
    };
    tokio::time::timeout(std::time::Duration::from_secs(3), attempt).await.ok().flatten().unwrap_or(false)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn parses_commands() {
        assert_eq!(parse(&args("")).unwrap(), Command::Serve);
        assert_eq!(parse(&args("openapi")).unwrap(), Command::OpenApi);
        assert_eq!(parse(&args("healthcheck")).unwrap(), Command::HealthCheck);
        assert_eq!(
            parse(&args("import ./vault --user john")).unwrap(),
            Command::Import { vault: "./vault".into(), user: "john".into() }
        );
        assert_eq!(
            parse(&args("import --user john ./vault")).unwrap(),
            Command::Import { vault: "./vault".into(), user: "john".into() }
        );
        assert_eq!(parse(&args("export out")).unwrap(), Command::Export { dir: "out".into(), user: None });
        assert_eq!(
            parse(&args("export out --user ana")).unwrap(),
            Command::Export { dir: "out".into(), user: Some("ana".into()) }
        );
    }

    #[test]
    fn rejects_mistakes() {
        for bad in ["import ./vault", "import --user john", "export", "export a b", "export a --user", "openapi x", "x"]
        {
            assert!(parse(&args(bad)).is_err(), "{bad}");
        }
    }
}
