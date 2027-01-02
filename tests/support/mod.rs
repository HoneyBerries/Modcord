//! The end-to-end harness: a real PostgreSQL container, a wiremock server standing in for Discord's
//! REST API, a fake gateway, and a wiremock server standing in for the model. The bot itself is the
//! library's `client::run`, started exactly as `main` starts it.
//!
//! Each test file uses a different subset of these helpers, so unused ones are expected.
#![allow(dead_code)]

pub mod discord;
pub mod gateway;

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use chrono::Utc;
use modcord::ai::Llm;
use modcord::app::App;
use modcord::config::{self, Config, Env};
use modcord::database::Database;
use modcord::discord::client;
use modcord::model::GuildPreferences;
use serde_json::{Value, json};
use serenity::http::HttpBuilder;
use serenity::model::id::{ChannelId, GuildId};
use sqlx::{Connection, PgConnection};
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerAsync, ImageExt};
use testcontainers_modules::postgres::Postgres;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use uuid::Uuid;
use wiremock::matchers::{any, method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

use discord::{APPLICATION, AUDIT, BOT, DM, GENERAL, GUILD, MODERATOR, MODERATOR_ROLE};

const TIMEOUT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(25);
/// How long a mutation is watched for after the expected ones have appeared, to catch extra calls.
const SETTLE: Duration = Duration::from_millis(400);

/// One request the bot made to the fake Discord.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub method: String,
    pub path: String,
    pub body: Value,
}

impl Call {
    /// `"METHOD /path"`, which is how tests state what they expect.
    pub fn line(&self) -> String {
        format!("{} {}", self.method, self.path)
    }
}

/// One stored moderation action, as the database holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub kind: String,
    pub user: i64,
    pub reason: String,
    pub timeout_secs: i64,
    pub ban_secs: i64,
}

pub struct Harness {
    pub discord: MockServer,
    pub llm: MockServer,
    pub gateway: gateway::FakeGateway,
    pub app: Arc<App>,
    database_url: String,
    home: PathBuf,
    _postgres: ContainerAsync<Postgres>,
    bot: JoinHandle<Result<()>>,
}

impl Harness {
    /// Starts the database, the fakes and the bot, and waits until the bot is ready and its server is
    /// in the cache. The server has one text channel for conversation, one for the audit log, a
    /// moderator role, and four members: Alice, Bob, Charlie and a moderator with Manage Server.
    pub async fn start() -> Result<Self> {
        Self::start_with(false).await
    }

    /// As `start`, and with `run_test` set as `--runtest` sets it: the bot registers its commands and
    /// then does nothing else.
    pub async fn start_with(run_test: bool) -> Result<Self> {
        Self::launch(run_test, 0).await
    }

    /// As `start`, and with up to `messages` of each channel's history read for every batch. The test
    /// has to answer for that history itself.
    pub async fn start_with_history(messages: usize) -> Result<Self> {
        Self::launch(false, messages).await
    }

    async fn launch(run_test: bool, history: usize) -> Result<Self> {
        // Output is shown only for failing tests, and RUST_LOG turns it on for all of them.
        let _ = tracing_subscriber::fmt()
            .with_test_writer()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .try_init();
        let postgres = Postgres::default().with_tag("18-alpine").start().await?;
        let database_url = format!(
            "postgresql://{}:{}/postgres",
            postgres.get_host().await?,
            postgres.get_host_port_ipv4(5432).await?
        );

        let gateway = gateway::FakeGateway::start().await?;
        let discord = MockServer::start().await;
        let llm = MockServer::start().await;
        mount_discord(&discord, &gateway.url).await;

        let home = std::env::temp_dir().join(format!("modcord-e2e-{}", Uuid::new_v4()));
        config::create_missing_files(&home)?;
        let settings = home.join(config::CONFIG_FILE);
        let yaml = std::fs::read_to_string(&settings)?;
        let yaml = [
            ("url", format!("\"{database_url}\"")),
            ("username", "\"postgres\"".to_owned()),
            ("rules_cache_refresh", "3600".to_owned()),
            ("channel_guidelines_cache_refresh", "3600".to_owned()),
            ("queue_duration", "0.5".to_owned()),
            ("num_history_context_messages", history.to_string()),
            ("base_url", format!("\"{}/v1\"", llm.uri())),
            ("model_name", "\"test-model\"".to_owned()),
            ("api_request_timeout", "10".to_owned()),
        ]
        .into_iter()
        .fold(yaml, |yaml, (key, value)| set_setting(&yaml, key, &value));
        std::fs::write(&settings, yaml)?;

        let config = Config::load(&home, &Env::new(HashMap::new(), HashMap::new()))?;
        let llm_client = Llm::new(&config.ai, "test-key")?;
        let database = Database::connect(&config.database, "postgres").await?;
        let app = Arc::new(App::new(config, database, llm_client, run_test));
        let http = HttpBuilder::new("test-token")
            .proxy(discord.uri())
            .ratelimiter_disabled(true)
            .build();

        let (ready_tx, ready_rx) = oneshot::channel();
        let bot = tokio::spawn(client::run(Arc::clone(&app), http, ready_tx));

        if let Err(error) = gateway::wait_until_identified(&gateway).await {
            let seen = discord.received_requests().await.unwrap_or_default();
            for request in seen {
                eprintln!("DISCORD {} {}", request.method, request.url);
            }
            return Err(error);
        }
        gateway.dispatch("READY", discord::ready(&[GUILD]));
        gateway.dispatch("GUILD_CREATE", standard_guild());
        match tokio::time::timeout(TIMEOUT, ready_rx).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => bail!("the bot stopped before it was ready"),
            Err(_) => bail!("the bot was not ready within {TIMEOUT:?}"),
        }

        Ok(Self {
            discord,
            llm,
            gateway,
            app,
            database_url,
            home,
            _postgres: postgres,
            bot,
        })
    }

    /// Stops the bot the way a signal does, and waits for it to finish.
    pub async fn shutdown(self) -> Result<()> {
        self.app.shutdown.cancel();
        let outcome = tokio::time::timeout(TIMEOUT, self.bot)
            .await
            .context("the bot did not stop in time")?
            .context("the bot task panicked")?;
        let _ = std::fs::remove_dir_all(&self.home);
        outcome
    }

    /// Posts a message from `author` to `channel`, as Discord sends it to the gateway.
    pub fn say(&self, id: u64, channel: u64, author: &Value, content: &str) {
        let mut message = discord::message(id, channel, author, content, Utc::now());
        message["member"] = json!({
            "roles": [],
            "joined_at": discord::timestamp(Utc::now() - chrono::TimeDelta::days(30)),
            "deaf": false,
            "mute": false,
            "flags": 0,
        });
        self.gateway.dispatch("MESSAGE_CREATE", message);
    }

    /// An interaction (slash command or button press) as the gateway delivers it.
    pub fn interact(&self, interaction: Value) {
        self.gateway.dispatch("INTERACTION_CREATE", interaction);
    }

    /// How many requests the fake Discord has received so far. Pass it to `mutations_since`.
    pub async fn mark(&self) -> usize {
        self.discord
            .received_requests()
            .await
            .map_or(0, |requests| requests.len())
    }

    /// Every request since `mark` that changes something: anything but GET, plus the command
    /// registration the bot makes at startup, which is not moderation.
    pub async fn mutations_since(&self, mark: usize) -> Vec<Call> {
        let requests = self.discord.received_requests().await.unwrap_or_default();
        requests
            .into_iter()
            .skip(mark)
            .filter(|request| request.method.as_str() != "GET")
            .map(|request| Call {
                method: request.method.to_string(),
                path: request.url.path().to_owned(),
                body: serde_json::from_slice(&request.body).unwrap_or(Value::Null),
            })
            .filter(|call| !(call.method == "PUT" && call.path.ends_with("/commands")))
            .collect()
    }

    /// Waits until at least `count` mutations have happened since `mark`, then lets a little more time
    /// pass so that any extra call shows up. Returns all of them.
    pub async fn settled_mutations(&self, mark: usize, count: usize) -> Result<Vec<Call>> {
        let outcome = tokio::time::timeout(TIMEOUT, async {
            loop {
                let calls = self.mutations_since(mark).await;
                if calls.len() >= count {
                    return calls;
                }
                tokio::time::sleep(POLL).await;
            }
        })
        .await;
        let reached = outcome.map_err(|_| {
            anyhow::anyhow!("fewer than {count} Discord calls were made within {TIMEOUT:?}")
        })?;
        tokio::time::sleep(SETTLE).await;
        let calls = self.mutations_since(mark).await;
        if calls.len() < reached.len() {
            bail!("a Discord call disappeared while the test was waiting");
        }
        Ok(calls)
    }

    /// How many calls the model has received.
    pub async fn model_calls(&self) -> usize {
        self.llm
            .received_requests()
            .await
            .map_or(0, |requests| requests.len())
    }

    /// The bodies of the calls the model received, as text, for checking what it was shown.
    pub async fn model_inputs(&self) -> Vec<String> {
        self.llm
            .received_requests()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|request| String::from_utf8_lossy(&request.body).into_owned())
            .collect()
    }

    /// Makes the model answer the next calls with `response`, at most `times` of them when given.
    /// Mounts are used in the order they were added, so a failure followed by a success works.
    pub async fn model_answers(&self, response: ResponseTemplate, times: Option<u64>) {
        let mock = Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(response);
        let mock = match times {
            Some(times) => mock.up_to_n_times(times),
            None => mock,
        };
        mock.mount(&self.llm).await;
    }

    pub async fn connection(&self) -> Result<PgConnection> {
        let url = self.database_url.replace("//", "//postgres:postgres@");
        PgConnection::connect(&url)
            .await
            .context("could not open a test connection")
    }

    /// Moderation actions stored for `guild`, oldest first.
    pub async fn stored_actions(&self, guild: u64) -> Result<Vec<Stored>> {
        let rows: Vec<(String, i64, String, i64, i64)> = sqlx::query_as(
            "SELECT action, user_id, reason, timeout_duration, ban_duration \
             FROM guild_moderation_actions WHERE guild_id = $1 ORDER BY created_at, action_id",
        )
        .bind(guild as i64)
        .fetch_all(&mut self.connection().await?)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(kind, user, reason, timeout_secs, ban_secs)| Stored {
                kind,
                user,
                reason,
                timeout_secs,
                ban_secs,
            })
            .collect())
    }

    /// The `(channel, message)` pairs the stored actions of `guild` delete.
    pub async fn stored_deletions(&self, guild: u64) -> Result<Vec<(i64, i64)>> {
        Ok(sqlx::query_as(
            "SELECT d.channel_id, d.message_id FROM guild_moderation_action_deletions d \
             JOIN guild_moderation_actions a USING (action_id) WHERE a.guild_id = $1 \
             ORDER BY d.message_id",
        )
        .bind(guild as i64)
        .fetch_all(&mut self.connection().await?)
        .await?)
    }

    /// The stored AI switch of `guild`, or `None` when it has no settings row.
    pub async fn stored_ai_enabled(&self, guild: u64) -> Result<Option<bool>> {
        Ok(
            sqlx::query_scalar("SELECT ai_enabled FROM guild_preferences WHERE guild_id = $1")
                .bind(guild as i64)
                .fetch_optional(&mut self.connection().await?)
                .await?,
        )
    }

    /// Makes the database refuse every new moderation action, as it would if its disk failed.
    pub async fn refuse_action_records(&self) -> Result<()> {
        sqlx::raw_sql(
            "CREATE FUNCTION refuse_actions() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN RAISE EXCEPTION 'the test refuses new actions'; END $$; \
             CREATE TRIGGER refuse_actions BEFORE INSERT ON guild_moderation_actions \
             FOR EACH ROW EXECUTE FUNCTION refuse_actions();",
        )
        .execute(&mut self.connection().await?)
        .await?;
        Ok(())
    }

    pub async fn save_preferences(&self, preferences: &GuildPreferences) -> Result<()> {
        self.app.save_preferences(preferences).await
    }
}

/// The settings a server has once its administrators have set it up: AI on, audit log in place.
pub fn set_up_preferences(ai_enabled: bool) -> GuildPreferences {
    let mut preferences = GuildPreferences::new(GuildId::new(GUILD));
    preferences.ai_enabled = ai_enabled;
    preferences.audit_log_channel_id = Some(ChannelId::new(AUDIT));
    preferences
}

/// The model's reply, as Chat Completions sends it: the JSON the bot asked for, in the message.
pub fn model_reply(users: Value) -> ResponseTemplate {
    let text = json!({"guild_id": GUILD.to_string(), "users": users}).to_string();
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "chatcmpl_test",
        "object": "chat.completion",
        "created": 0,
        "model": "test-model",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop",
        }],
    }))
}

/// One decision in the model's reply, with no deletions and no durations.
pub fn decision(user: u64, action: &str, reason: &str) -> Value {
    json!({
        "user_id": user.to_string(),
        "reason": reason,
        "action": action,
        "channels": [],
        "timeout_duration": 0,
        "ban_duration": 0,
    })
}

/// Polls `probe` until it yields a value, failing with `what` if that takes too long.
pub async fn eventually<T, Fut>(what: &str, mut probe: impl FnMut() -> Fut) -> T
where
    Fut: Future<Output = Option<T>>,
{
    tokio::time::timeout(TIMEOUT, async {
        loop {
            if let Some(value) = probe().await {
                return value;
            }
            tokio::time::sleep(POLL).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

fn set_setting(yaml: &str, key: &str, value: &str) -> String {
    let prefix = format!("{key}:");
    let mut found = false;
    let mut lines: Vec<String> = yaml
        .lines()
        .map(|line| {
            let trimmed = line.trim_start();
            match trimmed.strip_prefix(&prefix) {
                Some(_) => {
                    found = true;
                    format!("{}{prefix} {value}", &line[..line.len() - trimmed.len()])
                }
                None => line.to_owned(),
            }
        })
        .collect();
    assert!(found, "the configuration has no {key} setting");
    lines.push(String::new());
    lines.join("\n")
}

async fn mount_discord(server: &MockServer, gateway_url: &str) {
    let base = |name: &str| format!("/api/v10/{name}");
    // The single-shard start asks for the plain gateway, the autosharded one for the bot's gateway.
    for route in ["gateway", "gateway/bot"] {
        Mock::given(method("GET"))
            .and(path(base(route)))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": gateway_url,
                "shards": 1,
                "session_start_limit": {"total": 1000, "remaining": 1000, "reset_after": 0, "max_concurrency": 1},
            })))
            .mount(server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(base("oauth2/applications/@me")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": APPLICATION.to_string(),
            "name": "modcord-test",
            "description": "",
            "flags": 0,
            "bot_public": false,
            "bot_require_code_grant": false,
            "owner": discord::user(discord::OWNER, "owner", false),
            "verify_key": "00",
        })))
        .mount(server)
        .await;
    // Server details are read over HTTP, not from the gateway cache.
    let guild = standard_guild();
    for (route, body) in [
        (format!("guilds/{}", discord::GUILD), guild.clone()),
        (
            format!("guilds/{}/channels", discord::GUILD),
            guild["channels"].clone(),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(base(&route)))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }
    Mock::given(method("PUT"))
        .and(path(format!(
            "/api/v10/applications/{APPLICATION}/commands"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path(base("users/@me/channels")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": DM.to_string(),
            "type": 1,
            "last_message_id": null,
            "recipients": [discord::user(BOT, "modcord-test", true)],
        })))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"^/api/v10/channels/\d+/messages$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(discord::message(
            9_999,
            AUDIT,
            &discord::user(BOT, "modcord-test", true),
            "sent",
            Utc::now(),
        )))
        .mount(server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(r"^/api/v10/channels/\d+/messages/\d+$"))
        .respond_with(ResponseTemplate::new(204))
        .mount(server)
        .await;
    Mock::given(method("PATCH"))
        .and(path_regex(r"^/api/v10/guilds/\d+/members/\d+$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(discord::member(
            discord::ALICE,
            "Alice",
            &[],
            0,
        )))
        .mount(server)
        .await;
    Mock::given(method("PUT"))
        .and(path_regex(r"^/api/v10/guilds/\d+/bans/\d+$"))
        .respond_with(ResponseTemplate::new(204))
        .mount(server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(r"^/api/v10/guilds/\d+/bans/\d+$"))
        .respond_with(ResponseTemplate::new(204))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(base(&format!("channels/{}", discord::GENERAL))))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": discord::GENERAL.to_string(),
            "type": 0,
            "guild_id": discord::GUILD.to_string(),
            "name": "general",
            "position": 0,
            "permission_overwrites": [],
            "nsfw": false,
        })))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"^/api/v10/interactions/\d+/[^/]+/callback$"))
        .respond_with(ResponseTemplate::new(204))
        .mount(server)
        .await;
    Mock::given(method("PATCH"))
        .and(path_regex(
            r"^/api/v10/webhooks/\d+/[^/]+/messages/@original$",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(discord::message(
            9_998,
            GENERAL,
            &discord::user(BOT, "modcord-test", true),
            "edited",
            Utc::now(),
        )))
        .mount(server)
        .await;
    // Anything the bot asks for that a test did not set up fails loudly in the bot's log.
    Mock::given(any())
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "message": "Unknown resource in the test",
            "code": 0,
        })))
        .mount(server)
        .await;
}

/// The test server as the gateway describes it on connection.
fn standard_guild() -> Value {
    let moderator = discord::member(
        MODERATOR,
        "Moderator",
        &[MODERATOR_ROLE],
        discord::MANAGE_GUILD,
    );
    discord::guild(
        &[(MODERATOR_ROLE, "Moderators")],
        &[(GENERAL, "general"), (AUDIT, "audit-log")],
        vec![
            discord::member(discord::ALICE, "Alice", &[], 0),
            discord::member(discord::BOB, "Bob", &[], 0),
            discord::member(discord::CHARLIE, "Charlie", &[], 0),
            moderator,
        ],
    )
}
