use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use modcord::ai::Llm;
use modcord::app::App;
use modcord::config::{self, Config, Env, Secrets};
use modcord::db::Db;
use modcord::discord::client;
use modcord::logging;
use serenity::http::HttpBuilder;
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use tracing::info;

/// How long the bot may take to connect and register its commands in `--runtest` mode.
const READY_TIMEOUT: Duration = Duration::from_secs(60);
/// How long `--runtest` keeps the bot running once it is ready, before shutting it down.
const RUNTEST_HOLD: Duration = Duration::from_secs(5);

#[tokio::main]
async fn main() -> Result<()> {
    let base = Path::new(".");
    let env = Env::load(base)?;
    let _log_file = logging::init(base, &env)?;
    let run_test = std::env::args()
        .nth(1)
        .is_some_and(|argument| argument.eq_ignore_ascii_case("--runtest"));

    // Logged here as well as returned, so that startup failures reach the log file.
    start(base, &env, run_test)
        .await
        .inspect_err(|error| tracing::error!("Startup failed: {error:#}"))
}

async fn start(base: &Path, env: &Env, run_test: bool) -> Result<()> {
    config::create_missing_files(base)?;
    let config = Config::load(base, env)?;
    let secrets = Secrets::from_env(env)?;
    info!(
        "Using model {} at {}",
        config.ai.model_name, config.ai.base_url
    );

    let llm = Llm::new(&config.ai, &secrets.openai_api_key)?;
    let db = Db::connect(&config.database, &secrets.db_password).await?;
    info!("Database ready");
    let app = Arc::new(App::new(config, db, llm));
    let http = HttpBuilder::new(&secrets.discord_token).build();

    tokio::spawn(stop_on_signal(app.shutdown.clone()));

    let (ready_tx, ready_rx) = oneshot::channel();
    let bot = tokio::spawn(client::run(Arc::clone(&app), http, Some(ready_tx)));

    if !run_test {
        return bot.await.context("the bot task panicked")?;
    }
    let ready = wait_until_ready(ready_rx).await;
    if ready.is_ok() {
        info!("Ready; shutting down in {RUNTEST_HOLD:?}");
        sleep(RUNTEST_HOLD).await;
    }
    app.shutdown.cancel();
    let stopped = bot.await.context("the bot task panicked")?;
    stopped.and(ready)
}

async fn wait_until_ready(ready: oneshot::Receiver<()>) -> Result<()> {
    match timeout(READY_TIMEOUT, ready).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => bail!("the bot stopped before it became ready"),
        Err(_) => bail!("the bot did not become ready within {READY_TIMEOUT:?}"),
    }
}

/// Cancels `shutdown` on Ctrl+C, or when the system asks the bot to stop.
async fn stop_on_signal(shutdown: CancellationToken) {
    tokio::select! {
        result = tokio::signal::ctrl_c() => match result {
            Ok(()) => info!("Received Ctrl+C, initiating shutdown"),
            Err(error) => {
                tracing::error!("could not listen for Ctrl+C, so it cannot stop the bot: {error}");
                return;
            }
        },
        () = asked_to_stop() => info!("Asked to stop, initiating shutdown"),
    }
    shutdown.cancel();
}

/// Resolves on SIGTERM, which is how Linux and macOS ask a program to stop.
#[cfg(unix)]
async fn asked_to_stop() {
    use tokio::signal::unix::{SignalKind, signal};
    match signal(SignalKind::terminate()) {
        Ok(mut terminate) => {
            terminate.recv().await;
        }
        Err(error) => {
            tracing::error!("could not listen for SIGTERM, so it cannot stop the bot: {error}");
            std::future::pending::<()>().await;
        }
    }
}

/// Resolves when the console window is closed. Windows has no SIGTERM.
#[cfg(windows)]
async fn asked_to_stop() {
    use tokio::signal::windows::ctrl_close;
    match ctrl_close() {
        Ok(mut close) => {
            close.recv().await;
        }
        Err(error) => {
            tracing::error!("could not listen for the window closing: {error}");
            std::future::pending::<()>().await;
        }
    }
}
