//! PostgreSQL access. A connection can die without either end being told, so nothing here waits for
//! the server indefinitely: queries, the liveness check and shutdown all have client-side time
//! limits, and a connection that did not answer in time is discarded instead of being reused.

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
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);

const MAX_CONNECTIONS: u32 = 10;
const MIN_CONNECTIONS: u32 = 2;
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_LIFETIME: Duration = Duration::from_secs(600);
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// Azure drops idle connections after about four minutes without telling either end, so one that has
/// been idle for longer than this is replaced instead of trusted.
const MAX_TRUSTED_IDLE: Duration = Duration::from_secs(180);
/// Checked before a connection is handed out, often for a Discord interaction, which expires after
/// three seconds.
const PING_TIMEOUT: Duration = Duration::from_secs(2);

/// A write found that what it belongs to is no longer stored: the server has removed the bot and its
/// data was purged, or the action in question was. Test for it with `error.is::<Gone>()`, and then
/// neither act on what could not be recorded nor recreate the data.
#[derive(Debug, thiserror::Error)]
#[error("the server or record this belongs to is no longer stored")]
pub struct Gone;

pub struct Database {
    pool: PgPool,
    waiting: AtomicUsize,
    query_timeout: Duration,
}

impl Database {
    /// Opens the pool and brings the schema up to date, taking over a database that the previous
    /// Liquibase-based bot managed if that is what it finds.
    pub async fn connect(config: &DatabaseConfig, password: &str) -> Result<Self> {
        let options = connect_options(&config.url, &config.username, password)?;
        // Goes to the log, so it is put together from the parts that are not secret.
        let target = format!(
            "{}:{}/{}",
            options.get_host(),
            options.get_port(),
            // PostgreSQL's own default.
            options.get_database().unwrap_or(options.get_username())
        );
        tracing::info!("Connecting to the database at {target}");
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
            .with_context(|| format!("could not connect to the database at {target}"))?;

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

    /// Waits for connections in use to be handed back, but not for ever: shutdown has to finish.
    pub async fn close(&self) {
        if tokio::time::timeout(CLOSE_TIMEOUT, self.pool.close())
            .await
            .is_err()
        {
            tracing::warn!("Database connections were still in use after {CLOSE_TIMEOUT:?}");
        }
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
            result.map_err(mark_gone)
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

fn mark_gone(error: sqlx::Error) -> anyhow::Error {
    // Every foreign key leads to a server's row or to one of its actions.
    let orphaned = error
        .as_database_error()
        .is_some_and(|error| error.is_foreign_key_violation());
    let error = anyhow::Error::new(error);
    if orphaned { error.context(Gone) } else { error }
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

/// Reads a Discord id, which is stored in a `BIGINT` column with the same bit pattern. `NULL` and
/// zero, which no Discord id is, both come back as `None`.
fn optional_id<T: From<NonZeroU64>>(row: &PgRow, column: &str) -> sqlx::Result<Option<T>> {
    let raw: Option<i64> = row.try_get(column)?;
    Ok(raw
        .and_then(|raw| NonZeroU64::new(raw.cast_unsigned()))
        .map(T::from))
}

#[cfg(test)]
mod tests {
    use serenity::model::id::GuildId;
    use testcontainers::ImageExt;
    use testcontainers::runners::AsyncRunner;
    use testcontainers_modules::postgres::Postgres as PostgresImage;

    use super::*;

    // Here rather than with the other database tests because it needs a shorter time limit than the
    // public API offers.
    #[tokio::test]
    #[ignore = "needs Docker"]
    async fn stuck_queries_time_out_without_draining_the_pool() -> Result<()> {
        let container = PostgresImage::default()
            .with_tag("18-alpine")
            .start()
            .await?;
        let address = format!(
            "{}:{}/postgres",
            container.get_host().await?,
            container.get_host_port_ipv4(5432).await?
        );
        let config = DatabaseConfig {
            url: format!("postgresql://{address}"),
            username: "postgres".into(),
        };
        let mut database = Database::connect(&config, "postgres").await?;
        database.query_timeout = Duration::from_millis(300);
        let guild = GuildId::new(1);

        let mut blocker =
            PgConnection::connect(&format!("postgresql://postgres:postgres@{address}")).await?;
        let mut lock = blocker.begin().await?;
        sqlx::raw_sql("LOCK TABLE guild_rules IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *lock)
            .await?;

        // More attempts than the pool has connections: each must be discarded, not held.
        for _ in 0..12 {
            let error = database.guild_rules(guild).await.unwrap_err();
            assert!(
                format!("{error:#}").contains("no answer within"),
                "{error:#}"
            );
        }
        // The same holds when the caller gives up before the database does.
        for _ in 0..12 {
            let abandoned =
                tokio::time::timeout(Duration::from_millis(50), database.guild_rules(guild)).await;
            assert!(abandoned.is_err());
        }
        // Unrelated queries still get a connection while the lock is held.
        assert_eq!(database.preferences(guild).await?, None);

        lock.rollback().await?;
        assert_eq!(database.guild_rules(guild).await?, None);
        assert!(database.pool_stats().total <= MAX_CONNECTIONS);
        Ok(())
    }
}
