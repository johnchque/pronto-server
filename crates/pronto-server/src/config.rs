//! Configuration from environment variables (twelve-factor, Docker-friendly).
//!
//! | Variable                           | Default        |                                  |
//! |------------------------------------|----------------|----------------------------------|
//! | `PRONTO_DATABASE_URL`              | (required)     | Postgres URL, e.g. `postgres://pronto:secret@db/pronto`; add `?sslmode=verify-full` for a managed database |
//! | `PRONTO_DATABASE_CA`               | (none)         | PEM of the CA that signs the database's certificate (managed databases like Aiven), for `sslmode=verify-full` |
//! | `PRONTO_DATABASE_MAX_CONNECTIONS`  | `5`            | connection pool size (free plans allow few connections) |
//! | `PRONTO_MAX_PASSWORD_HASHES`       | `2`            | password checks (Argon2) running at once; more wait, then get `503 busy` |
//! | `PRONTO_TOMBSTONE_DAYS`            | `180`          | how long delete markers are kept; devices offline longer do a full sync |
//! | `PRONTO_BIND`                      | `0.0.0.0:8080` | listen address                   |
//! | `PRONTO_SIGNUP`                    | `closed`       | `closed`: only the first user may sign up (and becomes admin); `open`: anyone may |

use std::net::SocketAddr;

use anyhow::{Context, bail};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SignupMode {
    /// Only the very first account can be created through signup (even
    /// though signup is "closed"); the admin creates the rest.
    Closed,
    Open,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub database_url: String,
    pub database_ca: Option<String>,
    pub database_max_connections: u32,
    pub tombstone_days: u32,
    pub max_password_hashes: usize,
    pub bind: SocketAddr,
    pub signup: SignupMode,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let database_url = std::env::var("PRONTO_DATABASE_URL").context(
            "PRONTO_DATABASE_URL must be set to a Postgres URL, e.g. postgres://pronto:secret@localhost/pronto",
        )?;
        let database_ca = std::env::var("PRONTO_DATABASE_CA").ok().filter(|pem| !pem.trim().is_empty());
        let database_max_connections = match std::env::var("PRONTO_DATABASE_MAX_CONNECTIONS") {
            Err(_) => 5,
            Ok(n) => n
                .parse()
                .ok()
                .filter(|n| *n > 0)
                .context("PRONTO_DATABASE_MAX_CONNECTIONS must be a positive number")?,
        };
        let max_password_hashes = match std::env::var("PRONTO_MAX_PASSWORD_HASHES") {
            Err(_) => 2,
            Ok(n) => {
                n.parse().ok().filter(|n| *n > 0).context("PRONTO_MAX_PASSWORD_HASHES must be a positive number")?
            }
        };
        let tombstone_days = match std::env::var("PRONTO_TOMBSTONE_DAYS") {
            Err(_) => 180,
            Ok(n) => {
                n.parse().ok().filter(|n| *n > 0).context("PRONTO_TOMBSTONE_DAYS must be a positive number of days")?
            }
        };
        let bind = std::env::var("PRONTO_BIND")
            .unwrap_or_else(|_| "0.0.0.0:8080".into())
            .parse()
            .context("PRONTO_BIND must be an address like 0.0.0.0:8080")?;
        let signup = match std::env::var("PRONTO_SIGNUP").as_deref() {
            Err(_) | Ok("closed") => SignupMode::Closed,
            Ok("open") => SignupMode::Open,
            Ok(other) => bail!("PRONTO_SIGNUP must be `closed` or `open`, got {other:?}"),
        };
        Ok(Self {
            database_url,
            database_ca,
            database_max_connections,
            tombstone_days,
            max_password_hashes,
            bind,
            signup,
        })
    }
}
