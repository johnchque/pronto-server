//! Configuration from environment variables (twelve-factor, Docker-friendly).
//!
//! | Variable          | Default        |
//! |-------------------|----------------|
//! | `PRONTO_DATA_DIR` | `./data`       |
//! | `PRONTO_BIND`     | `0.0.0.0:8080` |

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Context;

pub struct Config {
    /// Holds `vault/`, `pronto.db` and `index.db`.
    pub data_dir: PathBuf,
    pub bind: SocketAddr,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let data_dir = std::env::var_os("PRONTO_DATA_DIR").map_or_else(|| PathBuf::from("data"), PathBuf::from);
        let bind = std::env::var("PRONTO_BIND")
            .unwrap_or_else(|_| "0.0.0.0:8080".into())
            .parse()
            .context("PRONTO_BIND must be an address like 0.0.0.0:8080")?;
        Ok(Self { data_dir, bind })
    }

    pub fn vault_dir(&self) -> PathBuf {
        self.data_dir.join("vault")
    }
}
