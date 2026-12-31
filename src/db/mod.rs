//! PostgreSQL access. Every method is bounded by a client-side time limit, so a connection that has
//! silently died cannot hang its caller or keep its place in the pool.

mod actions;
mod admin;
mod appeals;
mod content;
mod exemptions;
mod migrate;
mod preferences;
mod url;

use std::io;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use sqlx::pool::PoolConnection;
use sqlx::postgres::{PgPool, PgPoolOptions, PgRow, Postgres};
use sqlx::{Connection, PgConnection, Row};

use crate::config::DatabaseConfig;

pub use admin::PoolStats;
use url::connect_options;
pub(crate) use url::validate_url;

pub const QUERY_TIMEOUT: Duration = Duration::from_secs(30);
const MIGRATION_TIMEOUT: Duration = Duration::from_secs(300);

const MAX_CONNECTIONS: u32 = 10;
const MIN_CONNECTIONS: u32 = 2;
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_LIFETIME: Duration = Duration::from_secs(600);
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// Azure drops idle connections after about four minutes without telling either end, so one that has
/// been idle for longer than this is replaced instead of trusted.
const MAX_TRUSTED_IDLE: Duration = Duration::from_secs(180);
const PING_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Db {
    pool: PgPool,
    waiting: AtomicUsize,
    query_timeout: Duration,
}

impl Db {
    /// Opens the pool and brings the schema up to date, taking over a database that the previous
    /// Liquibase-based bot managed if that is what it finds.
    pub async fn connect(config: &DatabaseConfig, password: &str) -> Result<Self> {
        let options = connect_options(&config.url, &config.username, password)?;
        let pool = PgPoolOptions::new()
            .max_connections(MAX_CONNECTIONS)
            .min_connections(MIN_CONNECTIONS)
            .acquire_timeout(ACQUIRE_TIMEOUT)
            .max_lifetime(MAX_LIFETIME)
            .idle_timeout(IDLE_TIMEOUT)
            // Replaces sqlx's own liveness check, which has no time limit of its own.
            .test_before_acquire(false)
            .before_acquire(|connection, metadata| {
                Box::pin(async move {
                    if metadata.idle_for > MAX_TRUSTED_IDLE {
                        return Ok(false);
                    }
                    match tokio::time::timeout(PING_TIMEOUT, connection.ping()).await {
                        Ok(ping) => ping.map(|()| true),
                        Err(_) => Err(sqlx::Error::Io(io::ErrorKind::TimedOut.into())),
                    }
                })
            })
            .connect_with(options)
            .await
            .context("could not connect to the database")?;

        let mut connection = pool.acquire().await?;
        tokio::time::timeout(MIGRATION_TIMEOUT, migrate::run(&mut connection))
            .await
            .context("database migration timed out")??;
        drop(connection);

        Ok(Self {
            pool,
            waiting: AtomicUsize::new(0),
            query_timeout: QUERY_TIMEOUT,
        })
    }

    /// Changes the time limit for each operation from [`QUERY_TIMEOUT`].
    #[must_use]
    pub fn with_query_timeout(mut self, limit: Duration) -> Self {
        self.query_timeout = limit;
        self
    }

    pub async fn close(&self) {
        self.pool.close().await;
    }

    async fn run<T>(
        &self,
        what: &'static str,
        operation: impl AsyncFnOnce(&mut PgConnection) -> sqlx::Result<T>,
    ) -> Result<T> {
        let outcome = async {
            let mut lease = self.lease().await?;
            let result = tokio::time::timeout(self.query_timeout, operation(&mut lease.connection))
                .await
                .map_err(|_| anyhow!("no answer within {:?}", self.query_timeout))?;
            // After an error reported by the server the protocol is still in step.
            lease.reusable = matches!(result, Ok(_) | Err(sqlx::Error::Database(_)));
            anyhow::Ok(result?)
        };
        outcome
            .await
            .with_context(|| format!("database: could not {what}"))
    }

    async fn transaction<T>(
        &self,
        what: &'static str,
        operation: impl AsyncFnOnce(&mut PgConnection) -> sqlx::Result<T>,
    ) -> Result<T> {
        self.run(what, async |connection| {
            let mut transaction = connection.begin().await?;
            let value = operation(&mut transaction).await?;
            transaction.commit().await?;
            Ok(value)
        })
        .await
    }

    async fn lease(&self) -> sqlx::Result<Lease> {
        let saturated = self.pool.num_idle() == 0
            && self.pool.size() >= self.pool.options().get_max_connections();
        let _waiting = saturated.then(|| Waiting::start(&self.waiting));
        Ok(Lease {
            connection: self.pool.acquire().await?,
            reusable: false,
        })
    }
}

/// A checked-out connection that is closed, not returned, unless the work on it finished. After a
/// timeout or cancellation sqlx would otherwise ping it on return with no time limit.
struct Lease {
    connection: PoolConnection<Postgres>,
    reusable: bool,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if !self.reusable {
            self.connection.close_on_drop();
        }
    }
}

/// Counts a caller as waiting for a connection for as long as it is alive.
struct Waiting<'a>(&'a AtomicUsize);

impl<'a> Waiting<'a> {
    fn start(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Self(count)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Reads a Discord id, which is stored in a `BIGINT` column with the same bit pattern.
fn id<T: From<NonZeroU64>>(row: &PgRow, column: &str) -> sqlx::Result<T> {
    optional_id(row, column)?.ok_or_else(|| sqlx::Error::ColumnDecode {
        index: column.to_owned(),
        source: "not a Discord id".into(),
    })
}

/// Like [`id`], with `NULL` and zero both meaning "none".
fn optional_id<T: From<NonZeroU64>>(row: &PgRow, column: &str) -> sqlx::Result<Option<T>> {
    let raw: Option<i64> = row.try_get(column)?;
    Ok(raw
        .and_then(|raw| NonZeroU64::new(raw.cast_unsigned()))
        .map(T::from))
}
