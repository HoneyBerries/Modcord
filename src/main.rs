use std::path::Path;

use anyhow::Result;
use modcord::config::{self, Config, Env, Secrets};
use modcord::db::Db;
use modcord::logging;

#[tokio::main]
async fn main() -> Result<()> {
    let base = Path::new(".");
    let env = Env::load(base)?;
    let _log_file = logging::init(base, &env)?;

    // Logged here as well as returned, so that startup failures reach the log file.
    start(base, &env)
        .await
        .inspect_err(|error| tracing::error!("Startup failed: {error:#}"))
}

async fn start(base: &Path, env: &Env) -> Result<()> {
    config::create_missing_files(base)?;
    let config = Config::load(base, env)?;
    let secrets = Secrets::from_env(env)?;
    tracing::info!(
        "Using model {} at {}",
        config.ai.model_name,
        config.ai.base_url
    );

    let db = Db::connect(&config.database, &secrets.db_password).await?;
    tracing::info!("Database ready");

    db.close().await;
    Ok(())
}
