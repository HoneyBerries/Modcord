use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use modcord::ai::Llm;
use modcord::app::App;
use modcord::config::{self, Config, Env, Secrets};
use modcord::database::Database;
use modcord::discord::client;
use modcord::logging;
use serenity::http::HttpBuilder;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

/// How long the bot may take to connect and register its commands in `--runtest` mode.
const READY_TIMEOUT: Duration = Duration::from_secs(60);
/// How long `--runtest` keeps the bot running once it is ready, before shutting it down.
const RUNTEST_HOLD: Duration = Duration::from_secs(5);
/// Exists while the bot is ready, relative to the working directory. A deploy script waits for it.
const READY_FILE: &str = "logs/ready";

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
    clear_ready_file(base);
    let config = Config::load(base, env)?;
    let secrets = Secrets::from_env(env)?;
    info!(
        "Using model {} at {}",
        config.ai.model_name, config.ai.base_url
    );

    let llm = Llm::new(&config.ai, &secrets.openai_api_key)?;
    let database = Database::connect(&config.database, &secrets.database_password).await?;
    info!("Database ready");
    let app = Arc::new(App::new(config, database, llm, run_test));
    let http = HttpBuilder::new(&secrets.discord_token).build();

    tokio::spawn(stop_on_signal(app.shutdown.clone()));

    let (ready_tx, ready_rx) = oneshot::channel();
    let (runtest_tx, runtest_rx) = oneshot::channel();
    let announcing = tokio::spawn(announce_ready(base.to_path_buf(), ready_rx, runtest_tx));
    let bot = tokio::spawn(client::run(Arc::clone(&app), http, ready_tx));

    let outcome = if run_test {
        run_for_test(&app, runtest_rx, bot).await
    } else {
        bot.await
            .unwrap_or_else(|error| Err(anyhow!("the bot task panicked: {error}")))
    };
    let _ = announcing.await;
    clear_ready_file(base);
    outcome
}

/// `--runtest`: waits until the bot is ready, keeps it up for a few seconds, then stops it.
async fn run_for_test(
    app: &App,
    ready: oneshot::Receiver<()>,
    bot: JoinHandle<Result<()>>,
) -> Result<()> {
    let ready = wait_until_ready(ready).await;
    if ready.is_ok() {
        info!("Ready; shutting down in {RUNTEST_HOLD:?}");
        sleep(RUNTEST_HOLD).await;
    }
    app.shutdown.cancel();
    let stopped = bot
        .await
        .unwrap_or_else(|error| Err(anyhow!("the bot task panicked: {error}")));
    stopped.and(ready)
}

/// Writes the ready file once the bot is ready, then tells `--runtest`. A file that cannot be written
/// is only a warning, as the bot works without it.
async fn announce_ready(base: PathBuf, ready: oneshot::Receiver<()>, runtest: oneshot::Sender<()>) {
    if ready.await.is_err() {
        return;
    }
    let path = base.join(READY_FILE);
    let written = fs::create_dir_all(base.join("logs")).and_then(|()| fs::write(&path, b""));
    if let Err(error) = written {
        warn!("could not write {}: {error}", path.display());
    }
    // Nothing waits for it outside `--runtest`, so a closed receiver is fine.
    let _ = runtest.send(());
}

/// Removes a ready file left behind by an earlier run, or by this run at shutdown.
fn clear_ready_file(base: &Path) {
    let path = base.join(READY_FILE);
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => warn!("could not remove {}: {error}", path.display()),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory for one test, so that tests do not share files.
    fn scratch_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("modcord-ready-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn the_ready_file_is_written_and_the_test_run_told_once_the_bot_is_ready() {
        let base = scratch_dir();
        let (ready_tx, ready_rx) = oneshot::channel();
        let (runtest_tx, runtest_rx) = oneshot::channel();
        let announcing = tokio::spawn(announce_ready(base.clone(), ready_rx, runtest_tx));

        assert!(!base.join(READY_FILE).exists(), "not ready yet");
        ready_tx.send(()).unwrap();
        announcing.await.unwrap();

        assert!(base.join(READY_FILE).is_file());
        runtest_rx.await.expect("the test run is told");
        fs::remove_dir_all(base).unwrap();
    }

    #[tokio::test]
    async fn a_bot_that_never_becomes_ready_leaves_no_ready_file() {
        let base = scratch_dir();
        let (ready_tx, ready_rx) = oneshot::channel::<()>();
        let (runtest_tx, runtest_rx) = oneshot::channel();
        let announcing = tokio::spawn(announce_ready(base.clone(), ready_rx, runtest_tx));

        drop(ready_tx);
        announcing.await.unwrap();

        assert!(!base.join(READY_FILE).exists());
        assert!(runtest_rx.await.is_err());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_stale_ready_file_is_removed_and_a_missing_one_is_fine() {
        let base = scratch_dir();
        fs::create_dir_all(base.join("logs")).unwrap();
        fs::write(base.join(READY_FILE), b"").unwrap();

        clear_ready_file(&base);
        assert!(!base.join(READY_FILE).exists());
        clear_ready_file(&base);
        fs::remove_dir_all(base).unwrap();
    }
}
