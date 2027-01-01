//! Carries out one recorded moderation action on Discord and tells the server about it.
//!
//! The target is told first, then the messages are removed, then the action itself is applied, and
//! only an applied action is announced in the audit log. Failures are logged here, so callers only
//! learn whether the action went through.

use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use serenity::builder::{CreateMessage, EditMember};
use serenity::client::Context;
use serenity::model::Timestamp;
use serenity::model::id::{GuildId, UserId};
use tracing::{debug, error, warn};

use super::discord_error::UNKNOWN_MESSAGE;
use super::{error_code, is_permission_failure, timed};
use crate::app::App;
use crate::discord::embeds;
use crate::model::{Action, ActionType};

/// Discord rejects audit-log reasons longer than this.
const AUDIT_REASON_MAX_CHARS: usize = 512;

/// Applies `action`. Returns whether the action was applied and every message it names was removed.
pub async fn execute(app: &App, ctx: &Context, action: &Action) -> bool {
    let limit = app.config.moderation.discord_request_timeout;
    let notification = match action.kind {
        ActionType::Null => None,
        _ => match target_avatar(ctx, limit, action.user_id).await {
            Some(avatar) => Some(embeds::action_notification(action, &avatar)),
            None => {
                warn!(
                    action = %action.id,
                    guild = %action.guild_id,
                    user = %action.user_id,
                    "the target could not be loaded, so no notice is sent"
                );
                None
            }
        },
    };

    if let Some(message) = &notification {
        dm(app, ctx, action.user_id, message.clone()).await;
    }
    let messages_removed = delete_messages(ctx, limit, action).await;
    let applied = match apply(ctx, limit, action).await {
        Ok(applied) => applied,
        Err(error) => {
            log_failure(
                &format!("{} user {}", action.kind.db_name(), action.user_id),
                action,
                &error,
            );
            let warning = CreateMessage::new().content(failure_notice(action.kind, action.user_id));
            post_audit(app, ctx, action.guild_id, warning).await;
            false
        }
    };

    if applied && let Some(message) = notification {
        post_audit(app, ctx, action.guild_id, message).await;
    }
    applied && messages_removed
}

/// Sends `message` to `user` by direct message. Returns whether it was delivered; a failure is logged.
pub async fn dm(app: &App, ctx: &Context, user: UserId, message: CreateMessage) -> bool {
    let limit = app.config.moderation.discord_request_timeout;
    let sent: serenity::Result<()> = async {
        let channel = timed(limit, user.create_dm_channel(ctx)).await?;
        timed(limit, channel.send_message(ctx, message)).await?;
        Ok(())
    }
    .await;
    match sent {
        Ok(()) => true,
        Err(error) => {
            warn!(user = %user, "could not send a direct message: {error}");
            false
        }
    }
}

/// Posts `message` to the server's audit log channel, if it has one. Failures are logged.
pub async fn post_audit(app: &App, ctx: &Context, guild: GuildId, message: CreateMessage) {
    let channel = match app.preferences(guild).await {
        Ok(preferences) => preferences.audit_log_channel_id,
        Err(error) => {
            warn!(guild = %guild, "could not read the audit log channel: {error:#}");
            return;
        }
    };
    let Some(channel) = channel else {
        debug!(guild = %guild, "no audit log channel is set, so nothing is posted");
        return;
    };
    let limit = app.config.moderation.discord_request_timeout;
    if let Err(error) = timed(limit, channel.send_message(ctx, message)).await {
        warn!(guild = %guild, channel = %channel, "could not post to the audit log: {error}");
    }
}

/// Applies the action itself. `Ok(false)` means there was nothing to apply, which is not a failure.
async fn apply(ctx: &Context, limit: Duration, action: &Action) -> serenity::Result<bool> {
    let (guild, user) = (action.guild_id, action.user_id);
    let reason = audit_reason(&action.reason);
    match action.kind {
        ActionType::Null | ActionType::Warn | ActionType::Delete => Ok(true),
        ActionType::Timeout => {
            let Some(until) = timeout_until(Utc::now(), action.timeout_secs) else {
                warn!(
                    action = %action.id,
                    guild = %guild,
                    user = %user,
                    seconds = action.timeout_secs,
                    "not timing out: the duration is not positive"
                );
                return Ok(false);
            };
            let edit = EditMember::new()
                .disable_communication_until_datetime(Timestamp::from(until))
                .audit_log_reason(&reason);
            timed(limit, guild.edit_member(ctx, user, edit)).await?;
            Ok(true)
        }
        ActionType::Kick => {
            timed(limit, guild.kick_with_reason(&ctx.http, user, &reason)).await?;
            Ok(true)
        }
        ActionType::Ban => {
            timed(limit, guild.ban_with_reason(&ctx.http, user, 0, &reason)).await?;
            Ok(true)
        }
        ActionType::Unban => {
            timed(limit, ctx.http.remove_ban(guild, user, Some(&reason))).await?;
            Ok(true)
        }
    }
}

/// Removes the messages `action` names. A message that is already gone counts as removed.
async fn delete_messages(ctx: &Context, limit: Duration, action: &Action) -> bool {
    let mut all_removed = true;
    for deletion in &action.deletions {
        let removed = timed(
            limit,
            ctx.http
                .delete_message(deletion.channel_id, deletion.message_id, None),
        )
        .await;
        match removed {
            Ok(()) => {}
            Err(error) if error_code(&error) == Some(UNKNOWN_MESSAGE) => {
                debug!(
                    action = %action.id,
                    channel = %deletion.channel_id,
                    message = %deletion.message_id,
                    "message is already deleted"
                );
            }
            Err(error) => {
                log_failure(
                    &format!("delete message {}", deletion.message_id),
                    action,
                    &error,
                );
                all_removed = false;
            }
        }
    }
    all_removed
}

/// The avatar shown on the notice, from the cache or else from Discord. `None` when the user cannot
/// be loaded, which is not the same as the user not existing.
async fn target_avatar(ctx: &Context, limit: Duration, user: UserId) -> Option<String> {
    let cached = ctx.cache.user(user).map(|user| user.face());
    if cached.is_some() {
        return cached;
    }
    match timed(limit, ctx.http.get_user(user)).await {
        Ok(user) => Some(user.face()),
        Err(error) => {
            warn!(user = %user, "could not load the user: {error}");
            None
        }
    }
}

fn log_failure(operation: &str, action: &Action, error: &serenity::Error) {
    if is_permission_failure(error) {
        warn!(
            action = %action.id,
            guild = %action.guild_id,
            user = %action.user_id,
            moderator = %action.moderator_id,
            "permission denied: could not {operation}: {error}"
        );
    } else {
        error!(
            action = %action.id,
            guild = %action.guild_id,
            user = %action.user_id,
            moderator = %action.moderator_id,
            "could not {operation}: {error}"
        );
    }
}

/// Cuts an audit-log reason down to what Discord accepts, on a character boundary.
pub(crate) fn audit_reason(reason: &str) -> String {
    reason.chars().take(AUDIT_REASON_MAX_CHARS).collect()
}

/// When a timeout started at `now` with `secs` seconds ends. Only a positive duration can time out.
pub(crate) fn timeout_until(now: DateTime<Utc>, secs: i64) -> Option<DateTime<Utc>> {
    if secs <= 0 {
        return None;
    }
    now.checked_add_signed(TimeDelta::try_seconds(secs)?)
}

/// The audit-log notice for an action that could not be applied.
pub(crate) fn failure_notice(kind: ActionType, user: UserId) -> String {
    format!(
        "⚠️ Could not {} <@{user}>: the Modcord role is too low or lacks permission. Run `/setup` to diagnose.",
        kind.db_name()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000, 0).unwrap()
    }

    #[test]
    fn short_audit_reasons_are_kept_whole() {
        assert_eq!(audit_reason("spam"), "spam");
        assert_eq!(audit_reason(""), "");
    }

    #[test]
    fn long_audit_reasons_are_cut_to_512_characters_not_bytes() {
        let reason = "é".repeat(600);
        assert_eq!(audit_reason(&reason), "é".repeat(AUDIT_REASON_MAX_CHARS));
    }

    #[test]
    fn only_a_positive_timeout_ends_after_its_duration() {
        assert_eq!(
            timeout_until(now(), 600),
            Some(now() + TimeDelta::seconds(600))
        );
        assert_eq!(timeout_until(now(), 0), None);
        assert_eq!(timeout_until(now(), -1), None);
        assert_eq!(timeout_until(now(), i64::MAX), None);
    }

    #[test]
    fn a_failed_action_is_reported_with_its_name_and_the_user() {
        assert_eq!(
            failure_notice(ActionType::Timeout, UserId::new(42)),
            "⚠️ Could not TIMEOUT <@42>: the Modcord role is too low or lacks permission. Run `/setup` to diagnose."
        );
    }
}
