//! Configuration from environment variables (twelve-factor, Docker-friendly).
//!
//! | Variable          | Default        |                                          |
//! |-------------------|----------------|------------------------------------------|
//! | `PRONTO_DATA_DIR` | `./data`       | holds `vault/`, `pronto.db`, `index.db`  |
//! | `PRONTO_BIND`     | `0.0.0.0:8080` | listen address                           |
//! | `PRONTO_SIGNUP`   | `closed`       | `closed`: only the first user may sign up (and becomes admin); `open`: anyone may |

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, bail};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SignupMode {
    /// Only the very first account can be created through signup; the admin
    /// creates the rest.
    Closed,
    Open,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    pub bind: SocketAddr,
    pub signup: SignupMode,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let data_dir = std::env::var_os("PRONTO_DATA_DIR").map_or_else(|| PathBuf::from("data"), PathBuf::from);
        let bind = std::env::var("PRONTO_BIND")
            .unwrap_or_else(|_| "0.0.0.0:8080".into())
            .parse()
            .context("PRONTO_BIND must be an address like 0.0.0.0:8080")?;
        let signup = match std::env::var("PRONTO_SIGNUP").as_deref() {
            Err(_) | Ok("closed") => SignupMode::Closed,
            Ok("open") => SignupMode::Open,
            Ok(other) => bail!("PRONTO_SIGNUP must be `closed` or `open`, got {other:?}"),
        };
        Ok(Self { data_dir, bind, signup })
    }

    pub fn vault_dir(&self) -> PathBuf {
        self.data_dir.join("vault")
    }

    pub fn accounts_db(&self) -> PathBuf {
        self.data_dir.join("pronto.db")
    }

    pub fn index_db(&self) -> PathBuf {
        self.data_dir.join("index.db")
    }
}
