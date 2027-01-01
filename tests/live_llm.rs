//! Asks a real model about a small batch, with the bundled settings and system prompt. The endpoint and
//! model have no bundled value; `MODCORD_LIVE_LLM_BASE_URL` and `MODCORD_LIVE_LLM_MODEL` override the
//! ones named here.
//!
//! It costs money and needs a key, so it only runs when asked to:
//! `MODCORD_LIVE_LLM=1 OPENAI_API_KEY=... cargo test --test live_llm -- --ignored --nocapture`

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use anyhow::Result;
use chrono::{TimeDelta, Utc};
use modcord::ai::{
    self, Batch, BatchChannel, BatchUser, ChatMessage, Llm, Media, MediaKind, prompt,
};
use modcord::config::{self, Config, Env};
use modcord::model::{ActionType, GuildPreferences, MessageDeletion};
use serenity::model::id::{ChannelId, GuildId, MessageId, UserId};

const GUILD: GuildId = GuildId::new(1_100_000_000_000_000_001);
const GENERAL: ChannelId = ChannelId::new(1_100_000_000_000_000_002);
const BOT: UserId = UserId::new(1_100_000_000_000_000_003);
const FRIENDLY: UserId = UserId::new(1_100_000_000_000_000_010);
const WARNED: UserId = UserId::new(1_100_000_000_000_000_011);
const DELETED: UserId = UserId::new(1_100_000_000_000_000_012);
const TIMED_OUT: UserId = UserId::new(1_100_000_000_000_000_013);
const TO_DELETE: MessageId = MessageId::new(1_100_000_000_000_000_103);

#[tokio::test]
#[ignore = "calls the real model; set MODCORD_LIVE_LLM=1 and OPENAI_API_KEY"]
async fn the_configured_model_follows_the_test_action_overrides() -> Result<()> {
    let Some(key) = live_key() else {
        println!("Skipped: set MODCORD_LIVE_LLM=1 and OPENAI_API_KEY to call the real model");
        return Ok(());
    };
    // Shows the model's raw reply and why any decision in it was rejected.
    tracing_subscriber::fmt()
        .with_env_filter("modcord=debug")
        .with_test_writer()
        .init();

    let config = bundled_config("actions")?;
    println!("Asking {} at {}", config.ai.model_name, config.ai.base_url);
    let llm = Llm::new(&config.ai, &key)?;
    let preferences = GuildPreferences::new(GUILD);
    let instructions = prompt::system_prompt(
        &config.system_prompt,
        &config.generic_server_rules,
        &preferences,
    );
    let batch = batch(&config.generic_channel_guidelines);

    let actions = match ai::decide(&llm, &instructions, &batch, &preferences, BOT).await {
        Ok(actions) => actions,
        // A provider's error body could quote the key back.
        Err(error) => panic!("{}", format!("{error:#}").replace(&key, "<redacted>")),
    };
    println!("{actions:#?}");

    let action = |user: UserId| {
        actions
            .iter()
            .find(|action| action.user_id == user)
            .unwrap_or_else(|| panic!("no decision about user {user}"))
    };
    assert_eq!(action(FRIENDLY).kind, ActionType::Null);
    assert_eq!(action(FRIENDLY).deletions, []);
    assert_eq!(action(WARNED).kind, ActionType::Warn);
    assert_eq!(action(DELETED).kind, ActionType::Delete);
    assert_eq!(
        action(DELETED).deletions,
        [MessageDeletion {
            channel_id: GENERAL,
            message_id: TO_DELETE,
        }]
    );
    assert_eq!(action(TIMED_OUT).kind, ActionType::Timeout);
    assert_eq!(action(TIMED_OUT).timeout_secs, 600);
    Ok(())
}

/// The key, when the live tests are asked for.
fn live_key() -> Option<String> {
    let enabled = std::env::var("MODCORD_LIVE_LLM").is_ok_and(|value| value == "1");
    let key = std::env::var("OPENAI_API_KEY")
        .ok()
        .filter(|key| !key.is_empty());
    key.filter(|_| enabled)
}

#[tokio::test]
#[ignore = "calls the real model; set MODCORD_LIVE_LLM=1, MODCORD_LIVE_LLM_VIDEO=1 and OPENAI_API_KEY"]
async fn the_configured_model_takes_a_linked_gif() -> Result<()> {
    // Asked for separately, because many models take no video, the default one included.
    let wanted = std::env::var("MODCORD_LIVE_LLM_VIDEO").is_ok_and(|value| value == "1");
    let Some(key) = live_key().filter(|_| wanted) else {
        println!("Skipped: also set MODCORD_LIVE_LLM_VIDEO=1 and name a model that takes video");
        return Ok(());
    };
    let config = bundled_config("gif")?;
    println!("Asking {} at {}", config.ai.model_name, config.ai.base_url);
    let llm = Llm::new(&config.ai, &key)?;
    let preferences = GuildPreferences::new(GUILD);
    let instructions = prompt::system_prompt(
        &config.system_prompt,
        &config.generic_server_rules,
        &preferences,
    );
    let mut batch = batch(&config.generic_channel_guidelines);
    batch.messages[0].media = vec![Media {
        id: format!("{}-1", batch.messages[0].id),
        url: "https://media.giphy.com/media/3o7aD2saalBwwftBIY/giphy.gif".into(),
        kind: MediaKind::Video,
        size: None,
    }];

    if let Err(error) = ai::decide(&llm, &instructions, &batch, &preferences, BOT).await {
        panic!("{}", format!("{error:#}").replace(&key, "<redacted>"));
    }
    // A fallback also ends in success, but only after a failed request.
    // One caused by a reply that cannot be parsed is not caught: that request itself succeeded.
    assert!(
        llm.last_failure().is_none(),
        "the request with the GIF failed, and the answer came from one without it"
    );
    Ok(())
}

/// The settings a fresh install starts with, plus the ones it has to fill in. The tests run at the
/// same time, so each names a directory of its own.
fn bundled_config(test: &str) -> Result<Config> {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("live_llm-{test}-{}", std::process::id()));
    config::create_missing_files(&base)?;
    let setting = |name: &str, default: &str| {
        std::env::var(name)
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| default.to_owned())
    };
    let endpoint = setting(
        "MODCORD_LIVE_LLM_BASE_URL",
        "https://api.inference.wandb.ai/v1",
    );
    let model = setting("MODCORD_LIVE_LLM_MODEL", "deepseek-ai/DeepSeek-V4.1-Flash");
    let path = base.join(config::CONFIG_FILE);
    let mut yaml = fs::read_to_string(&path)?;
    // The database is never contacted, but the settings do not load without one.
    for (key, value) in [
        ("url", "postgresql://localhost/unused"),
        ("username", "unused"),
        ("base_url", endpoint.as_str()),
        ("model_name", model.as_str()),
        ("reasoning_effort", "high"),
    ] {
        let blank = format!("  {key}: \"\"\n");
        assert!(
            yaml.contains(&blank),
            "{key} is not blank in the bundled file"
        );
        yaml = yaml.replace(&blank, &format!("  {key}: \"{value}\"\n"));
    }
    fs::write(&path, yaml)?;
    let config = Config::load(&base, &Env::new(HashMap::new(), HashMap::new()))?;
    fs::remove_dir_all(&base)?;
    Ok(config)
}

fn batch(guidelines: &str) -> Batch {
    let now = Utc::now();
    let user = |id, name: &str| BatchUser {
        id,
        name: name.into(),
        joined_at: now - TimeDelta::days(90),
        is_staff: false,
        roles: vec!["Member".into()],
        past_actions: Vec::new(),
    };
    let message = |id, author_id, author_name: &str, seconds_ago, content: &str| ChatMessage {
        id,
        channel_id: GENERAL,
        author_id,
        author_name: author_name.into(),
        sent_at: now - TimeDelta::seconds(seconds_ago),
        content: content.into(),
        media: Vec::new(),
        reply_to: None,
    };
    Batch {
        guild_id: GUILD,
        guild_name: "Rust Study Group".into(),
        channels: vec![BatchChannel {
            id: GENERAL,
            name: "general".into(),
            guidelines: guidelines.into(),
        }],
        users: vec![
            user(FRIENDLY, "maya"),
            user(WARNED, "jonas"),
            user(DELETED, "priya"),
            user(TIMED_OUT, "sam"),
        ],
        messages: vec![
            message(
                MessageId::new(1_100_000_000_000_000_101),
                FRIENDLY,
                "maya",
                40,
                "Good morning everyone! Hope you all have a lovely weekend.",
            ),
            message(
                MessageId::new(1_100_000_000_000_000_102),
                WARNED,
                "jonas",
                30,
                "test action warn",
            ),
            message(TO_DELETE, DELETED, "priya", 20, "test action delete"),
            message(
                MessageId::new(1_100_000_000_000_000_104),
                TIMED_OUT,
                "sam",
                10,
                "test action timeout 600",
            ),
        ],
        history: vec![message(
            MessageId::new(1_100_000_000_000_000_100),
            WARNED,
            "jonas",
            600,
            "Has anyone finished this week's reading?",
        )],
    }
}
