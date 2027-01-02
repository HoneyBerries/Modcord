//! Bot operators, data retention, removal of a server's data and pool health.

use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serenity::model::id::{GuildId, UserId};
use sqlx::Connection;

use super::Database;

/// A health check that takes this long counts as failed. It leaves room to replace one dead
/// connection and still answer a Discord interaction, which expires after three seconds.
const HEALTH_TIMEOUT: Duration = Duration::from_millis(2500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolStats {
    pub active: u32,
    pub idle: u32,
    pub total: u32,
    pub max: u32,
    /// Callers queued for a connection because the pool is full.
    pub waiting: usize,
}

impl Database {
    pub async fn is_special_user(&self, user: UserId) -> Result<bool> {
        self.run("check for a special user", async |connection| {
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM special_users WHERE user_id = $1)")
                .bind(i64::from(user))
                .fetch_one(connection)
                .await
        })
        .await
    }

    pub async fn add_special_user(&self, user: UserId, username: &str) -> Result<()> {
        self.run("add a special user", async |connection| {
            sqlx::query(
                "INSERT INTO special_users (user_id, username) VALUES ($1, $2) \
                 ON CONFLICT (user_id) DO UPDATE SET username = EXCLUDED.username",
            )
            .bind(i64::from(user))
            .bind(username)
            .execute(connection)
            .await?;
            Ok(())
        })
        .await
    }

    pub async fn remove_special_user(&self, user: UserId) -> Result<()> {
        self.run("remove a special user", async |connection| {
            sqlx::query("DELETE FROM special_users WHERE user_id = $1")
                .bind(i64::from(user))
                .execute(connection)
                .await?;
            Ok(())
        })
        .await
    }

    /// Deletes actions older than `days`, with everything attached to them, and returns how many.
    /// Actions with an open appeal or a temporary ban that is still running are kept.
    pub async fn purge_old_actions(&self, days: u32) -> Result<u64> {
        let days = retention_days(days)?;
        self.run("purge old moderation actions", async |connection| {
            let purged = sqlx::query(
                "DELETE FROM guild_moderation_actions a \
                 WHERE a.created_at < now() - make_interval(days => $1) \
                    AND NOT EXISTS (SELECT 1 FROM moderation_appeals p \
                                    WHERE p.action_id = a.action_id AND p.is_open) \
                    AND (a.ban_duration <= 0 \
                         OR EXTRACT(EPOCH FROM a.created_at) + a.ban_duration \
                            < EXTRACT(EPOCH FROM now()))",
            )
            .bind(days)
            .execute(connection)
            .await?;
            Ok(purged.rows_affected())
        })
        .await
    }

    /// Erases the free text of appeals resolved more than `days` ago and returns how many.
    pub async fn redact_old_appeals(&self, days: u32) -> Result<u64> {
        let days = retention_days(days)?;
        self.run("redact old appeal text", async |connection| {
            let redacted = sqlx::query(
                "UPDATE moderation_appeals SET reason = '', resolution_note = NULL \
                 WHERE NOT is_open AND resolved_at < now() - make_interval(days => $1) \
                    AND (reason <> '' OR resolution_note IS NOT NULL)",
            )
            .bind(days)
            .execute(connection)
            .await?;
            Ok(redacted.rows_affected())
        })
        .await
    }

    /// Deletes everything stored about a server.
    pub async fn purge_guild(&self, guild: GuildId) -> Result<()> {
        self.run("purge a server's data", async |connection| {
            // Every other table references this one, directly or indirectly, with ON DELETE CASCADE.
            sqlx::query("DELETE FROM guild_preferences WHERE guild_id = $1")
                .bind(i64::from(guild))
                .execute(connection)
                .await?;
            Ok(())
        })
        .await
    }

    /// Succeeds if the database currently answers.
    pub async fn ping(&self) -> Result<()> {
        let ping = self.run("reach the database", async |connection| {
            connection.ping().await
        });
        tokio::time::timeout(HEALTH_TIMEOUT, ping)
            .await
            .context("database health check timed out")?
    }

    pub fn pool_stats(&self) -> PoolStats {
        let total = self.pool.size();
        let idle = u32::try_from(self.pool.num_idle()).map_or(total, |idle| idle.min(total));
        PoolStats {
            active: total - idle,
            idle,
            total,
            max: self.pool.options().get_max_connections(),
            waiting: self.waiting.load(Ordering::Relaxed),
        }
    }
}

fn retention_days(days: u32) -> Result<i32> {
    // Zero days would delete everything.
    ensure!(days > 0, "retention period must be at least one day");
    i32::try_from(days).context("retention period is too long")
}
