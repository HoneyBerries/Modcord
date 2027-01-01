//! What the gateway's events do to the bot's state. Every handler logs its own failures and returns, so
//! no event can panic or end the connection. Work that can take a while is spawned.

use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use serenity::builder::CreateMessage;
use serenity::client::{Context, FullEvent};
use serenity::model::channel::Message;
use serenity::model::event::MessageUpdateEvent;
use serenity::model::guild::Member;
use serenity::model::id::{GuildId, MessageId, RoleId};
use tracing::{debug, error, warn};

use super::content::{chat_message, is_moderatable};
use super::embeds;
use super::onboarding;
use crate::app::App;
use crate::model::Exempt;
use crate::moderation::execute::post_audit;
use crate::moderation::pipeline::enqueue;
use crate::moderation::timed;

pub async fn handle(app: &Arc<App>, ctx: &Context, event: &FullEvent) {
    match event {
        FullEvent::Message { new_message } => on_message(app, ctx, new_message).await,
        FullEvent::MessageUpdate { event, .. } => on_message_update(app, ctx, event).await,
        FullEvent::MessageDelete {
            guild_id,
            deleted_message_id,
            ..
        } => on_message_delete(app, *guild_id, *deleted_message_id).await,
        FullEvent::GuildCreate { guild, is_new } => {
            if joined_server(*is_new) {
                set_up_new_server(app, ctx, guild.id);
            }
        }
        FullEvent::GuildDelete { incomplete, .. } => {
            on_guild_removed(app, incomplete.id, incomplete.unavailable).await;
        }
        FullEvent::GuildRoleDelete {
            guild_id,
            removed_role_id,
            ..
        } => forget_exemption(app, *guild_id, Exempt::Role(*removed_role_id)).await,
        FullEvent::GuildMemberRemoval { guild_id, user, .. } => {
            forget_exemption(app, *guild_id, Exempt::User(user.id)).await;
        }
        _ => {}
    }
}

async fn on_message(app: &Arc<App>, ctx: &Context, message: &Message) {
    let Some(guild) = message.guild_id else {
        return;
    };
    if !is_moderatable(message) {
        return;
    }
    let roles = message
        .member
        .as_ref()
        .map_or(&[][..], |member| member.roles.as_slice());
    queue_if_not_excluded(app, ctx, guild, message, roles, None).await;
}

/// An edit matters only when the message is still in the window that the model is shown, and an
/// edit that only changes embeds (which Discord reports without an edit time) is ignored.
async fn on_message_update(app: &Arc<App>, ctx: &Context, event: &MessageUpdateEvent) {
    let Some(guild) = event.guild_id else {
        return;
    };
    let window = app.config.moderation.history_context_max_age;
    let now = Utc::now();
    let too_old = event
        .timestamp
        .is_some_and(|sent| !within_window(*sent, now, window));
    if event.edited_timestamp.is_none() || too_old {
        return;
    }

    let limit = app.config.moderation.discord_request_timeout;
    let message = match timed(limit, ctx.http.get_message(event.channel_id, event.id)).await {
        Ok(message) => message,
        Err(error) => {
            warn!(guild = %guild, message = %event.id, "could not load an edited message: {error}");
            return;
        }
    };
    if !is_moderatable(&message) || !within_window(*message.timestamp, now, window) {
        return;
    }
    let member = match timed(limit, ctx.http.get_member(guild, message.author.id)).await {
        Ok(member) => member,
        Err(error) => {
            warn!(guild = %guild, message = %event.id, "could not load the author of an edited message: {error}");
            return;
        }
    };
    queue_if_not_excluded(app, ctx, guild, &message, &member.roles, Some(&member)).await;
}

async fn on_message_delete(app: &Arc<App>, guild: Option<GuildId>, message: MessageId) {
    let Some(guild) = guild else {
        return;
    };
    match app.preferences(guild).await {
        Ok(preferences) if preferences.remove_on_delete => app.queues.remove(guild, message),
        Ok(_) => {}
        Err(error) => {
            warn!(guild = %guild, "could not read the settings, so a deleted message stays queued: {error:#}");
        }
    }
}

/// A server that has just been removed is purged. One that is unavailable, because Discord is having
/// an outage, keeps its data: the bot is still in it.
async fn on_guild_removed(app: &Arc<App>, guild: GuildId, unavailable: bool) {
    if !is_removal(unavailable) {
        debug!(guild = %guild, "a server went unavailable, so its data is kept");
        return;
    }
    app.queues.evict(guild);
    if let Err(error) = app.db.purge_guild(guild).await {
        error!(guild = %guild, "could not purge the data of a server the bot has left: {error:#}");
    }
    app.forget_guild(guild).await;
}

async fn forget_exemption(app: &Arc<App>, guild: GuildId, target: Exempt) {
    if let Err(error) = app.remove_exemption(guild, target).await {
        error!(guild = %guild, "could not remove an exclusion for a deleted role or departed member: {error:#}");
    }
}

/// Sets the server up and posts the welcome message, in the background so the gateway keeps moving.
/// The welcome is posted even when setup failed, since it still says what the bot does.
fn set_up_new_server(app: &Arc<App>, ctx: &Context, guild: GuildId) {
    let task_app = Arc::clone(app);
    let task_ctx = ctx.clone();
    app.runs.spawn(async move {
        if let Err(error) = onboarding::setup_guild(&task_app, &task_ctx, guild).await {
            error!(guild = %guild, "could not set up the server: {error:#}");
        }
        welcome(&task_app, &task_ctx, guild).await;
    });
}

async fn welcome(app: &App, ctx: &Context, guild: GuildId) {
    let preferences = match app.preferences(guild).await {
        Ok(preferences) => preferences,
        Err(error) => {
            warn!(guild = %guild, "could not read the settings for the welcome message: {error:#}");
            return;
        }
    };
    let embed = embeds::welcome(
        preferences.rules_channel_id,
        preferences.audit_log_channel_id,
    );
    post_audit(app, ctx, guild, CreateMessage::new().embed(embed)).await;
}

/// Queues a message unless the server excludes its author, channel or one of the author's roles.
/// `member` is the author's server membership when it is known, which names them as the server does.
async fn queue_if_not_excluded(
    app: &Arc<App>,
    ctx: &Context,
    guild: GuildId,
    message: &Message,
    roles: &[RoleId],
    member: Option<&Member>,
) {
    let exemptions = match app.exemptions(guild).await {
        Ok(exemptions) => exemptions,
        Err(error) => {
            warn!(guild = %guild, "could not read the exclusions, so the message is ignored: {error:#}");
            return;
        }
    };
    if exemptions.covers(message.author.id, message.channel_id, roles) {
        return;
    }

    let mut chat = {
        let server = ctx.cache.guild(guild);
        chat_message(message, &server.as_deref())
    };
    if let Some(member) = member {
        chat.author_name = member.display_name().to_owned();
    }
    enqueue(app, ctx, guild, chat);
}

/// Whether a `GuildCreate` event is for a server the bot has just joined, rather than one it was
/// already in when it connected.
pub fn joined_server(is_new: Option<bool>) -> bool {
    is_new == Some(true)
}

/// Whether a `GuildDelete` event means the bot has left the server, rather than that Discord has lost
/// track of it.
pub fn is_removal(unavailable: bool) -> bool {
    !unavailable
}

/// Whether a message sent at `sent` is still inside the window the model is shown.
pub fn within_window(sent: DateTime<Utc>, now: DateTime<Utc>, window: std::time::Duration) -> bool {
    let window = TimeDelta::from_std(window).unwrap_or(TimeDelta::MAX);
    now.signed_duration_since(sent) <= window
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::TimeZone;

    use super::*;

    #[test]
    fn only_a_server_that_is_new_to_the_bot_is_set_up_as_joined() {
        assert!(joined_server(Some(true)));
        assert!(!joined_server(Some(false)));
        assert!(!joined_server(None));
    }

    #[test]
    fn only_a_server_that_is_really_gone_is_purged() {
        assert!(is_removal(false));
        assert!(!is_removal(true));
    }

    #[test]
    fn a_message_is_in_the_window_up_to_exactly_its_age_limit() {
        let now = Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap();
        let window = Duration::from_secs(24 * 60 * 60);
        assert!(within_window(now - TimeDelta::hours(24), now, window));
        assert!(!within_window(
            now - TimeDelta::hours(24) - TimeDelta::seconds(1),
            now,
            window
        ));
    }

    #[test]
    fn a_message_from_the_future_is_treated_as_current() {
        let now = Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap();
        assert!(within_window(
            now + TimeDelta::seconds(5),
            now,
            Duration::from_secs(60)
        ));
    }

    #[test]
    fn a_window_too_long_to_represent_keeps_every_message() {
        let now = Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap();
        assert!(within_window(
            now - TimeDelta::days(10_000),
            now,
            Duration::MAX
        ));
    }
}
