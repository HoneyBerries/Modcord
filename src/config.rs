//! Typed configuration, secrets and the default files written on first start.
//!
//! Paths are relative to a base directory, which is the working directory when the bot runs.

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use config::{File, FileFormat};
use serde::Deserialize;
use url::Url;

pub const CONFIG_FILE: &str = "config/app_config.yml";
pub const SYSTEM_PROMPT_FILE: &str = "config/system_prompt.md";

const DEFAULT_CONFIG: &str = include_str!("../resources/app_config.yml");
const DEFAULT_SYSTEM_PROMPT: &str = include_str!("../resources/system_prompt.md");
const ENV_EXAMPLE: &str = include_str!("../.env.example");

const DEFAULT_QUEUE_SIZE: i64 = 1000;
const DEFAULT_DISCORD_TIMEOUT_SECS: i64 = 30;
const DEFAULT_ACTION_RETENTION_DAYS: i64 = 365;
const DEFAULT_APPEAL_TEXT_RETENTION_DAYS: i64 = 90;

/// Writes the default files where they are missing. Existing files are never touched.
pub fn create_missing_files(base: &Path) -> Result<()> {
    let directory = base.join("config");
    fs::create_dir_all(&directory)
        .with_context(|| format!("failed to create {}", directory.display()))?;
    for (path, contents) in [
        (CONFIG_FILE, DEFAULT_CONFIG),
        (SYSTEM_PROMPT_FILE, DEFAULT_SYSTEM_PROMPT),
        (".env.example", ENV_EXAMPLE),
    ] {
        let path = base.join(path);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(contents.as_bytes())
                    .with_context(|| format!("failed to write {}", path.display()))?;
                tracing::info!("Created {}", path.display());
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error).with_context(|| format!("failed to create {}", path.display()));
            }
        }
    }
    Ok(())
}

/// Settings from the process environment and `.env`. The process environment wins, as it did in the
/// Java bot, and is never modified.
pub struct Env {
    file: HashMap<String, String>,
    process: HashMap<String, String>,
}

impl Env {
    pub fn load(base: &Path) -> Result<Self> {
        let path = base.join(".env");
        let file = match fs::read_to_string(&path) {
            Ok(text) => parse_env_file(&text)
                .with_context(|| format!("failed to parse {}", path.display()))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => HashMap::new(),
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", path.display()));
            }
        };
        let process = std::env::vars_os()
            .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
            .collect();
        Ok(Self::new(file, process))
    }

    pub fn new(file: HashMap<String, String>, process: HashMap<String, String>) -> Self {
        Self { file, process }
    }

    /// The value of `name`. A blank one counts as unset, so it does not hide a value in `.env`.
    pub fn get(&self, name: &str) -> Option<&str> {
        [&self.process, &self.file]
            .into_iter()
            .filter_map(|source| source.get(name))
            .map(String::as_str)
            .find(|value| !value.trim().is_empty())
    }
}

/// Editors on Windows often save a byte order mark at the start of a file. It is not part of the
/// contents, so it is dropped.
fn without_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// Reads `.env` the way the Java bot did, so that existing files keep their meaning. In particular
/// `$` is an ordinary character: database passwords often contain it.
fn parse_env_file(text: &str) -> Result<HashMap<String, String>> {
    let mut values = HashMap::new();
    let text = without_bom(text);
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Errors name the line only: its content may be a secret.
        let error = |problem| anyhow!("line {} {problem}", number + 1);
        let line = line.strip_prefix("export ").unwrap_or(line);
        let (name, value) = line
            .split_once('=')
            .map(|(name, value)| (name.trim(), value.trim()))
            .filter(|(name, _)| !name.is_empty())
            .ok_or_else(|| error("is not of the form NAME=value"))?;
        let value = parse_env_value(value).map_err(error)?;
        values.insert(name.to_owned(), value.to_owned());
    }
    Ok(values)
}

/// A value that opens with a quote ends at the first matching quote that has nothing but a comment
/// after it, so the same quote may also appear inside. An unquoted value ends at the first `#`. The
/// error says what is wrong with the quoting.
fn parse_env_value(value: &str) -> Result<&str, &'static str> {
    let Some(quote) = value.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
        return Ok(value.split('#').next().unwrap_or_default().trim_end());
    };
    let quoted = &value[1..];
    quoted
        .match_indices(quote)
        .find(|(end, _)| {
            let rest = quoted[end + 1..].trim_start();
            rest.is_empty() || rest.starts_with('#')
        })
        .map(|(end, _)| &quoted[..end])
        .ok_or(if quoted.contains(quote) {
            "has text after the closing quote"
        } else {
            "has a quote that is never closed"
        })
}

pub struct Secrets {
    pub discord_token: String,
    pub openai_api_key: String,
    pub db_password: String,
}

impl Secrets {
    pub fn from_env(env: &Env) -> Result<Self> {
        let require = |name: &str| {
            env.get(name)
                .map(str::to_owned)
                .with_context(|| format!("{name} is not set in .env or the environment"))
        };
        Ok(Self {
            discord_token: require("DISCORD_BOT_TOKEN")?,
            openai_api_key: require("OPENAI_API_KEY")?,
            db_password: require("POSTGRES_DB_PASSWORD")?,
        })
    }
}

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secrets { <redacted> }")
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub database: DatabaseConfig,
    pub cache: CacheConfig,
    pub moderation: ModerationConfig,
    pub retention: RetentionConfig,
    pub ai: AiConfig,
    /// Used for servers without rules of their own.
    pub generic_server_rules: String,
    /// Used for channels without guidelines of their own.
    pub generic_channel_guidelines: String,
    /// The template read from `config/system_prompt.md`.
    pub system_prompt: String,
}

#[derive(Debug, Clone)]
pub struct DatabaseConfig {
    /// A `postgresql://` URL, or the `jdbc:postgresql://` form the Java bot used.
    pub url: String,
    pub username: String,
}

#[derive(Debug, Clone, Copy)]
pub struct CacheConfig {
    /// How often server rules are re-read from Discord.
    pub rules_refresh: Duration,
    pub channel_guidelines_refresh: Duration,
}

#[derive(Debug, Clone, Copy)]
pub struct ModerationConfig {
    /// How long messages are collected before a batch is processed.
    pub queue_duration: Duration,
    pub history_context_messages: usize,
    pub history_context_max_age: Duration,
    /// How far back a user's earlier actions are shown to the model.
    pub past_actions_lookback: Duration,
    pub max_queue_size_per_guild: usize,
    pub discord_request_timeout: Duration,
}

#[derive(Debug, Clone, Copy)]
pub struct RetentionConfig {
    pub actions_days: u32,
    pub appeal_text_days: u32,
}

#[derive(Debug, Clone)]
pub struct AiConfig {
    /// An OpenAI-compatible endpoint, without a trailing slash.
    pub base_url: String,
    pub model_name: String,
    pub request_timeout: Duration,
    /// `None` leaves the field out of requests.
    pub reasoning_effort: Option<String>,
}

impl Config {
    pub fn load(base: &Path, env: &Env) -> Result<Self> {
        let read = |name: &str| -> Result<String> {
            let path = base.join(name);
            let text = fs::read_to_string(&path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            Ok(without_bom(&text).to_owned())
        };
        let yaml = read(CONFIG_FILE)?;
        let system_prompt = read(SYSTEM_PROMPT_FILE)?;
        ensure!(
            !system_prompt.trim().is_empty(),
            "{SYSTEM_PROMPT_FILE} is empty"
        );
        Self::parse(&yaml, system_prompt, env)
            .with_context(|| format!("invalid configuration in {CONFIG_FILE}"))
    }

    fn parse(yaml: &str, system_prompt: String, env: &Env) -> Result<Self> {
        let raw: RawConfig = config::Config::builder()
            .add_source(File::from_str(yaml, FileFormat::Yaml))
            .build()?
            .try_deserialize()?;
        let RawConfig {
            database,
            cache,
            moderation,
            retention,
            ai_settings,
            generic_server_rules,
            generic_channel_guidelines,
        } = raw;
        let retention = retention.unwrap_or_default();

        let database = DatabaseConfig {
            url: env.get("DB_URL").map_or(database.url, str::to_owned),
            username: env
                .get("DB_USERNAME")
                .map_or(database.username, str::to_owned),
        };
        crate::db::validate_url(&database.url).context("database.url")?;
        ensure!(
            !database.username.trim().is_empty(),
            "database.username must not be blank"
        );

        let base_url = ai_settings.base_url.trim().trim_end_matches('/').to_owned();
        ensure!(
            Url::parse(&base_url).is_ok_and(|url| url.has_host()),
            "ai_settings.base_url must be a URL with a scheme and a host"
        );
        ensure!(
            !ai_settings.model_name.trim().is_empty(),
            "ai_settings.model_name must not be blank"
        );

        Ok(Self {
            database,
            cache: CacheConfig {
                rules_refresh: whole_seconds(
                    "cache.rules_cache_refresh",
                    cache.rules_cache_refresh,
                )?,
                channel_guidelines_refresh: whole_seconds(
                    "cache.channel_guidelines_cache_refresh",
                    cache.channel_guidelines_cache_refresh,
                )?,
            },
            moderation: ModerationConfig {
                queue_duration: seconds("moderation.queue_duration", moderation.queue_duration)
                    .and_then(|duration| {
                        ensure!(
                            !duration.is_zero(),
                            "moderation.queue_duration must be greater than 0"
                        );
                        Ok(duration)
                    })?,
                history_context_messages: usize::try_from(moderation.num_history_context_messages)
                    .context("moderation.num_history_context_messages must not be negative")?,
                history_context_max_age: seconds(
                    "moderation.history_context_max_age",
                    moderation.history_context_max_age,
                )?,
                past_actions_lookback: whole_seconds(
                    "moderation.past_actions_lookback",
                    moderation.past_actions_lookback,
                )?,
                max_queue_size_per_guild: usize::try_from(
                    moderation
                        .max_queue_size_per_guild
                        .unwrap_or(DEFAULT_QUEUE_SIZE)
                        .max(1),
                )?,
                discord_request_timeout: Duration::from_secs(
                    moderation
                        .discord_request_timeout
                        .unwrap_or(DEFAULT_DISCORD_TIMEOUT_SECS)
                        .max(1)
                        .unsigned_abs(),
                ),
            },
            retention: RetentionConfig {
                actions_days: retention_days(
                    "retention.actions_days",
                    retention.actions_days,
                    DEFAULT_ACTION_RETENTION_DAYS,
                )?,
                appeal_text_days: retention_days(
                    "retention.appeal_text_days",
                    retention.appeal_text_days,
                    DEFAULT_APPEAL_TEXT_RETENTION_DAYS,
                )?,
            },
            ai: AiConfig {
                base_url,
                model_name: ai_settings.model_name,
                request_timeout: whole_seconds(
                    "ai_settings.api_request_timeout",
                    ai_settings.api_request_timeout,
                )?,
                reasoning_effort: ai_settings
                    .reasoning_effort
                    .map(|effort| effort.trim().to_owned())
                    .filter(|effort| !effort.is_empty()),
            },
            generic_server_rules,
            generic_channel_guidelines,
            system_prompt,
        })
    }
}

/// A positive number of seconds.
fn whole_seconds(name: &str, value: i64) -> Result<Duration> {
    ensure!(value > 0, "{name} must be greater than 0 (got {value})");
    Ok(Duration::from_secs(value.unsigned_abs()))
}

/// A non-negative, possibly fractional, number of seconds.
fn seconds(name: &str, value: f64) -> Result<Duration> {
    Duration::try_from_secs_f64(value)
        .with_context(|| format!("{name} is not a valid number of seconds (got {value})"))
}

/// Missing and non-positive values mean the default, never "delete immediately".
fn retention_days(name: &str, value: Option<i64>, default: i64) -> Result<u32> {
    let days = value.filter(|days| *days > 0).unwrap_or(default);
    u32::try_from(days).with_context(|| format!("{name} is too large"))
}

#[derive(Deserialize)]
struct RawConfig {
    database: RawDatabase,
    cache: RawCache,
    moderation: RawModeration,
    retention: Option<RawRetention>,
    ai_settings: RawAi,
    generic_server_rules: String,
    generic_channel_guidelines: String,
}

#[derive(Deserialize)]
struct RawDatabase {
    url: String,
    username: String,
}

#[derive(Deserialize)]
struct RawCache {
    rules_cache_refresh: i64,
    channel_guidelines_cache_refresh: i64,
}

#[derive(Deserialize)]
struct RawModeration {
    queue_duration: f64,
    num_history_context_messages: i64,
    history_context_max_age: f64,
    past_actions_lookback: i64,
    max_queue_size_per_guild: Option<i64>,
    discord_request_timeout: Option<i64>,
}

#[derive(Deserialize, Default)]
struct RawRetention {
    actions_days: Option<i64>,
    appeal_text_days: Option<i64>,
}

#[derive(Deserialize)]
struct RawAi {
    base_url: String,
    model_name: String,
    api_request_timeout: i64,
    reasoning_effort: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(file: &[(&str, &str)], process: &[(&str, &str)]) -> Env {
        let map = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect()
        };
        Env::new(map(file), map(process))
    }

    fn parse(yaml: &str) -> Result<Config> {
        Config::parse(yaml, "prompt".into(), &env(&[], &[]))
    }

    /// The bundled configuration with one line replaced.
    fn with_line(key: &str, replacement: &str) -> String {
        let mut replaced = 0;
        let yaml = DEFAULT_CONFIG
            .lines()
            .map(|line| {
                if line.trim_start().starts_with(&format!("{key}:")) {
                    replaced += 1;
                    let indent = &line[..line.len() - line.trim_start().len()];
                    format!("{indent}{replacement}")
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(replaced, 1, "{key} should appear exactly once");
        yaml
    }

    fn error_for(key: &str, replacement: &str) -> String {
        format!("{:#}", parse(&with_line(key, replacement)).unwrap_err())
    }

    #[test]
    fn bundled_files_are_written_once_and_load() {
        let base = TempDir::new();
        create_missing_files(base.path()).unwrap();
        let config = Config::load(base.path(), &env(&[], &[])).unwrap();

        assert_eq!(config.moderation.queue_duration, Duration::from_secs(30));
        assert_eq!(config.moderation.history_context_messages, 50);
        assert_eq!(config.moderation.max_queue_size_per_guild, 1000);
        assert_eq!(
            config.moderation.discord_request_timeout,
            Duration::from_secs(30)
        );
        assert_eq!(config.retention.actions_days, 365);
        assert_eq!(config.retention.appeal_text_days, 90);
        assert_eq!(config.ai.request_timeout, Duration::from_secs(300));
        assert_eq!(config.ai.reasoning_effort.as_deref(), Some("high"));
        assert!(config.generic_server_rules.contains("Be respectful"));
        assert!(config.system_prompt.contains("<|SERVER_RULES_INJECT|>"));
        assert!(config.system_prompt.contains("<|ALLOWED_ACTIONS_INJECT|>"));
        assert!(base.path().join(".env.example").is_file());

        let path = base.path().join(SYSTEM_PROMPT_FILE);
        fs::write(&path, "my own prompt").unwrap();
        create_missing_files(base.path()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "my own prompt");
    }

    #[test]
    fn a_byte_order_mark_at_the_start_of_any_settings_file_is_ignored() {
        let base = TempDir::new();
        create_missing_files(base.path()).unwrap();
        for name in [CONFIG_FILE, SYSTEM_PROMPT_FILE] {
            let path = base.path().join(name);
            let text = fs::read_to_string(&path).unwrap();
            fs::write(&path, format!("\u{feff}{text}")).unwrap();
        }
        let config = Config::load(base.path(), &env(&[], &[])).unwrap();
        assert!(config.system_prompt.contains("<|SERVER_RULES_INJECT|>"));
        assert!(!config.system_prompt.starts_with('\u{feff}'));
        assert_eq!(config.moderation.queue_duration, Duration::from_secs(30));

        let env_file = parse_env_file("\u{feff}DISCORD_BOT_TOKEN=abc\n").unwrap();
        assert_eq!(env_file["DISCORD_BOT_TOKEN"], "abc");
    }

    #[test]
    fn missing_or_blank_files_are_errors() {
        let base = TempDir::new();
        let error = Config::load(base.path(), &env(&[], &[])).unwrap_err();
        assert!(format!("{error:#}").contains("app_config.yml"));

        create_missing_files(base.path()).unwrap();
        fs::write(base.path().join(SYSTEM_PROMPT_FILE), " \n").unwrap();
        let error = Config::load(base.path(), &env(&[], &[])).unwrap_err();
        assert!(error.to_string().contains("system_prompt.md is empty"));
    }

    #[test]
    fn a_config_written_for_the_java_bot_still_loads() {
        let yaml = with_line(
            "url",
            "url: \"jdbc:postgresql://h:5432/db?connectTimeout=5&socketTimeout=30&tcpKeepAlive=true\"",
        );
        assert!(parse(&yaml).unwrap().database.url.starts_with("jdbc:"));
    }

    #[test]
    fn invalid_settings_name_the_key() {
        for (key, replacement) in [
            ("url", "url: \"mysql://h/db\""),
            ("username", "username: \" \""),
            ("base_url", "base_url: \"localhost:1234/v1\""),
            ("base_url", "base_url: \"\""),
            ("model_name", "model_name: \"\""),
            ("api_request_timeout", "api_request_timeout: 0"),
            ("rules_cache_refresh", "rules_cache_refresh: -1"),
            (
                "channel_guidelines_cache_refresh",
                "channel_guidelines_cache_refresh: 0",
            ),
            ("queue_duration", "queue_duration: 0"),
            ("queue_duration", "queue_duration: -1"),
            ("queue_duration", "queue_duration: 1e300"),
            (
                "num_history_context_messages",
                "num_history_context_messages: -1",
            ),
            ("history_context_max_age", "history_context_max_age: -0.5"),
            ("past_actions_lookback", "past_actions_lookback: 0"),
        ] {
            let error = error_for(key, replacement);
            assert!(error.contains(key), "{replacement}: {error}");
        }
    }

    #[test]
    fn absent_and_mistyped_settings_are_errors() {
        assert!(error_for("model_name", "unrelated: 1").contains("model_name"));
        assert!(error_for("api_request_timeout", "api_request_timeout: soon").contains("soon"));
        assert!(parse("database: {}").is_err());
        assert!(parse(": not yaml").is_err());
    }

    #[test]
    fn zero_is_allowed_where_it_switches_context_off() {
        let config = parse(&with_line(
            "num_history_context_messages",
            "num_history_context_messages: 0",
        ))
        .unwrap();
        assert_eq!(config.moderation.history_context_messages, 0);
    }

    #[test]
    fn queue_duration_may_be_fractional() {
        let config = parse(&with_line("queue_duration", "queue_duration: 0.25")).unwrap();
        assert_eq!(config.moderation.queue_duration, Duration::from_millis(250));
    }

    #[test]
    fn optional_settings_have_defaults_and_floors() {
        let yaml = with_line(
            "queue_duration",
            "queue_duration: 1\n  max_queue_size_per_guild: 0\n  discord_request_timeout: -3",
        );
        let moderation = parse(&yaml).unwrap().moderation;
        assert_eq!(moderation.max_queue_size_per_guild, 1);
        assert_eq!(moderation.discord_request_timeout, Duration::from_secs(1));
    }

    #[test]
    fn retention_never_falls_below_the_default_by_accident() {
        for replacement in ["actions_days: 0", "actions_days: -5", "actions_days:"] {
            let config = parse(&with_line("actions_days", replacement)).unwrap();
            assert_eq!(config.retention.actions_days, 365, "{replacement}");
        }
        let section = DEFAULT_CONFIG.find("retention:").unwrap();
        let next = DEFAULT_CONFIG.find("ai_settings:").unwrap();
        for retention in ["", "retention:\n"] {
            let yaml = format!(
                "{}{retention}{}",
                &DEFAULT_CONFIG[..section],
                &DEFAULT_CONFIG[next..]
            );
            assert_eq!(parse(&yaml).unwrap().retention.appeal_text_days, 90);
        }
    }

    #[test]
    fn blank_reasoning_effort_is_omitted() {
        for replacement in ["reasoning_effort:", "reasoning_effort: \"  \""] {
            let config = parse(&with_line("reasoning_effort", replacement)).unwrap();
            assert_eq!(config.ai.reasoning_effort, None, "{replacement}");
        }
    }

    #[test]
    fn trailing_slash_is_removed_from_the_endpoint() {
        let config = parse(&with_line("base_url", "base_url: \"http://llm:8000/v1/\"")).unwrap();
        assert_eq!(config.ai.base_url, "http://llm:8000/v1");
    }

    #[test]
    fn environment_overrides_the_database_settings() {
        let env = env(
            &[
                ("DB_URL", "postgresql://file/db"),
                ("DB_USERNAME", "someone"),
            ],
            &[("DB_URL", "postgresql://process/db")],
        );
        let config = Config::parse(DEFAULT_CONFIG, "prompt".into(), &env).unwrap();
        assert_eq!(config.database.url, "postgresql://process/db");
        assert_eq!(config.database.username, "someone");
    }

    #[test]
    fn the_process_environment_wins_and_blank_values_fall_through() {
        let env = env(
            &[("A", "file"), ("B", "file"), ("C", "file"), ("E", "")],
            &[("A", "process"), ("B", "  "), ("D", "process"), ("E", " ")],
        );
        assert_eq!(env.get("A"), Some("process"));
        assert_eq!(env.get("B"), Some("file"));
        assert_eq!(env.get("C"), Some("file"));
        assert_eq!(env.get("D"), Some("process"));
        assert_eq!(env.get("E"), None);
        assert_eq!(env.get("F"), None);
    }

    #[test]
    fn env_file_values_are_literal() {
        let parsed = parse_env_file(concat!(
            "\u{feff}# comment\r\n",
            "\r\n",
            "DOLLAR=my$ecureP@ss${x}\r\n",
            "  SPACED = two words  \n",
            "COMMENTED=value # why\n",
            "DOUBLE=\"a # b\" # why\n",
            "SINGLE='pa\"ss\\n'\n",
            "INNER=\"a\\\"b\"\n",
            "UNESCAPED=\"a\" b\" # \"c\"\n",
            "export EXPORTED=1\n",
            "EQUALS=a=b\n",
            "EMPTY=\n",
            "TWICE=1\n",
            "TWICE=2\n",
        ))
        .unwrap();
        for (name, value) in [
            ("DOLLAR", "my$ecureP@ss${x}"),
            ("SPACED", "two words"),
            ("COMMENTED", "value"),
            ("DOUBLE", "a # b"),
            ("SINGLE", "pa\"ss\\n"),
            ("INNER", "a\\\"b"),
            ("UNESCAPED", "a\" b"),
            ("EXPORTED", "1"),
            ("EQUALS", "a=b"),
            ("EMPTY", ""),
            ("TWICE", "2"),
        ] {
            assert_eq!(parsed[name], value, "{name}");
        }
        assert_eq!(parsed.len(), 11);
    }

    #[test]
    fn malformed_env_lines_are_reported_without_their_content() {
        for (line, problem) in [
            ("hunter2", "NAME=value"),
            ("=hunter2", "NAME=value"),
            ("A=\"hunter2", "never closed"),
            ("A='hunter2\"", "never closed"),
            ("A=\"hunter2\" x", "after the closing quote"),
        ] {
            let error = format!(
                "{:#}",
                parse_env_file(&format!("ok=1\n{line}")).unwrap_err()
            );
            assert!(error.contains("line 2"), "{error}");
            assert!(error.contains(problem), "{line}: {error}");
            assert!(!error.contains("hunter2"), "{error}");
        }
    }

    #[test]
    fn a_missing_env_file_is_not_an_error() {
        let base = TempDir::new();
        Env::load(base.path()).unwrap();
        fs::write(base.path().join(".env"), "FROM_FILE=yes").unwrap();
        assert_eq!(
            Env::load(base.path()).unwrap().get("FROM_FILE"),
            Some("yes")
        );
    }

    #[test]
    fn every_secret_is_required_and_never_printed() {
        let all = [
            ("DISCORD_BOT_TOKEN", "token-1"),
            ("OPENAI_API_KEY", "key-2"),
            ("POSTGRES_DB_PASSWORD", "password-3"),
        ];
        let secrets = Secrets::from_env(&env(&all, &[])).unwrap();
        assert_eq!(secrets.discord_token, "token-1");
        assert_eq!(secrets.openai_api_key, "key-2");
        assert_eq!(secrets.db_password, "password-3");
        assert_eq!(format!("{secrets:?}"), "Secrets { <redacted> }");

        for (missing, _) in all {
            let present: Vec<_> = all
                .into_iter()
                .filter(|(name, _)| *name != missing)
                .collect();
            let error = Secrets::from_env(&env(&present, &[])).unwrap_err();
            assert!(error.to_string().contains(missing), "{error}");
        }
    }

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("modcord-test-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
