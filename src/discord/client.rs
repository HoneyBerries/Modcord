//! The connection to Discord: the poise framework that receives gateway events, and the shutdown that
//! follows the connection ending.

use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result};
use poise::{
    BoxFuture, CreateReply, Framework, FrameworkContext, FrameworkError, FrameworkOptions, builtins,
};
use serenity::client::{ClientBuilder, Context, FullEvent};
use serenity::gateway::ActivityData;
use serenity::http::Http;
use serenity::model::gateway::GatewayIntents;
use tokio::sync::oneshot;
use tracing::{debug, error, info, warn};

use super::events;
use crate::app::App;
use crate::commands;
use crate::moderation::timed;
use crate::tasks;

const ACTIVITY: &str = "your server while you sleep";
const TEARDOWN_WAIT: Duration = Duration::from_secs(10);
const COMMAND_FAILED: &str = "Something went wrong while running that command.";

pub type Error = anyhow::Error;

/// What the framework hands to every command and event handler.
pub struct Data {
    pub app: Arc<App>,
    /// Set by the first cache-ready event. Discord can send that event again after a reconnect, and the
    /// background jobs must not start twice.
    tasks_started: AtomicBool,
}

/// Connects to Discord and serves its events until shutdown is requested. `ready` is told once the
/// slash commands are registered. Whatever happens, the queues are dropped, background work gets a
/// short time to finish, and the database is closed.
pub async fn run(app: Arc<App>, http: Http, ready: Option<oneshot::Sender<()>>) -> Result<()> {
    let outcome = serve(&app, http, ready).await;
    teardown(&app).await;
    outcome
}

async fn serve(app: &Arc<App>, http: Http, ready: Option<oneshot::Sender<()>>) -> Result<()> {
    let intents = GatewayIntents::all().difference(GatewayIntents::GUILD_PRESENCES);
    let setup_app = Arc::clone(app);
    let framework = Framework::builder()
        .setup(move |ctx, _ready, framework| {
            Box::pin(setup(Arc::clone(&setup_app), ready, ctx, framework))
        })
        .options(FrameworkOptions {
            commands: commands::all(),
            event_handler: on_event,
            on_error,
            // Nothing checks owner-only access, so the application lookup is not needed.
            initialize_owners: false,
            ..Default::default()
        })
        .build();

    let mut client = ClientBuilder::new_with_http(http, intents)
        .activity(ActivityData::watching(ACTIVITY))
        .framework(framework)
        .await
        .context("could not create the Discord client")?;
    let shards = Arc::clone(&client.shard_manager);
    let mut connection = pin!(client.start());
    let outcome = tokio::select! {
        result = &mut connection => result,
        () = app.shutdown.cancelled() => {
            shards.shutdown_all().await;
            connection.await
        }
    };
    outcome.context("the Discord connection failed")
}

async fn setup(
    app: Arc<App>,
    ready: Option<oneshot::Sender<()>>,
    ctx: &Context,
    framework: &Framework<Data, Error>,
) -> Result<Data> {
    let limit = app.config.moderation.discord_request_timeout;
    let commands = &framework.options().commands;
    // Registering an empty list would delete the commands the bot already has.
    if !commands.is_empty() {
        timed(limit, builtins::register_globally(&ctx.http, commands))
            .await
            .context("could not register the slash commands")?;
        info!("slash commands registered");
    }
    if let Some(ready) = ready
        && ready.send(()).is_err()
    {
        debug!("nothing is waiting for the bot to become ready");
    }
    Ok(Data {
        app,
        tasks_started: AtomicBool::new(false),
    })
}

fn on_event<'a>(
    framework: FrameworkContext<'a, Data, Error>,
    event: &'a FullEvent,
) -> BoxFuture<'a, Result<(), Error>> {
    Box::pin(async move {
        let data = framework.user_data;
        match event {
            FullEvent::CacheReady { .. } => {
                if !data.tasks_started.swap(true, Ordering::SeqCst) {
                    tasks::start(&data.app, framework.serenity_context);
                }
            }
            FullEvent::InteractionCreate { interaction } => {
                commands::interaction(&data.app, framework.serenity_context, interaction).await;
            }
            _ => events::handle(&data.app, framework.serenity_context, event).await,
        }
        Ok(())
    })
}

fn on_error(error: FrameworkError<'_, Data, Error>) -> BoxFuture<'_, ()> {
    Box::pin(async move {
        match error {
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
