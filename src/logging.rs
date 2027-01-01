//! Logging to the console and to `logs/latest.log`, which is rotated daily into compressed files.

use std::io::{self, IsTerminal};
use std::path::Path;

use anyhow::{Context, Result};
use flexi_logger::writers::{FileLogWriter, FileLogWriterHandle};
use flexi_logger::{Age, Cleanup, Criterion, FileSpec, Naming};
use tracing::level_filters::LevelFilter;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::config::Env;

/// Roughly ten years of daily files.
const KEPT_LOG_FILES: usize = 3650;

/// Installs the global subscriber. File logging stops when the returned handle is dropped, so hold
/// it until the program exits.
pub fn init(base: &Path, env: &Env) -> Result<FileLogWriterHandle> {
    let filter = filter(env)?;
    let (writer, handle) = FileLogWriter::builder(
        FileSpec::default()
            .directory(base.join("logs"))
            .suppress_basename()
            .suffix("log"),
    )
    .rotate(
        Criterion::Age(Age::Day),
        Naming::TimestampsCustomFormat {
            current_infix: Some("latest"),
            format: "%Y-%m-%d",
        },
        Cleanup::KeepCompressedFiles(KEPT_LOG_FILES),
    )
    .append()
    .try_build_with_handle()
    .context("failed to open the log file")?;

    tracing_subscriber::registry()
        .with(filter)
        // The file layer comes first: span fields are formatted once, by the first layer, and
        // must not contain colour codes.
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(move || writer.clone()),
        )
        .with(tracing_subscriber::fmt::layer().with_ansi(io::stdout().is_terminal()))
        .try_init()
        .context("failed to initialise logging")?;
    Ok(handle)
}

/// `RUST_LOG` replaces everything; otherwise `LOG_LEVEL` sets the level of the bot's own messages.
fn filter(env: &Env) -> Result<EnvFilter> {
    if let Some(directives) = env.get("RUST_LOG") {
        return EnvFilter::builder()
            .parse(directives)
            .context("invalid RUST_LOG");
    }
    let level: LevelFilter = env
        .get("LOG_LEVEL")
        .map_or(Ok(LevelFilter::INFO), |level| level.trim().parse())
        .context("LOG_LEVEL must be one of ERROR, WARN, INFO, DEBUG or TRACE")?;
    // PostgreSQL reports "already exists, skipping" as a notice on every start. The OpenAI client
    // logs a reply it cannot parse in full, and the bot reports that itself with a short excerpt.
    EnvFilter::builder()
        .parse(format!(
            "info,sqlx::postgres::notice=warn,async_openai::error=off,modcord={level}"
        ))
        .context("invalid LOG_LEVEL")
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn filter_for(variables: &[(&str, &str)]) -> Result<String> {
        let variables = variables
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        filter(&Env::new(HashMap::new(), variables)).map(|filter| filter.to_string())
    }

    fn directives(filter: &str) -> Vec<String> {
        let mut directives: Vec<_> = filter.split(',').map(str::to_owned).collect();
        directives.sort();
        directives
    }

    #[test]
    fn log_level_applies_to_the_bot_only() {
        assert_eq!(
            directives(&filter_for(&[]).unwrap()),
            [
                "async_openai::error=off",
                "info",
                "modcord=info",
                "sqlx::postgres::notice=warn"
            ]
        );
        assert_eq!(
            directives(&filter_for(&[("LOG_LEVEL", "DEBUG")]).unwrap()),
            [
                "async_openai::error=off",
                "info",
                "modcord=debug",
                "sqlx::postgres::notice=warn"
            ]
        );
    }

    #[test]
    fn rust_log_takes_over() {
        let filter = filter_for(&[("LOG_LEVEL", "debug"), ("RUST_LOG", "warn")]).unwrap();
        assert_eq!(filter, "warn");
    }

    #[test]
    fn nonsense_levels_are_rejected() {
        assert!(filter_for(&[("LOG_LEVEL", "chatty")]).is_err());
        assert!(filter_for(&[("RUST_LOG", "modcord=chatty")]).is_err());
    }
}
