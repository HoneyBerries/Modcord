//! Moderation actions, the messages they removed and their reversals.

use std::collections::HashMap;

use anyhow::Result;
use chrono::{DateTime, Utc};
use serenity::model::id::{GuildId, UserId};
use sqlx::postgres::{PgArguments, PgRow, Postgres};
use sqlx::query::Query;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use super::{Database, optional_id};
use crate::model::{Action, ActionType, MessageDeletion};

macro_rules! select_actions {
    ($filter:literal) => {
        concat!(
            "SELECT action_id, guild_id, user_id, moderator_id, action, reason, \
                    timeout_duration, ban_duration, created_at \
             FROM guild_moderation_actions a ",
            $filter
        )
    };
}

impl Database {
    /// Fails with [`Gone`](super::Gone) if the server has no stored data.
    pub async fn record_action(&self, action: &Action) -> Result<()> {
        let (channels, messages): (Vec<i64>, Vec<i64>) = action
            .deletions
            .iter()
            .map(|deletion| {
                (
                    i64::from(deletion.channel_id),
                    i64::from(deletion.message_id),
                )
            })
            .unzip();

        self.transaction("record a moderation action", async |connection| {
            sqlx::query(
                "INSERT INTO guild_moderation_actions \
                    (action_id, guild_id, user_id, moderator_id, action, reason, \
                     timeout_duration, ban_duration, created_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            )
            .bind(action.id)
            .bind(i64::from(action.guild_id))
            .bind(i64::from(action.user_id))
            .bind(i64::from(action.moderator_id))
            .bind(action.kind.database_name())
            .bind(&action.reason)
            .bind(action.timeout_secs)
            .bind(action.ban_secs)
            .bind(action.created_at)
            .execute(&mut *connection)
            .await?;
            sqlx::query(
                "INSERT INTO guild_moderation_action_deletions (action_id, channel_id, message_id) \
                 SELECT $1, * FROM UNNEST($2::BIGINT[], $3::BIGINT[]) \
                 ON CONFLICT DO NOTHING",
            )
            .bind(action.id)
            .bind(&channels)
            .bind(&messages)
            .execute(connection)
            .await?;
            Ok(())
        })
        .await
    }

    /// Looks in every server; callers must check that the action belongs to theirs.
    pub async fn action(&self, action_id: Uuid) -> Result<Option<Action>> {
        self.run("load a moderation action", async |connection| {
            let query = sqlx::query(select_actions!("WHERE action_id = $1")).bind(action_id);
            Ok(fetch_actions(connection, query).await?.pop())
        })
        .await
    }

    /// A user's whole record in one server, newest first.
    pub async fn actions_for_member(&self, guild: GuildId, user: UserId) -> Result<Vec<Action>> {
        self.run("load a member's moderation actions", async |connection| {
            let query = sqlx::query(select_actions!(
                "WHERE guild_id = $1 AND user_id = $2 ORDER BY created_at DESC"
            ))
            .bind(i64::from(guild))
            .bind(i64::from(user));
            fetch_actions(connection, query).await
        })
        .await
    }

    /// A user's whole record across all servers, newest first.
    pub async fn actions_for_user(&self, user: UserId) -> Result<Vec<Action>> {
        self.run("load a user's moderation actions", async |connection| {
            let query = sqlx::query(select_actions!(
                "WHERE user_id = $1 ORDER BY created_at DESC"
            ))
            .bind(i64::from(user));
            fetch_actions(connection, query).await
        })
        .await
    }

    /// The server's latest actions that did something and have not been reversed.
    pub async fn recent_actions(&self, guild: GuildId, limit: u32) -> Result<Vec<Action>> {
        self.run("load recent moderation actions", async |connection| {
            let query = sqlx::query(select_actions!(
                "WHERE guild_id = $1 AND action <> 'NULL' AND NOT EXISTS \
                    (SELECT 1 FROM guild_moderation_action_reversals r \
                     WHERE r.action_id = a.action_id) \
                 ORDER BY created_at DESC LIMIT $2"
            ))
            .bind(i64::from(guild))
            .bind(i64::from(limit));
            fetch_actions(connection, query).await
        })
        .await
    }

    /// Like [`Database::recent_actions`], for one user and from `since` onwards.
    pub async fn recent_actions_for_member(
        &self,
        guild: GuildId,
        user: UserId,
        since: DateTime<Utc>,
    ) -> Result<Vec<Action>> {
        self.run("load a member's recent actions", async |connection| {
            let query = sqlx::query(select_actions!(
                "WHERE guild_id = $1 AND user_id = $2 AND created_at >= $3 AND action <> 'NULL' \
                    AND NOT EXISTS (SELECT 1 FROM guild_moderation_action_reversals r \
                                    WHERE r.action_id = a.action_id) \
                 ORDER BY created_at DESC"
            ))
            .bind(i64::from(guild))
            .bind(i64::from(user))
            .bind(since);
            fetch_actions(connection, query).await
        })
        .await
    }

    /// Temporary bans that have run out and should now be lifted, oldest first. A ban is left alone
    /// while a later ban of the same user in the same server is still in force.
    pub async fn expired_bans(&self) -> Result<Vec<Action>> {
        self.run("load expired bans", async |connection| {
            // Epoch arithmetic, because adding an absurdly long duration to a timestamp is an error
            // that would fail the query for everyone.
            let query = sqlx::query(select_actions!(
                "WHERE action = 'BAN' AND ban_duration > 0 \
                    AND EXTRACT(EPOCH FROM created_at) + ban_duration <= EXTRACT(EPOCH FROM now()) \
                    AND NOT EXISTS (SELECT 1 FROM guild_moderation_action_reversals r \
                                    WHERE r.action_id = a.action_id) \
                    AND NOT EXISTS ( \
                        SELECT 1 FROM guild_moderation_actions later \
                        WHERE later.guild_id = a.guild_id AND later.user_id = a.user_id \
                            AND later.action = 'BAN' AND later.created_at > a.created_at \
                            AND (later.ban_duration <= 0 \
                                 OR EXTRACT(EPOCH FROM later.created_at) + later.ban_duration \
                                    > EXTRACT(EPOCH FROM now())) \
                            AND NOT EXISTS (SELECT 1 FROM guild_moderation_action_reversals r \
                                            WHERE r.action_id = later.action_id)) \
                 ORDER BY created_at"
            ));
            fetch_actions(connection, query).await
        })
        .await
    }

    /// Marks an action as undone. Reversing it again replaces the earlier note. Any appeal still open
    /// about the action is closed in the same statement, because there is nothing left to appeal.
    pub async fn record_reversal(&self, action_id: Uuid, reason: &str) -> Result<()> {
        self.transaction("record a reversal", async |connection| {
            lock_action(connection, action_id).await?;
            sqlx::query(
                "WITH reversal AS ( \
                    INSERT INTO guild_moderation_action_reversals (action_id, reason) \
                    VALUES ($1, $2) \
                    ON CONFLICT (action_id) DO UPDATE SET \
                        reason = EXCLUDED.reason, reversed_at = EXCLUDED.reversed_at \
                 ) \
                 UPDATE moderation_appeals \
                 SET is_open = FALSE, resolution_note = $3, resolved_at = CURRENT_TIMESTAMP \
                 WHERE action_id = $1 AND is_open",
            )
            .bind(action_id)
            .bind(reason)
            .bind(REVERSED_APPEAL_NOTE)
            .execute(connection)
            .await?;
            Ok(())
        })
        .await
    }

    /// Whether the action has been reversed, or refused by Discord and recorded as not applied.
    pub async fn action_reversed(&self, action_id: Uuid) -> Result<bool> {
        self.run("check a reversal", async |connection| {
            let reversed = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM guild_moderation_action_reversals WHERE action_id = $1)",
            )
            .bind(action_id)
            .fetch_one(connection)
            .await?;
            Ok(reversed)
        })
        .await
    }
}

/// The note an appeal gets when its action is reversed before the appeal is decided.
const REVERSED_APPEAL_NOTE: &str = "The action was already reversed, so the appeal was closed.";

async fn fetch_actions(
    connection: &mut PgConnection,
    query: Query<'_, Postgres, PgArguments>,
) -> sqlx::Result<Vec<Action>> {
    let rows = query.fetch_all(&mut *connection).await?;
    let mut actions = rows
        .iter()
        .filter_map(|row| from_row(row).transpose())
        .collect::<sqlx::Result<Vec<_>>>()?;
    attach_deletions(connection, actions.iter_mut()).await?;
    Ok(actions)
}

/// Reads the columns of `guild_moderation_actions`; the deletions are loaded separately. A row with
/// a zero id comes back as `None`, to be left out: failing on it would fail the read for every other
/// row too.
pub(super) fn from_row(row: &PgRow) -> sqlx::Result<Option<Action>> {
    let id: Uuid = row.try_get("action_id")?;
    let (Some(guild_id), Some(user_id), Some(moderator_id)) = (
        optional_id(row, "guild_id")?,
        optional_id(row, "user_id")?,
        optional_id(row, "moderator_id")?,
    ) else {
        tracing::warn!("Skipping moderation action {id}: one of its Discord ids is 0");
        return Ok(None);
    };
    let kind: &str = row.try_get("action")?;
    Ok(Some(Action {
        id,
        created_at: row.try_get("created_at")?,
        guild_id,
        user_id,
        moderator_id,
        kind: kind
            .parse::<ActionType>()
            .map_err(|error| sqlx::Error::ColumnDecode {
                index: "action".to_owned(),
                source: Box::new(error),
            })?,
        reason: row.try_get("reason")?,
        timeout_secs: row.try_get("timeout_duration")?,
        ban_secs: row.try_get("ban_duration")?,
        deletions: Vec::new(),
    }))
}

/// Locks the action's row until the transaction ends. Recording a reversal and creating an appeal both
/// take this lock first, so neither can commit between the other's check and its insert.
pub(super) async fn lock_action(
    connection: &mut PgConnection,
    action_id: Uuid,
) -> sqlx::Result<()> {
    sqlx::query("SELECT 1 FROM guild_moderation_actions WHERE action_id = $1 FOR UPDATE")
        .bind(action_id)
        .fetch_optional(connection)
        .await?;
    Ok(())
}

pub(super) async fn attach_deletions(
    connection: &mut PgConnection,
    actions: impl Iterator<Item = &mut Action>,
) -> sqlx::Result<()> {
    let mut by_id: HashMap<Uuid, Vec<&mut Action>> = HashMap::new();
    for action in actions {
        by_id.entry(action.id).or_default().push(action);
    }
    if by_id.is_empty() {
        return Ok(());
    }

    let ids: Vec<Uuid> = by_id.keys().copied().collect();
    let rows = sqlx::query(
        "SELECT action_id, channel_id, message_id FROM guild_moderation_action_deletions \
         WHERE action_id = ANY($1) ORDER BY message_id",
    )
    .bind(ids)
    .fetch_all(connection)
    .await?;

    for row in rows {
        // A zero id names no message, so there is nothing to report for it.
        let (Some(channel_id), Some(message_id)) = (
            optional_id(&row, "channel_id")?,
            optional_id(&row, "message_id")?,
        ) else {
            continue;
        };
        let deletion = MessageDeletion {
            channel_id,
            message_id,
        };
        let action_id: Uuid = row.try_get("action_id")?;
        for action in by_id.get_mut(&action_id).into_iter().flatten() {
            action.deletions.push(deletion);
        }
    }
    Ok(())
}
