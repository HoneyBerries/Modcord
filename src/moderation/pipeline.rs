//! The moderation run of each server.
//!
//! A server with queued messages has one worker. The worker waits out the queue window, takes what is
//! queued, asks the model about it and carries out what the model decides. Servers never wait for each
//! other: a slow answer from the model holds up only its own server.

use std::sync::Arc;

use anyhow::Result;
use futures::future::join_all;
use serenity::client::Context;
use serenity::model::id::{GuildId, UserId};
use tokio::time::sleep;
use tracing::{debug, error, info, warn};

use super::collect::build_batch;
use super::execute::execute;
use super::queue::Ticket;
use crate::ai::{self, ChatMessage};
use crate::app::App;
use crate::db::Gone;
use crate::model::{Action, GuildPreferences};

/// Queues `message` for the server's next run. A server with no worker gets one.
pub fn enqueue(app: &Arc<App>, ctx: &Context, guild: GuildId, message: ChatMessage) {
    if app.shutdown.is_cancelled() {
        return;
    }
    if let Some(ticket) = app.queues.push(guild, message) {
        app.runs
            .spawn(work(Arc::clone(app), ctx.clone(), guild, ticket));
    }
}

/// The worker of one server. It runs for as long as messages keep arriving, and ends when the server's
/// queue is empty or the bot shuts down.
async fn work(app: Arc<App>, ctx: Context, guild: GuildId, ticket: Ticket) {
    let window = app.config.moderation.queue_duration;
    loop {
        tokio::select! {
            () = app.shutdown.cancelled() => return,
            () = sleep(window) => {}
        }
        let Some(batch) = app.queues.begin(guild, ticket) else {
            return;
        };
        let taken = run(&app, &ctx, guild, &batch).await;
        let done: &[ChatMessage] = if taken { &batch } else { &[] };
        if !app.queues.finish(guild, ticket, done) {
            return;
        }
    }
}

/// Runs the model over `batch`. Returns whether the batch was taken, which is `false` when its messages
/// must stay queued for a later window.
async fn run(app: &App, ctx: &Context, guild: GuildId, batch: &[ChatMessage]) -> bool {
    let preferences = match app.preferences(guild).await {
        Ok(preferences) => preferences,
        Err(error) => {
            warn!(guild = %guild, "could not read the server's settings, so its messages stay queued: {error:#}");
            return false;
        }
    };
    if !preferences.ai_enabled {
        debug!(guild = %guild, "AI moderation is off, so its messages stay queued");
        return false;
    }

    let actions = match decide(app, ctx, guild, &preferences, batch).await {
        Ok(actions) => actions,
        Err(error) => {
            error!(guild = %guild, messages = batch.len(), "moderation failed, so this batch is dropped: {error:#}");
            return true;
        }
    };
    info!(guild = %guild, messages = batch.len(), actions = actions.len(), "moderation run finished");
    join_all(actions.iter().map(|action| carry_out(app, ctx, action))).await;
    true
}

async fn decide(
    app: &App,
    ctx: &Context,
    guild: GuildId,
    preferences: &GuildPreferences,
    batch: &[ChatMessage],
) -> Result<Vec<Action>> {
    let moderation = build_batch(app, ctx, guild, batch).await?;
    let rules = app.db.guild_rules(guild).await?;
    let server_rules = ai::prompt::text_or(
        rules.as_ref().and_then(|rules| rules.rules_text.as_deref()),
        &app.config.generic_server_rules,
    );
    let instructions =
        ai::prompt::system_prompt(&app.config.system_prompt, server_rules, preferences);
    ai::decide(
        &app.llm,
        &instructions,
        &moderation,
        preferences,
        bot_id(ctx),
    )
    .await
}

/// The action is recorded before anything is done, so that a temporary ban is never applied without a
/// record that will lift it. An action that cannot be recorded is not carried out.
async fn carry_out(app: &App, ctx: &Context, action: &Action) {
    match app.db.record_action(action).await {
        Ok(()) => {
            execute(app, ctx, action).await;
        }
        Err(error) if error.is::<Gone>() => {
            info!(action = %action.id, guild = %action.guild_id, "the server is no longer stored, so the action is not carried out");
        }
        Err(error) => {
            error!(action = %action.id, guild = %action.guild_id, "could not record the action, so it is not carried out: {error:#}");
        }
    }
}

fn bot_id(ctx: &Context) -> UserId {
    ctx.cache.current_user().id
}
