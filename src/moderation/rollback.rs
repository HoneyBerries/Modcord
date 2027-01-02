//! Undoes a moderation action where Discord allows it, for the rollback command.

use std::time::Duration;

use anyhow::Result;
use serenity::builder::EditMember;
use serenity::client::Context;
use serenity::model::id::GuildId;
use tracing::{info, warn};
use uuid::Uuid;

use super::discord_error::UNKNOWN_BAN;
use super::execute::audit_reason;
use super::{error_code, timed};
use crate::app::App;
use crate::model::{Action, ActionType};

/// Returns whether the action is undone. An action with no automated reversal is recorded as undone
/// without anything being done on Discord, as the Java bot did. The reversal is recorded only once
/// Discord has accepted it.
pub async fn rollback(
    app: &App,
    ctx: &Context,
    guild: GuildId,
    action_id: Uuid,
    reason: &str,
) -> Result<bool> {
    let Some(action) = app.database.action(action_id).await? else {
        warn!(action = %action_id, "cannot roll back: the action is not stored");
        return Ok(false);
    };
    if action.guild_id != guild {
        warn!(action = %action_id, guild = %guild, "cannot roll back: the action belongs to another server");
        return Ok(false);
    }

    let limit = app.config.moderation.discord_request_timeout;
    let audit = audit_reason(&rollback_reason(action_id, reason));
    let undone = match reverse(ctx, limit, &action, &audit).await {
        Ok(()) => true,
        Err(error) => {
            warn!(action = %action_id, guild = %guild, "could not undo the action: {error}");
            false
        }
    };
    if undone {
        app.database.record_reversal(action_id, reason).await?;
    }
    Ok(undone)
}

async fn reverse(
    ctx: &Context,
    limit: Duration,
    action: &Action,
    audit: &str,
) -> serenity::Result<()> {
    match action.kind {
        ActionType::Ban => {
            let lifted = timed(
                limit,
                ctx.http
                    .remove_ban(action.guild_id, action.user_id, Some(audit)),
            )
            .await;
            match lifted {
                // A moderator already lifted the ban by hand, so there is nothing left to undo.
                Err(error) if error_code(&error) == Some(UNKNOWN_BAN) => {
                    info!(action = %action.id, "the ban was already lifted on Discord");
                    Ok(())
                }
                other => other,
            }
        }
        ActionType::Timeout => {
            let edit = EditMember::new()
                .enable_communication()
                .audit_log_reason(audit);
            timed(
                limit,
                action.guild_id.edit_member(ctx, action.user_id, edit),
            )
            .await
            .map(|_member| ())
        }
        ActionType::Unban
        | ActionType::Kick
        | ActionType::Warn
        | ActionType::Delete
        | ActionType::Null => {
            info!(action = %action.id, kind = %action.kind, "has no automated reversal, so it is only marked as undone");
            Ok(())
        }
    }
}

fn rollback_reason(action_id: Uuid, reason: &str) -> String {
    format!("Rollback of action {action_id}: {reason}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_audit_reason_names_the_action_and_the_moderator_reason() {
        let id = Uuid::from_u128(7);
        assert_eq!(
            rollback_reason(id, "appeal accepted"),
            format!("Rollback of action {id}: appeal accepted")
        );
    }

    #[test]
    fn a_long_rollback_reason_is_still_cut_for_the_audit_log() {
        let id = Uuid::from_u128(7);
        let reason = audit_reason(&rollback_reason(id, &"x".repeat(1000)));
        assert_eq!(reason.chars().count(), 512);
        assert!(reason.starts_with("Rollback of action"));
    }
}
