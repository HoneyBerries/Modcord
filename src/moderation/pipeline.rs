//! The moderation run of each server.
//!
//! A server with queued messages has one worker. The worker waits out the queue window, takes what is
//! queued, asks the model about it and carries out what the model decides. Servers never wait for each
//! other: a slow answer from the model holds up only its own server.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use anyhow::Result;
use futures::FutureExt;
use futures::stream::{self, StreamExt};
use serenity::client::Context;
use serenity::model::id::{GuildId, UserId};
use tokio::time::sleep;
use tracing::{debug, error, info, warn};

use super::collect::build_batch;
use super::execute::execute;
use super::queue::Ticket;
use crate::ai::{self, ChatMessage};
use crate::app::App;
use crate::database::Gone;
use crate::model::{Action, GuildPreferences};

/// How many of one run's actions are carried out at the same time. Discord rate limits writes, so more
/// at once only queues them up, and a queued write is slower to finish than one that waits its turn.
const ACTIONS_AT_ONCE: usize = 5;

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
        let taken = guarded(guild, batch.len(), run(&app, &ctx, guild, &batch)).await;
        let done: &[ChatMessage] = if taken { &batch } else { &[] };
        if !app.queues.finish(guild, ticket, done) {
            return;
        }
    }
}

/// Waits for one run of a server's queue. A panic in the run is logged and counts as a run that took its
/// batch, so the server's queue is released and its next window still runs. Left uncaught, the queue would
/// stay claimed by a worker that no longer exists, and the server would never be moderated again.
async fn guarded(guild: GuildId, messages: usize, run: impl Future<Output = bool>) -> bool {
    match AssertUnwindSafe(run).catch_unwind().await {
        Ok(taken) => taken,
        Err(_) => {
            error!(guild = %guild, messages, "moderation panicked, so this batch is dropped");
            true
        }
    }
}

/// Runs `each` on every item, with at most `ACTIONS_AT_ONCE` of them in progress at a time.
async fn at_a_time<T, F, Fut>(items: Vec<T>, each: F)
where
    F: FnMut(T) -> Fut,
    Fut: Future<Output = ()>,
{
    stream::iter(items)
        .for_each_concurrent(ACTIONS_AT_ONCE, each)
        .await;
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

    // Shutdown abandons the model call. The batch is dropped, as the queues are at shutdown anyway.
    let decided = tokio::select! {
        () = app.shutdown.cancelled() => None,
        decided = decide(app, ctx, guild, &preferences, batch) => Some(decided),
    };
    let actions = match decided {
        None => {
            info!(guild = %guild, messages = batch.len(), "shutdown came during moderation, so this batch is dropped");
            return true;
        }
        Some(Ok(actions)) => actions,
        Some(Err(error)) => {
            error!(guild = %guild, messages = batch.len(), "moderation failed, so this batch is dropped: {error:#}");
            return true;
        }
    };
    info!(guild = %guild, messages = batch.len(), actions = actions.len(), "moderation run finished");
    at_a_time(actions, |action| async move {
        carry_out(app, ctx, &action).await;
    })
    .await;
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
    let rules = app.database.guild_rules(guild).await?;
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
    match app.database.record_action(action).await {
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

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::ai::fixtures::message;
    use crate::moderation::queue::Queues;

    const GUILD: GuildId = GuildId::new(1);

    #[tokio::test]
    async fn a_panicking_run_frees_its_server_for_the_next_window() {
        let queues = Queues::new(10);
        let ticket = queues.push(GUILD, message(1, 30, 10)).unwrap();
        let batch = queues.begin(GUILD, ticket).unwrap();

        let taken = guarded(GUILD, batch.len(), async { panic!("a bug in the run") }).await;
        assert!(taken);
        assert!(!queues.finish(GUILD, ticket, &batch));
        assert!(queues.push(GUILD, message(2, 30, 10)).is_some());
    }

    #[tokio::test]
    async fn a_run_that_finishes_reports_what_it_returned() {
        assert!(guarded(GUILD, 1, async { true }).await);
        assert!(!guarded(GUILD, 1, async { false }).await);
    }

    #[tokio::test]
    async fn no_more_than_five_actions_are_carried_out_at_once() {
        let items: Vec<u32> = (0..20).collect();
        let count = items.len();
        let in_progress = AtomicUsize::new(0);
        let most = AtomicUsize::new(0);
        let finished = Mutex::new(Vec::new());
        at_a_time(items, |item| {
            let (in_progress, most, finished) = (&in_progress, &most, &finished);
            async move {
                let now = in_progress.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(5)).await;
                in_progress.fetch_sub(1, Ordering::SeqCst);
                finished.lock().unwrap().push(item);
            }
        })
        .await;

        assert_eq!(most.load(Ordering::SeqCst), ACTIONS_AT_ONCE);
        assert_eq!(finished.lock().unwrap().len(), count);
    }
}
