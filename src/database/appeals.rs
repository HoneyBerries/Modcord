use std::collections::HashSet;

use anyhow::Result;
use serenity::model::id::{GuildId, UserId};
use sqlx::postgres::{PgArguments, PgRow, Postgres};
use sqlx::query::Query;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use super::actions::{self, attach_deletions};
use super::{Database, optional_id};
use crate::model::Appeal;

macro_rules! select_appeals {
    ($filter:expr) => {
        concat!(
            "SELECT p.appeal_id, p.submitted_at, p.reason AS appeal_reason, \
                    p.guild_id AS appeal_guild_id, p.user_id AS appeal_user_id, \
                    a.action_id, a.guild_id, a.user_id, a.moderator_id, a.action, a.reason, \
                    a.timeout_duration, a.ban_duration, a.created_at \
             FROM moderation_appeals p \
             JOIN guild_moderation_actions a ON a.action_id = p.action_id ",
            $filter
        )
    };
}

/// Appeals that still need a moderator: open, and about an action that has not been reversed.
macro_rules! select_pending_appeals {
    ($filter:literal) => {
        select_appeals!(concat!(
            "WHERE p.is_open AND NOT EXISTS \
                (SELECT 1 FROM guild_moderation_action_reversals r WHERE r.action_id = p.action_id) \
             AND ",
            $filter,
            " ORDER BY p.submitted_at"
        ))
    };
}

impl Database {
    /// Fails with [`Gone`](super::Gone) if the action or its server is no longer stored. Returns `None`
    /// if the action has been reversed, in which case nothing is stored. The action's row is locked
    /// first, and a reversal takes the same lock, so a reversal cannot commit between the check and the
    /// insert.
    pub async fn create_appeal(
        &self,
        guild: GuildId,
        user: UserId,
        action_id: Uuid,
        reason: &str,
    ) -> Result<Option<Uuid>> {
        let appeal_id = Uuid::new_v4();
        self.transaction("create an appeal", async |connection| {
            actions::lock_action(connection, action_id).await?;
            let stored: Option<Uuid> = sqlx::query_scalar(
                "INSERT INTO moderation_appeals (appeal_id, guild_id, user_id, action_id, reason) \
                 SELECT $1::UUID, $2::BIGINT, $3::BIGINT, $4::UUID, $5::TEXT \
                 WHERE NOT EXISTS (SELECT 1 FROM guild_moderation_action_reversals r \
                                   WHERE r.action_id = $4::UUID) \
                 RETURNING appeal_id",
            )
            .bind(appeal_id)
            .bind(i64::from(guild))
            .bind(i64::from(user))
            .bind(action_id)
            .bind(reason)
            .fetch_optional(connection)
            .await?;
            Ok(stored)
        })
        .await
    }

    /// Opens an appeal again. Used when accepting it could not be carried out.
    pub async fn reopen_appeal(&self, guild: GuildId, appeal_id: Uuid) -> Result<bool> {
        self.run("reopen an appeal", async |connection| {
            let reopened = sqlx::query(
                "UPDATE moderation_appeals \
                 SET is_open = TRUE, resolution_note = NULL, resolved_at = NULL \
                 WHERE appeal_id = $1 AND guild_id = $2 AND NOT is_open",
            )
            .bind(appeal_id)
            .bind(i64::from(guild))
            .execute(connection)
            .await?;
            Ok(reopened.rows_affected() > 0)
        })
        .await
    }

    /// Closes an open appeal. This is also how a moderator claims an appeal: of two callers closing
    /// the same appeal, only one gets `true`.
    ///
    /// Returns `false` if the server has no open appeal with this id.
    pub async fn close_appeal(&self, guild: GuildId, appeal_id: Uuid, note: &str) -> Result<bool> {
        self.run("close an appeal", async |connection| {
            let closed = sqlx::query(
                "UPDATE moderation_appeals \
                 SET is_open = FALSE, resolution_note = $3, resolved_at = CURRENT_TIMESTAMP \
                 WHERE appeal_id = $1 AND guild_id = $2 AND is_open",
            )
            .bind(appeal_id)
            .bind(i64::from(guild))
            .bind(note)
            .execute(connection)
            .await?;
            Ok(closed.rows_affected() > 0)
        })
        .await
    }

    /// Any appeal of this server, open or not.
    pub async fn appeal(&self, guild: GuildId, appeal_id: Uuid) -> Result<Option<Appeal>> {
        self.run("load an appeal", async |connection| {
            let query = sqlx::query(select_appeals!(
                "WHERE p.appeal_id = $1 AND p.guild_id = $2"
            ))
            .bind(appeal_id)
            .bind(i64::from(guild));
            Ok(fetch_appeals(connection, query).await?.pop())
        })
        .await
    }

    /// Oldest first.
    pub async fn open_appeals(&self, guild: GuildId) -> Result<Vec<Appeal>> {
        self.run("load open appeals", async |connection| {
            let query =
                sqlx::query(select_pending_appeals!("p.guild_id = $1")).bind(i64::from(guild));
            fetch_appeals(connection, query).await
        })
        .await
    }

    /// Oldest first.
    pub async fn open_appeals_for_member(
        &self,
        guild: GuildId,
        user: UserId,
    ) -> Result<Vec<Appeal>> {
        self.run("load a member's open appeals", async |connection| {
            let query = sqlx::query(select_pending_appeals!(
                "p.guild_id = $1 AND p.user_id = $2"
            ))
            .bind(i64::from(guild))
            .bind(i64::from(user));
            fetch_appeals(connection, query).await
        })
        .await
    }

    /// The actions this user already has an open appeal for, in one server or in all of them.
    pub async fn appealed_action_ids(
        &self,
        user: UserId,
        guild: Option<GuildId>,
    ) -> Result<HashSet<Uuid>> {
        self.run("load appealed actions", async |connection| {
            let ids: Vec<Uuid> = sqlx::query_scalar(
                "SELECT action_id FROM moderation_appeals \
                 WHERE user_id = $1 AND is_open AND ($2::BIGINT IS NULL OR guild_id = $2)",
            )
            .bind(i64::from(user))
            .bind(guild.map(i64::from))
            .fetch_all(connection)
            .await?;
            Ok(ids.into_iter().collect())
        })
        .await
    }
}

async fn fetch_appeals(
    connection: &mut PgConnection,
    query: Query<'_, Postgres, PgArguments>,
) -> sqlx::Result<Vec<Appeal>> {
    let rows = query.fetch_all(&mut *connection).await?;
    let mut appeals = rows
        .iter()
        .filter_map(|row| from_row(row).transpose())
        .collect::<sqlx::Result<Vec<_>>>()?;
    attach_deletions(
        connection,
        appeals.iter_mut().map(|appeal| &mut appeal.action),
    )
    .await?;
    Ok(appeals)
}

/// `None` leaves out an appeal that has a zero id, or whose action does.
fn from_row(row: &PgRow) -> sqlx::Result<Option<Appeal>> {
    let (Some(guild_id), Some(user_id), Some(action)) = (
        optional_id(row, "appeal_guild_id")?,
        optional_id(row, "appeal_user_id")?,
        actions::from_row(row)?,
    ) else {
        return Ok(None);
    };
    Ok(Some(Appeal {
        id: row.try_get("appeal_id")?,
        submitted_at: row.try_get("submitted_at")?,
        guild_id,
        user_id,
        reason: row.try_get("appeal_reason")?,
        action,
    }))
}
