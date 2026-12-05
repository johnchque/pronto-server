//! Postgres connection setup.

use std::time::Duration;

use anyhow::Context;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

use crate::config::Config;

/// Connect to the database. Migrations are applied separately ([`migrate`]).
pub async fn connect(config: &Config) -> anyhow::Result<PgPool> {
    let mut options: PgConnectOptions =
        config.database_url.parse().context("PRONTO_DATABASE_URL isn't a valid Postgres URL")?;
    if let Some(pem) = &config.database_ca {
        // Managed databases (e.g. Aiven) sign with their own CA; trusting it
        // lets `sslmode=verify-full` check the server's identity.
        options = options.ssl_root_cert_from_pem(pem.clone().into_bytes());
    }
    PgPoolOptions::new()
        .max_connections(config.database_max_connections)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(options)
        .await
        .context("connecting to the database (PRONTO_DATABASE_URL)")
}

/// Bring the schema up to date. sqlx holds an advisory lock while it
/// migrates, so several servers starting at once don't race.
pub async fn migrate(pool: &PgPool) -> anyhow::Result<()> {
    // Before 1.0 the schema is edited in place instead of migrated (see
    // docs/CONVENTIONS.md), so a database made by an older build may not match.
    sqlx::migrate!("./migrations").run(pool).await.context(
        "setting up the database schema. If the database was created by an earlier pre-1.0 version of \
         Pronto, its schema may have changed: drop and recreate the database (your vault is not affected)",
    )
}

/// A nullable `timestamptz`, for `#[sqlx(try_from = "OptionalTimestamp")]` on
/// an `Option<jiff::Timestamp>` field. (`jiff-sqlx` wraps non-null values;
/// sqlx can't convert `Option<wrapper>` to `Option<jiff::Timestamp>` itself.)
pub struct OptionalTimestamp(Option<jiff_sqlx::Timestamp>);

impl sqlx::Type<sqlx::Postgres> for OptionalTimestamp {
    fn type_info() -> sqlx::postgres::PgTypeInfo {
        <jiff_sqlx::Timestamp as sqlx::Type<sqlx::Postgres>>::type_info()
    }
}

impl<'r> sqlx::Decode<'r, sqlx::Postgres> for OptionalTimestamp {
    fn decode(value: sqlx::postgres::PgValueRef<'r>) -> Result<Self, sqlx::error::BoxDynError> {
        Ok(Self(<Option<jiff_sqlx::Timestamp> as sqlx::Decode<sqlx::Postgres>>::decode(value)?))
    }
}

impl From<OptionalTimestamp> for Option<jiff::Timestamp> {
    fn from(t: OptionalTimestamp) -> Self {
        t.0.map(jiff_sqlx::Timestamp::to_jiff)
    }
}
