//! The connection to Discord: the poise framework that receives gateway events, the slash command
//! registration, and the shutdown that follows the connection ending.

use std::future::IntoFuture as _;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use poise::{
    BoxFuture, CreateReply, Framework, FrameworkContext, FrameworkError, FrameworkOptions,
    PrefixFrameworkOptions, builtins,
};
use serenity::client::{ClientBuilder, Context, FullEvent};
use serenity::gateway::{ActivityData, ConnectionStage, ShardManager};
use serenity::http::Http;
use serenity::model::gateway::GatewayIntents;
use serenity::prelude::TypeMapKey;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, interval, sleep, timeout};
use tracing::{debug, error, info, warn};

use super::events;
use crate::app::App;
use crate::commands;
use crate::moderation::timed;
use crate::tasks;

const ACTIVITY: &str = "your server while you sleep";
const TEARDOWN_WAIT: Duration = Duration::from_secs(10);
const COMMAND_FAILED: &str = "Something went wrong while running that command.";
/// How long the connection may take to close once shutdown has been requested.
const CONNECTION_CLOSE_WAIT: Duration = Duration::from_secs(5);
/// How long no shard may stay disconnected before the bot gives up, so that the service restarts it.
const DEAD_CONNECTION_LIMIT: Duration = Duration::from_secs(5 * 60);
const CONNECTION_CHECK_PERIOD: Duration = Duration::from_secs(5);
/// The background jobs start this long after the bot became ready, even if the server cache is not complete.
const TASKS_START_DELAY: Duration = Duration::from_secs(60);
const REGISTRATION_RETRY_FIRST: Duration = Duration::from_secs(5);
const REGISTRATION_RETRY_LAST: Duration = Duration::from_secs(5 * 60);

pub type Error = anyhow::Error;

/// What the framework hands to every command and event handler.
pub struct Data {
    pub app: Arc<App>,
    /// Set by whichever comes first: the cache-ready event or the start delay. Discord can send the
    /// cache-ready event again after a reconnect, and the background jobs must not start twice.
    tasks_started: Arc<AtomicBool>,
}

/// Where a failure of the framework's setup is sent, so that `run` can return it.
struct FatalErrors;

impl TypeMapKey for FatalErrors {
    type Value = mpsc::UnboundedSender<anyhow::Error>;
}

/// Connects to Discord and serves its events until shutdown is requested. `ready` is told once the
/// slash commands are registered. Whatever happens, the queues are dropped, background work gets a
/// short time to finish, and the database is closed.
pub async fn run(app: Arc<App>, http: Http, ready: Option<oneshot::Sender<()>>) -> Result<()> {
    // Run on its own task, so that a panic in it still reaches the teardown below.
    let serving = tokio::spawn({
        let app = Arc::clone(&app);
        async move { serve(&app, http, ready).await }
    });
    let outcome = match serving.await {
        Ok(outcome) => outcome,
        Err(error) => Err(anyhow!("the Discord connection task stopped: {error}")),
    };
    teardown(&app).await;
    outcome
}

async fn serve(app: &Arc<App>, http: Http, ready: Option<oneshot::Sender<()>>) -> Result<()> {
    let intents = GatewayIntents::all().difference(GatewayIntents::GUILD_PRESENCES);
    let (fatal_tx, mut fatal_rx) = mpsc::unbounded_channel();
    let setup_app = Arc::clone(app);
    let framework = Framework::builder()
        .setup(move |ctx, _ready, framework| {
            Box::pin(setup(Arc::clone(&setup_app), ready, ctx, framework))
        })
        .options(FrameworkOptions {
            commands: commands::all(),
            event_handler: on_event,
            on_error,
            // Commands are slash commands only, so no message is ever read as a prefix command.
            prefix_options: PrefixFrameworkOptions {
                mention_as_prefix: false,
                ..Default::default()
            },
            // Poise runs commands before the event handler sees their interaction, so the test run is
            // refused here as well as there.
            command_check: Some(not_in_test_run),
            // Nothing checks owner-only access, so the application lookup is not needed.
            initialize_owners: false,
            ..Default::default()
        })
        .build();

    let builder = ClientBuilder::new_with_http(http, intents)
        .activity(ActivityData::watching(ACTIVITY))
        .framework(framework)
        .type_map_insert::<FatalErrors>(fatal_tx);
    let mut client = tokio::select! {
        built = builder.into_future() => built.context("could not create the Discord client")?,
        () = app.shutdown.cancelled() => return Ok(()),
    };
    let shards = Arc::clone(&client.shard_manager);
    let mut connection = pin!(client.start());
    tokio::select! {
        result = &mut connection => match result {
            Ok(()) if app.shutdown.is_cancelled() => Ok(()),
            Ok(()) => Err(anyhow!("the Discord connection ended")),
            Err(error) => Err(error).context("the Discord connection failed"),
        },
        Some(fatal) = fatal_rx.recv() => Err(fatal),
        () = wait_for_dead_connection(&shards) => Err(anyhow!(
            "no shard has been connected for {DEAD_CONNECTION_LIMIT:?}"
        )),
        () = app.shutdown.cancelled() => {
            let closing = async {
                shards.shutdown_all().await;
                (&mut connection).await
            };
            match timeout(CONNECTION_CLOSE_WAIT, closing).await {
                Ok(Ok(())) => debug!("the Discord connection closed"),
                Ok(Err(error)) => warn!("the Discord connection closed with an error: {error}"),
                Err(_) => warn!(
                    "the Discord connection did not close within {CONNECTION_CLOSE_WAIT:?}, so it is dropped"
                ),
            }
            Ok(())
        }
    }
}

async fn setup(
    app: Arc<App>,
    ready: Option<oneshot::Sender<()>>,
    ctx: &Context,
    framework: &Framework<Data, Error>,
) -> Result<Data> {
    let tasks_started = Arc::new(AtomicBool::new(false));
    if !app.run_test {
        start_tasks_later(&app, ctx.clone(), Arc::clone(&tasks_started));
    }

    // Registering an empty list would delete the commands the bot already has.
    let commands = builtins::create_application_commands(&framework.options().commands);
    if commands.is_empty() {
        signal_ready(ready);
    } else {
        app.runs.spawn(register_commands(
            Arc::clone(&app),
            Arc::clone(&ctx.http),
            commands,
            ready,
        ));
    }
    // A failed registration does not fail setup, because a setup failure would leave every later
    // event waiting for data that never arrives.
    Ok(Data { app, tasks_started })
}

/// Registers the slash commands until Discord accepts them or shutdown is requested. A failed attempt
/// is logged and retried with a growing delay, and `ready` is told only after a success.
async fn register_commands(
    app: Arc<App>,
    http: Arc<Http>,
    commands: Vec<serenity::builder::CreateCommand>,
    ready: Option<oneshot::Sender<()>>,
) {
    let limit = app.config.moderation.discord_request_timeout;
    let mut delay = REGISTRATION_RETRY_FIRST;
    let mut attempt: u32 = 1;
    loop {
        let attempted = timed(
            limit,
            serenity::model::application::Command::set_global_commands(
                Arc::clone(&http),
                commands.clone(),
            ),
        )
        .await;
        match attempted {
            Ok(_) => {
                info!("slash commands registered");
                signal_ready(ready);
                return;
            }
            Err(error) => {
                warn!(
                    "could not register the slash commands (attempt {attempt}), trying again in {delay:?}: {error}"
                );
            }
        }
        tokio::select! {
            () = app.shutdown.cancelled() => {
                warn!("shutdown came before the slash commands were registered");
                return;
            }
            () = sleep(delay) => {}
        }
        delay = next_delay(delay);
        attempt = attempt.saturating_add(1);
    }
}

/// The wait before the next registration attempt: doubled, up to the longest wait.
fn next_delay(delay: Duration) -> Duration {
    delay.saturating_mul(2).min(REGISTRATION_RETRY_LAST)
}

fn signal_ready(ready: Option<oneshot::Sender<()>>) {
    if let Some(ready) = ready
        && ready.send(()).is_err()
    {
        debug!("nothing is waiting for the bot to become ready");
    }
}

/// Starts the background jobs unless they have started already or shutdown has been requested.
/// Returns whether this call started them.
fn start_tasks_once(app: &Arc<App>, started: &AtomicBool, ctx: &Context) -> bool {
    if app.shutdown.is_cancelled() || !claim_start(started) {
        return false;
    }
    tasks::start(app, ctx);
    true
}

/// Marks the background jobs as started. Returns true only for the first call.
fn claim_start(started: &AtomicBool) -> bool {
    !started.swap(true, Ordering::SeqCst)
}

/// Starts the background jobs `TASKS_START_DELAY` after the bot became ready, so that one server that
/// stays unavailable cannot keep them from starting.
fn start_tasks_later(app: &Arc<App>, ctx: Context, started: Arc<AtomicBool>) {
    let app_ref = Arc::clone(app);
    app.runs.spawn(async move {
        tokio::select! {
            () = app_ref.shutdown.cancelled() => {}
            () = sleep(TASKS_START_DELAY) => {
                if start_tasks_once(&app_ref, &started, &ctx) {
                    info!("the server cache is not complete after {TASKS_START_DELAY:?}, so the background jobs start without it");
                }
            }
        }
    });
}

/// Resolves once no shard has been connected for `DEAD_CONNECTION_LIMIT`.
async fn wait_for_dead_connection(shards: &ShardManager) {
    let mut watch = ConnectionWatch::default();
    let mut ticker = interval(CONNECTION_CHECK_PERIOD);
    loop {
        ticker.tick().await;
        let connected = shards
            .runners
            .lock()
            .await
            .values()
            .any(|runner| matches!(runner.stage, ConnectionStage::Connected));
        if watch.observe(Instant::now(), connected) {
            return;
        }
    }
}

/// Remembers since when no shard has been connected. Kept apart from the loop so the limit can be
/// tested without a gateway.
#[derive(Default)]
struct ConnectionWatch {
    down_since: Option<Instant>,
}

impl ConnectionWatch {
    /// Records one observation and returns whether the connection has been down for too long.
    fn observe(&mut self, now: Instant, connected: bool) -> bool {
        if connected {
            self.down_since = None;
            return false;
        }
        let since = *self.down_since.get_or_insert(now);
        now.duration_since(since) >= DEAD_CONNECTION_LIMIT
    }
}

fn on_event<'a>(
    framework: FrameworkContext<'a, Data, Error>,
    event: &'a FullEvent,
) -> BoxFuture<'a, Result<(), Error>> {
    Box::pin(async move {
        let data = framework.user_data;
        // `--runtest` only registers the commands, so nothing that arrives afterwards is handled.
        if data.app.run_test {
            return Ok(());
        }
        match event {
            FullEvent::CacheReady { .. } => {
                start_tasks_once(&data.app, &data.tasks_started, framework.serenity_context);
            }
            FullEvent::InteractionCreate { interaction } => {
                commands::interaction(&data.app, framework.serenity_context, interaction).await;
            }
            _ => events::handle(&data.app, framework.serenity_context, event).await,
        }
        Ok(())
    })
}

/// Refuses every slash command during `--runtest`, which only registers the commands. A refused
/// command is not answered, so it makes no Discord call at all.
fn not_in_test_run(ctx: poise::Context<'_, Data, Error>) -> BoxFuture<'_, Result<bool, Error>> {
    Box::pin(async move { Ok(!ctx.data().app.run_test) })
}

fn on_error(error: FrameworkError<'_, Data, Error>) -> BoxFuture<'_, ()> {
    Box::pin(async move {
        match error {
            FrameworkError::Setup { error, ctx, .. } => {
                error!("the bot could not finish starting: {error:#}");
                let fatal = ctx.data.read().await.get::<FatalErrors>().cloned();
                match fatal {
                    Some(fatal) => {
                        // Received by `serve`, which returns this error and so ends the process.
                        let _ = fatal.send(error);
                    }
                    None => ctx.shard.shutdown_clean(),
                }
            }
            FrameworkError::Command { ctx, error, .. } => {
                error!(command = %ctx.command().name, "the command failed: {error:#}");
                let reply = CreateReply::default()
                    .content(COMMAND_FAILED)
                    .ephemeral(true);
                if let Err(reply_error) = ctx.send(reply).await {
                    warn!("could not tell the user that the command failed: {reply_error}");
                }
            }
            other => {
                if let Err(report_error) = builtins::on_error(other).await {
                    error!("could not report a framework error: {report_error}");
                }
            }
        }
    })
}

async fn teardown(app: &App) {
    app.shutdown.cancel();
    app.queues.clear();
    app.runs.close();
    if tokio::time::timeout(TEARDOWN_WAIT, app.runs.wait())
        .await
        .is_err()
    {
        warn!("background work did not finish within {TEARDOWN_WAIT:?}");
    }
    app.db.close().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_retries_back_off_up_to_a_limit() {
        let mut delay = REGISTRATION_RETRY_FIRST;
        let mut waits = Vec::new();
        for _ in 0..8 {
            waits.push(delay.as_secs());
            delay = next_delay(delay);
        }
        assert_eq!(waits, [5, 10, 20, 40, 80, 160, 300, 300]);
    }

    #[test]
    fn connection_is_dead_only_after_the_full_limit_without_a_shard() {
        let start = Instant::now();
        let mut watch = ConnectionWatch::default();
        assert!(!watch.observe(start, false));
        assert!(!watch.observe(
            start + DEAD_CONNECTION_LIMIT - Duration::from_secs(1),
            false
        ));
        assert!(watch.observe(start + DEAD_CONNECTION_LIMIT, false));
    }

    #[test]
    fn a_connected_shard_resets_the_dead_connection_clock() {
        let start = Instant::now();
        let mut watch = ConnectionWatch::default();
        assert!(!watch.observe(start, false));
        assert!(!watch.observe(start + Duration::from_secs(200), true));
        assert!(!watch.observe(start + Duration::from_secs(250), false));
        assert!(!watch.observe(start + Duration::from_secs(400), false));
        assert!(watch.observe(
            start + Duration::from_secs(250) + DEAD_CONNECTION_LIMIT,
            false
        ));
    }

    #[test]
    fn background_jobs_are_claimed_exactly_once() {
        let started = AtomicBool::new(false);
        assert!(claim_start(&started));
        assert!(!claim_start(&started));
        assert!(!claim_start(&started));
    }
}
