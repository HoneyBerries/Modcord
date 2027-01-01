//! The background jobs: the rules and channel guidelines the model is shown are kept fresh, temporary bans
//! are lifted when they run out, and data past its retention is purged.
//!
//! Each job runs on its own interval until shutdown. A job is skipped while the database cannot be
//! reached, and its failures are logged, so a bad run never ends the job.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use futures::StreamExt;
use serenity::client::Context;
use serenity::model::channel::{ChannelType, Message};
use serenity::model::id::{ChannelId, GuildId};
use tokio::time::{Instant, Interval, MissedTickBehavior, interval, interval_at};
use tracing::{debug, error, info, warn};

use crate::app::App;
use crate::discord::content::chat_message;
use crate::discord::onboarding;
use crate::model::{Action, ChannelGuidelines, GuildRules};
use crate::moderation::discord_error::UNKNOWN_BAN;
use crate::moderation::{error_code, timed};

const UNBAN_PERIOD: Duration = Duration::from_secs(60);
const RETENTION_DELAY: Duration = Duration::from_secs(60);
const RETENTION_PERIOD: Duration = Duration::from_secs(24 * 60 * 60);
/// How many servers are synchronised at the same time.
const SERVERS_AT_ONCE: usize = 8;
const RULES_MESSAGE_LIMIT: u8 = 100;

/// Starts every job. Called once, when the cache is first complete, because the jobs read the servers
/// the bot is in.
pub fn start(app: &Arc<App>, ctx: &Context) {
    let rules_every = app.config.cache.rules_refresh;
    let guidelines_every = app.config.cache.channel_guidelines_refresh;
    spawn_every(
        app,
        ctx,
        "guild rules",
        interval(rules_every),
        |app, ctx| async move {
            sync_rules(&app, &ctx).await;
        },
    );
    spawn_every(
        app,
        ctx,
        "channel guidelines",
        interval_at(
            Instant::now() + guidelines_start_delay(rules_every),
            guidelines_every,
        ),
        |app, ctx| async move {
            sync_guidelines(&app, &ctx).await;
        },
    );
    spawn_every(
        app,
        ctx,
        "unban watcher",
        interval(UNBAN_PERIOD),
        |app, ctx| async move {
            lift_expired_bans(&app, &ctx).await;
        },
    );
    spawn_every(
        app,
        ctx,
        "retention purge",
        interval_at(Instant::now() + RETENTION_DELAY, RETENTION_PERIOD),
        |app, _ctx| async move {
            purge_expired_data(&app).await;
        },
    );
}

/// When the channel guidelines sync first runs. Started together, the two syncs would run at the same instant
/// whenever their periods line up, so the guidelines sync waits half a rules period first.
fn guidelines_start_delay(rules_every: Duration) -> Duration {
    rules_every / 2
}

fn spawn_every<F, Fut>(app: &Arc<App>, ctx: &Context, name: &'static str, ticker: Interval, job: F)
where
    F: Fn(Arc<App>, Context) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    app.runs
        .spawn(run_every(Arc::clone(app), ctx.clone(), name, ticker, job));
}

async fn run_every<F, Fut>(
    app: Arc<App>,
    ctx: Context,
    name: &'static str,
    mut ticker: Interval,
    job: F,
) where
    F: Fn(Arc<App>, Context) -> Fut,
    Fut: Future<Output = ()>,
{
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = app.shutdown.cancelled() => return,
            _ = ticker.tick() => {}
        }
        if let Err(error) = app.db.ping().await {
            warn!("skipping the {name} because the database is unavailable: {error:#}");
            continue;
        }
        debug!("the {name} started");
        job(Arc::clone(&app), ctx.clone()).await;
    }
}

/// Keeps each server's rules up to date from its rules channel, or records that it has none.
async fn sync_rules(app: &App, ctx: &Context) {
    futures::stream::iter(ctx.cache.guilds())
        .for_each_concurrent(SERVERS_AT_ONCE, |guild| async move {
            if let Err(error) = sync_server_rules(app, ctx, guild).await {
                warn!(guild = %guild, "could not update the rules: {error:#}");
            }
        })
        .await;
}

async fn sync_server_rules(app: &App, ctx: &Context, guild: GuildId) -> anyhow::Result<()> {
    onboarding::ensure_guild(app, ctx, guild).await?;
    let stored = app.db.guild_rules(guild).await?;
    let Some(channel) = rules_channel(app, ctx, guild).await? else {
        debug!(guild = %guild, "no rules channel is configured");
        let none = GuildRules {
            guild_id: guild,
            rules_channel_id: None,
            rules_text: None,
        };
        if rules_changed(stored.as_ref(), &none) {
            app.db.save_guild_rules(&none).await?;
        }
        return Ok(());
    };

    let limit = app.config.moderation.discord_request_timeout;
    let messages = timed(
        limit,
        ctx.http
            .get_messages(channel, None, Some(RULES_MESSAGE_LIMIT)),
    )
    .await
    .with_context(|| format!("could not read the rules channel {channel}"))?;
    let text = rules_text(ctx, guild, &messages);
    if text.trim().is_empty() {
        debug!(guild = %guild, "the rules channel is empty");
        return Ok(());
    }
    let fresh = GuildRules {
        guild_id: guild,
        rules_channel_id: Some(channel),
        rules_text: Some(text),
    };
    if rules_changed(stored.as_ref(), &fresh) {
        app.db.save_guild_rules(&fresh).await?;
    }
    Ok(())
}

/// Whether storing `fresh` would change the stored rules. A row that is not stored counts as no rules.
pub fn rules_changed(stored: Option<&GuildRules>, fresh: &GuildRules) -> bool {
    let Some(stored) = stored else {
        return fresh.rules_channel_id.is_some() || fresh.rules_text.is_some();
    };
    stored != fresh
}

/// Whether storing `fresh` would change a channel's stored guidelines. A missing row counts as no text.
pub fn guidelines_changed(stored: Option<&ChannelGuidelines>, fresh: &ChannelGuidelines) -> bool {
    let stored_text = stored.and_then(|stored| stored.text.as_deref());
    stored_text != fresh.text.as_deref()
}

/// The stored rules channel, then the one in the rules already stored, then the one found by setting the
/// server up again.
async fn rules_channel(
    app: &App,
    ctx: &Context,
    guild: GuildId,
) -> anyhow::Result<Option<ChannelId>> {
    if let Some(channel) = app
        .db
        .preferences(guild)
        .await?
        .and_then(|preferences| preferences.rules_channel_id)
    {
        return Ok(Some(channel));
    }
    if let Some(channel) = app
        .db
        .guild_rules(guild)
        .await?
        .and_then(|rules| rules.rules_channel_id)
    {
        return Ok(Some(channel));
    }
    debug!(guild = %guild, "no rules channel is stored, so the server is set up again");
    Ok(onboarding::setup_guild(app, ctx, guild)
        .await?
        .rules_channel_id)
}

/// The rules as the model reads them: each message's text and embeds, oldest first, with blank messages
/// left out.
fn rules_text(ctx: &Context, guild: GuildId, newest_first: &[Message]) -> String {
    let server = ctx.cache.guild(guild);
    newest_first
        .iter()
        .rev()
        .map(|message| chat_message(message, &server.as_deref()).content)
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Stores the topic of every text channel, or an empty topic, so the model knows each channel's
/// guidelines.
async fn sync_guidelines(app: &App, ctx: &Context) {
    futures::stream::iter(ctx.cache.guilds())
        .for_each_concurrent(SERVERS_AT_ONCE, |guild| async move {
            if let Err(error) = sync_server_guidelines(app, ctx, guild).await {
                warn!(guild = %guild, "could not update the channel guidelines: {error:#}");
            }
        })
        .await;
}

async fn sync_server_guidelines(app: &App, ctx: &Context, guild: GuildId) -> anyhow::Result<()> {
    onboarding::ensure_guild(app, ctx, guild).await?;
    let topics: Vec<(ChannelId, Option<String>)> = {
        let Some(server) = ctx.cache.guild(guild) else {
            return Ok(());
        };
        server
            .channels
            .values()
            .filter(|channel| channel.kind == ChannelType::Text)
            .map(|channel| (channel.id, channel.topic.clone()))
            .collect()
    };
    let stored: HashMap<ChannelId, ChannelGuidelines> = app
        .db
        .guild_channel_guidelines(guild)
        .await?
        .into_iter()
        .map(|guidelines| (guidelines.channel_id, guidelines))
        .collect();
    for (channel, topic) in topics {
        let text = topic.filter(|topic| !topic.trim().is_empty());
        let guidelines = ChannelGuidelines {
            guild_id: guild,
            channel_id: channel,
            text,
        };
        if !guidelines_changed(stored.get(&channel), &guidelines) {
            continue;
        }
        if let Err(error) = app.db.save_channel_guidelines(&guidelines).await {
            warn!(guild = %guild, channel = %channel, "could not store the channel guidelines: {error:#}");
        }
    }
    Ok(())
}

/// Lifts the temporary bans that have run out, in the servers the bot is still in.
async fn lift_expired_bans(app: &App, ctx: &Context) {
    let expired = match app.db.expired_bans().await {
        Ok(expired) => expired,
        Err(error) => {
            warn!("could not load the expired bans: {error:#}");
            return;
        }
    };
    let present: HashSet<GuildId> = ctx.cache.guilds().into_iter().collect();
    for ban in expired.iter().filter(|ban| present.contains(&ban.guild_id)) {
        lift_ban(app, ctx, ban).await;
    }
}

async fn lift_ban(app: &App, ctx: &Context, ban: &Action) {
    let limit = app.config.moderation.discord_request_timeout;
    let reason = format!("Auto-unban: ban duration expired (action {})", ban.id);
    let result = timed(
        limit,
        ctx.http
            .remove_ban(ban.guild_id, ban.user_id, Some(reason.as_str())),
    )
    .await;
    let note = match unban_outcome(result.as_ref().map(|_| ()).map_err(error_code)) {
        UnbanOutcome::Lifted => "expired",
        UnbanOutcome::AlreadyLifted => "already_unbanned",
        UnbanOutcome::Failed => {
            if let Err(error) = &result {
                warn!(guild = %ban.guild_id, user = %ban.user_id, action = %ban.id, "could not lift an expired ban, and will try again: {error}");
            }
            return;
        }
    };
    info!(guild = %ban.guild_id, user = %ban.user_id, action = %ban.id, "the ban has run out ({note})");
    if let Err(error) = app.db.record_reversal(ban.id, note).await {
        warn!(action = %ban.id, "could not record that the ban was lifted: {error:#}");
    }
}

/// What became of an attempt to lift a ban.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnbanOutcome {
    /// Discord lifted the ban now.
    Lifted,
    /// Discord says the user was not banned, so there is nothing left to lift.
    AlreadyLifted,
    /// Discord refused for some other reason, so the ban is tried again later.
    Failed,
}

/// Decides what a failed or successful unban means, from the Discord error code of a failure.
pub fn unban_outcome(result: Result<(), Option<isize>>) -> UnbanOutcome {
    match result {
        Ok(()) => UnbanOutcome::Lifted,
        Err(Some(UNKNOWN_BAN)) => UnbanOutcome::AlreadyLifted,
        Err(_) => UnbanOutcome::Failed,
    }
}

async fn purge_expired_data(app: &App) {
    let actions = match app
        .db
        .purge_old_actions(app.config.retention.actions_days)
        .await
    {
        Ok(purged) => purged,
        Err(error) => {
            error!("could not purge old moderation actions: {error:#}");
            0
        }
    };
    let appeals = match app
        .db
        .redact_old_appeals(app.config.retention.appeal_text_days)
        .await
    {
        Ok(redacted) => redacted,
        Err(error) => {
            error!("could not redact old appeals: {error:#}");
            0
        }
    };
    if actions > 0 || appeals > 0 {
        info!(
            "retention purge removed {actions} moderation actions and redacted {appeals} appeals"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lifted_ban_is_recorded_as_lifted() {
        assert_eq!(unban_outcome(Ok(())), UnbanOutcome::Lifted);
    }

    #[test]
    fn a_ban_discord_no_longer_has_is_recorded_as_already_lifted() {
        assert_eq!(
            unban_outcome(Err(Some(UNKNOWN_BAN))),
            UnbanOutcome::AlreadyLifted
        );
    }

    #[test]
    fn rules_are_written_only_when_they_differ_from_what_is_stored() {
        let guild = GuildId::new(1);
        let stored = GuildRules {
            guild_id: guild,
            rules_channel_id: Some(ChannelId::new(2)),
            rules_text: Some("be kind".into()),
        };
        assert!(!rules_changed(Some(&stored), &stored.clone()));
        let edited = GuildRules {
            rules_text: Some("be kinder".into()),
            ..stored.clone()
        };
        assert!(rules_changed(Some(&stored), &edited));
        let moved = GuildRules {
            rules_channel_id: Some(ChannelId::new(3)),
            ..stored.clone()
        };
        assert!(rules_changed(Some(&stored), &moved));
    }

    #[test]
    fn nothing_is_stored_for_a_server_with_no_rules() {
        let guild = GuildId::new(1);
        let none = GuildRules {
            guild_id: guild,
            rules_channel_id: None,
            rules_text: None,
        };
        assert!(!rules_changed(None, &none));
        assert!(rules_changed(
            None,
            &GuildRules {
                rules_text: Some("be kind".into()),
                ..none.clone()
            }
        ));
    }

    #[test]
    fn guidelines_are_written_only_when_the_topic_differs() {
        let guild = GuildId::new(1);
        let channel = ChannelId::new(5);
        let stored = ChannelGuidelines {
            guild_id: guild,
            channel_id: channel,
            text: Some("memes only".into()),
        };
        assert!(!guidelines_changed(Some(&stored), &stored.clone()));
        assert!(guidelines_changed(
            Some(&stored),
            &ChannelGuidelines {
                text: None,
                ..stored.clone()
            }
        ));
        let unset = ChannelGuidelines {
            text: None,
            ..stored.clone()
        };
        assert!(!guidelines_changed(None, &unset));
        assert!(guidelines_changed(None, &stored));
    }

    #[test]
    fn the_guidelines_sync_never_starts_on_the_same_instant_as_the_rules_sync() {
        let rules = Duration::from_secs(60);
        let guidelines = Duration::from_secs(300);
        let offset = guidelines_start_delay(rules);
        let rules_runs: Vec<Duration> = (0..100).map(|n| rules * n).collect();
        let guidelines_runs: Vec<Duration> = (0..20).map(|n| offset + guidelines * n).collect();
        for run in &guidelines_runs {
            assert!(!rules_runs.contains(run), "both run at {run:?}");
        }
    }

    #[test]
    fn any_other_refusal_is_retried_later() {
        assert_eq!(unban_outcome(Err(Some(50_013))), UnbanOutcome::Failed);
        assert_eq!(unban_outcome(Err(None)), UnbanOutcome::Failed);
    }
}
