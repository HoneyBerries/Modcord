//! The general commands: `/shutdown`, `/status`, `/debug`, `/help` and `/faq`.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use poise::{Command, CreateReply};
use serenity::builder::{CreateChannel, CreateEmbed};
use serenity::gateway::ConnectionStage;
use serenity::model::channel::{Channel, ChannelType, GuildChannel, Message};
use serenity::model::colour::Colour;
use serenity::model::id::{ChannelId, GuildId};
use serenity::model::permissions::Permissions;
use tracing::{error, info, warn};

use super::shared::{Context, allowed, is_special, reply};
use crate::app::App;
use crate::db::PoolStats;
use crate::discord::client::{Data, Error};
use crate::discord::content::chat_message;
use crate::discord::embeds;
use crate::model::GuildRules;
use crate::moderation::timed;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const BLUE: Colour = Colour::from_rgb(0, 0, 255);
const HELP_TITLE: &str = "📖 Modcord Bot Commands";
const NOT_A_SERVER: &str = "This command can only be used in servers!";
const NOT_ADMIN: &str = "You need administrator permissions to use this command";
const NO_RULES_FOUND: &str = "No rules found in the configured rules channel. Check channel ID, permissions, and channel content.";
const RULES_HEADING: &str = "**Current Guild Rules:**\n\n";
const RULES_MESSAGE_LIMIT: u8 = 100;
/// The most characters Discord accepts in one message's content.
const MESSAGE_CHARS: usize = 2000;
/// The most characters Discord accepts in one embed's description.
const EMBED_DESCRIPTION_CHARS: usize = 4096;
const WEEK_SECS: u64 = 7 * 24 * 60 * 60;
const DAY_SECS: u64 = 24 * 60 * 60;

pub(super) fn commands() -> Vec<Command<Data, Error>> {
    vec![shutdown(), status(), debug(), help(), faq()]
}

/// None of these commands has buttons, menus or modals.
pub(super) async fn interaction(
    _app: &Arc<App>,
    _ctx: &serenity::client::Context,
    _interaction: &serenity::model::application::Interaction,
) {
}

/// Gracefully shutdown the bot
#[poise::command(slash_command)]
pub(super) async fn shutdown(ctx: Context<'_>) -> Result<(), Error> {
    // The developer check reads the database, which can be slower than Discord's three-second limit.
    ctx.defer_ephemeral().await?;
    let app = &ctx.data().app;
    if !is_special(app, ctx.author().id).await {
        return reply(ctx, "You need developer permissions to use this command").await;
    }
    reply(ctx, "Shutting down bot...").await?;
    let location = ctx
        .guild_id()
        .map_or_else(|| "DM".to_owned(), |guild| guild.to_string());
    info!(user = %ctx.author().id, location, "Shutdown initiated");
    app.shutdown.cancel();
    Ok(())
}

/// Bot health and status monitoring
#[poise::command(
    slash_command,
    subcommands("health", "ping", "uptime", "guilds"),
    subcommand_required
)]
pub(super) async fn status(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Checks if the bot is healthy
#[poise::command(slash_command)]
pub(super) async fn health(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer_ephemeral().await?;
    let app = &ctx.data().app;
    let database_ok = app
        .db
        .ping()
        .await
        .inspect_err(|error| warn!("database health check failed: {error:#}"))
        .is_ok();
    let report = health_report(
        gateway(ctx)
            .await
            .is_some_and(|gateway| gateway.stage == ConnectionStage::Connected),
        database_ok,
        app.db.pool_stats(),
        app.llm.last_success(),
        app.llm.last_failure(),
    );
    reply(ctx, report).await
}

/// Checks the bot's ping
#[poise::command(slash_command)]
pub(super) async fn ping(ctx: Context<'_>) -> Result<(), Error> {
    let message = ping_message(gateway(ctx).await.as_ref());
    reply(ctx, message).await
}

/// Checks the bot's uptime
#[poise::command(slash_command)]
pub(super) async fn uptime(ctx: Context<'_>) -> Result<(), Error> {
    let running = (Utc::now() - ctx.data().app.started_at)
        .to_std()
        .unwrap_or_default();
    reply(ctx, uptime_message(running.as_secs())).await
}

/// Shows the number of guilds the bot is in
#[poise::command(slash_command)]
pub(super) async fn guilds(ctx: Context<'_>) -> Result<(), Error> {
    let count = ctx.serenity_context().cache.guild_count();
    reply(
        ctx,
        format!(":globe_with_meridians:  Bot is in **{count}** guild(s)"),
    )
    .await
}

/// Debug and admin commands
#[poise::command(
    slash_command,
    subcommands("refresh_rules", "show_rules", "purge"),
    subcommand_required
)]
pub(super) async fn debug(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Refreshes the rules from the configured channel
#[poise::command(slash_command, rename = "refresh-rules")]
pub(super) async fn refresh_rules(ctx: Context<'_>) -> Result<(), Error> {
    let Some(guild) = acknowledge_as_admin(ctx).await? else {
        return Ok(());
    };
    let message = match refresh_from_channel(ctx, guild).await {
        Ok(Some(GuildRules {
            rules_text: Some(_),
            ..
        })) => "Rules refreshed successfully!",
        Ok(_) => NO_RULES_FOUND,
        Err(error) => {
            error!(guild = %guild, "error refreshing rules: {error:#}");
            "Failed to refresh rules"
        }
    };
    reply(ctx, message).await
}

/// Shows the current rules
#[poise::command(slash_command, rename = "show-rules")]
pub(super) async fn show_rules(ctx: Context<'_>) -> Result<(), Error> {
    let Some(guild) = acknowledge_as_admin(ctx).await? else {
        return Ok(());
    };
    let rules = match current_rules(ctx, guild).await {
        Ok(Some(text)) => format!("{RULES_HEADING}{text}"),
        Ok(None) => return reply(ctx, "No rules are currently configured for this guild.").await,
        Err(error) => {
            error!(guild = %guild, "error showing rules: {error:#}");
            return reply(ctx, "Failed to retrieve rules").await;
        }
    };
    for piece in split_message(&rules, MESSAGE_CHARS) {
        reply(ctx, piece).await?;
    }
    Ok(())
}

/// Deletes and recreates a channel
#[poise::command(slash_command)]
pub(super) async fn purge(
    ctx: Context<'_>,
    #[description = "Channel to delete and recreate"] channel: ChannelId,
) -> Result<(), Error> {
    let Some(guild) = acknowledge_as_admin(ctx).await? else {
        return Ok(());
    };
    let sctx = ctx.serenity_context();
    let limit = ctx.data().app.config.moderation.discord_request_timeout;
    let target = match timed(limit, sctx.http.get_channel(channel)).await {
        Ok(Channel::Guild(target))
            if target.guild_id == guild && target.kind == ChannelType::Text =>
        {
            target
        }
        Ok(_) => return reply(ctx, "Please specify a valid text channel").await,
        Err(error) => {
            error!(guild = %guild, channel = %channel, "could not read the channel to purge: {error}");
            return reply(ctx, "Failed to purge channel").await;
        }
    };

    // The replacement is created first. If that fails, nothing is deleted, so nothing is lost.
    let replacement = match guild
        .create_channel(&sctx.http, replacement_for(&target))
        .await
    {
        Ok(replacement) => replacement,
        Err(error) => {
            error!(guild = %guild, channel = %target.id, "could not create the replacement channel, so the channel is not purged: {error}");
            return reply(
                ctx,
                format!(
                    "<#{}> was not purged: its replacement could not be created ({error}). Check that the bot may manage channels. Nothing was deleted.",
                    target.id
                ),
            )
            .await;
        }
    };
    if let Err(error) = target.id.delete(&sctx.http).await {
        error!(guild = %guild, channel = %target.id, "could not delete the channel to purge it: {error}");
        // Removes the replacement again, so that the server is left as it was.
        if let Err(cleanup) = replacement.id.delete(&sctx.http).await {
            error!(guild = %guild, channel = %replacement.id, "could not remove the unused replacement channel: {cleanup}");
        }
        return reply(
            ctx,
            format!(
                "<#{}> was not purged: it could not be deleted ({error}). Nothing was changed.",
                target.id
            ),
        )
        .await;
    }
    info!(guild = %guild, channel = %target.name, "purged a channel");
    reply(
        ctx,
        format!(
            "Purged #{}. The replacement is <#{}>.",
            target.name, replacement.id
        ),
    )
    .await
}

/// Lists all available bot commands and their descriptions
#[poise::command(slash_command)]
pub(super) async fn help(ctx: Context<'_>) -> Result<(), Error> {
    let pages = help_pages(&ctx.framework().options.commands);
    let mut message = CreateReply::default().ephemeral(true);
    for (index, description) in pages.into_iter().enumerate() {
        let embed = CreateEmbed::new().colour(BLUE).description(description);
        let embed = if index == 0 {
            embed.title(HELP_TITLE)
        } else {
            embed
        };
        message = message.embed(embed);
    }
    ctx.send(message).await?;
    Ok(())
}

/// What Modcord does and how to get started
#[poise::command(slash_command, interaction_context = "Guild")]
pub(super) async fn faq(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer_ephemeral().await?;
    let Some(guild) = ctx.guild_id() else {
        return reply(ctx, "This command only works in a server.").await;
    };
    let preferences = ctx.data().app.preferences(guild).await?;
    let welcome = embeds::welcome(
        preferences.rules_channel_id,
        preferences.audit_log_channel_id,
    );
    ctx.send(CreateReply::default().embed(welcome).ephemeral(true))
        .await?;
    Ok(())
}

/// The checks every `/debug` subcommand makes, in the order Discord needs them: the interaction is
/// acknowledged first, then the server and the permission are checked. Returns the server when the
/// user may go on, and otherwise has already answered.
async fn acknowledge_as_admin(ctx: Context<'_>) -> Result<Option<GuildId>, Error> {
    ctx.defer_ephemeral().await?;
    let Some(guild) = ctx.guild_id() else {
        reply(ctx, NOT_A_SERVER).await?;
        return Ok(None);
    };
    if !allowed(ctx, Permissions::MANAGE_GUILD).await {
        reply(ctx, NOT_ADMIN).await?;
        return Ok(None);
    }
    Ok(Some(guild))
}

/// The rules stored for the server, or else the ones found in its rules channel now.
async fn current_rules(ctx: Context<'_>, guild: GuildId) -> Result<Option<String>, Error> {
    let stored = ctx
        .data()
        .app
        .db
        .guild_rules(guild)
        .await?
        .and_then(|rules| rules.rules_text)
        .filter(|text| !text.trim().is_empty());
    if stored.is_some() {
        return Ok(stored);
    }
    Ok(refresh_from_channel(ctx, guild)
        .await?
        .and_then(|rules| rules.rules_text))
}

/// Reads the rules channel and stores what it holds, as the scheduled rules refresh does. Without a
/// rules channel, the stored rules are returned unchanged. Rules that come back blank are returned
/// without their text and not stored, so the previous rules are kept in the database.
async fn refresh_from_channel(
    ctx: Context<'_>,
    guild: GuildId,
) -> Result<Option<GuildRules>, Error> {
    let app = &ctx.data().app;
    let stored = app.db.guild_rules(guild).await?;
    let channel = match stored.as_ref().and_then(|rules| rules.rules_channel_id) {
        Some(channel) => Some(channel),
        None => app.preferences(guild).await?.rules_channel_id,
    };
    let Some(channel) = channel else {
        return Ok(stored);
    };

    let rules = GuildRules {
        guild_id: guild,
        rules_channel_id: Some(channel),
        rules_text: read_rules_channel(ctx, guild, channel)
            .await
            .filter(|text| !text.trim().is_empty()),
    };
    if rules.rules_text.is_some() {
        app.db.save_guild_rules(&rules).await?;
    }
    Ok(Some(rules))
}

/// The text of the last messages of a text channel of `guild`, as the model reads them. `None` when the
/// channel is not a text channel of that server or cannot be read; the reason is logged.
async fn read_rules_channel(
    ctx: Context<'_>,
    guild: GuildId,
    channel: ChannelId,
) -> Option<String> {
    let sctx = ctx.serenity_context();
    let limit = ctx.data().app.config.moderation.discord_request_timeout;
    match timed(limit, sctx.http.get_channel(channel)).await {
        Ok(Channel::Guild(details))
            if details.guild_id == guild && details.kind == ChannelType::Text => {}
        Ok(_) => return None,
        Err(error) => {
            warn!(guild = %guild, channel = %channel, "could not read the rules channel: {error}");
            return None;
        }
    }
    match timed(
        limit,
        sctx.http
            .get_messages(channel, None, Some(RULES_MESSAGE_LIMIT)),
    )
    .await
    {
        Ok(messages) => Some(rules_text(ctx, guild, &messages)),
        Err(error) => {
            warn!(guild = %guild, channel = %channel, "could not read the rules messages: {error}");
            None
        }
    }
}

/// The messages as the model reads them: oldest first, each with its text and embeds, blank ones left out.
fn rules_text(ctx: Context<'_>, guild: GuildId, newest_first: &[Message]) -> String {
    let server = ctx.serenity_context().cache.guild(guild);
    newest_first
        .iter()
        .rev()
        .map(|message| chat_message(message, &server.as_deref()).content)
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The replacement for a purged channel: the same name, position, topic, category, permissions, NSFW
/// flag and slow mode. Only the name, position and topic were kept before.
fn replacement_for(channel: &GuildChannel) -> CreateChannel<'static> {
    let mut replacement = CreateChannel::new(channel.name.clone())
        .kind(ChannelType::Text)
        .position(channel.position)
        .nsfw(channel.nsfw)
        .permissions(channel.permission_overwrites.clone());
    if let Some(topic) = &channel.topic {
        replacement = replacement.topic(topic.clone());
    }
    if let Some(category) = channel.parent_id {
        replacement = replacement.category(category);
    }
    if let Some(seconds) = channel.rate_limit_per_user {
        replacement = replacement.rate_limit_per_user(seconds);
    }
    replacement
}

/// This shard's connection, as the gateway reports it.
struct Gateway {
    stage: ConnectionStage,
    latency: Option<Duration>,
}

/// The gateway state of the shard that served the interaction. `None` if that shard is not running.
async fn gateway(ctx: Context<'_>) -> Option<Gateway> {
    let manager = ctx.framework().shard_manager;
    let runners = manager.runners.lock().await;
    runners
        .get(&ctx.serenity_context().shard_id)
        .map(|runner| Gateway {
            stage: runner.stage,
            latency: runner.latency,
        })
}

fn health_report(
    connected: bool,
    database_ok: bool,
    pool: PoolStats,
    last_success: Option<DateTime<Utc>>,
    last_failure: Option<DateTime<Utc>>,
) -> String {
    let (bot_icon, bot_status) = if connected {
        (":robot:", "Operational")
    } else {
        (":x:", "Not Connected")
    };
    let (database_icon, database_status) = if database_ok {
        (":floppy_disk:", "Connected & Healthy")
    } else {
        (":x:", "Broken or Unreachable")
    };
    let pool_icon = if pool_is_strained(pool) {
        ":warning:"
    } else {
        ":bar_chart:"
    };
    let failing = inference_failing(last_success, last_failure);
    let (inference_icon, inference_status) = if failing {
        (":warning:", "Last call failed")
    } else {
        (":white_check_mark:", "OK")
    };

    format!(
        "{bot_icon}  **Bot Status:** {bot_status}\n\n\
         :label:  **Version:** {VERSION}\n\n\
         {database_icon}  **Database Status:** {database_status}\n\
         {pool_icon}  **DB Pool:** {} active, {} idle, {}/{} total, {} waiting\n\
         \n\
         {inference_icon}  **AI Inference:** {inference_status}\n\
         Last success: {} | Last failure: {}\n",
        pool.active,
        pool.idle,
        pool.total,
        pool.max,
        pool.waiting,
        relative_time(last_success),
        relative_time(last_failure),
    )
}

/// Whether the pool has callers waiting for a connection or has no connection left to hand out.
fn pool_is_strained(pool: PoolStats) -> bool {
    pool.waiting > 0 || pool.active >= pool.max
}

/// Whether the last inference call failed, rather than one that succeeded since.
fn inference_failing(
    last_success: Option<DateTime<Utc>>,
    last_failure: Option<DateTime<Utc>>,
) -> bool {
    last_failure.is_some_and(|failure| last_success.is_none_or(|success| failure > success))
}

/// A Discord timestamp that shows how long ago `time` was, or "never".
fn relative_time(time: Option<DateTime<Utc>>) -> String {
    time.map_or_else(
        || "never".to_owned(),
        |time| format!("<t:{}:R>", time.timestamp()),
    )
}

fn ping_message(gateway: Option<&Gateway>) -> String {
    let latency = match gateway {
        Some(Gateway {
            latency: Some(latency),
            ..
        }) => format!("{}ms", latency.as_millis()),
        Some(Gateway { latency: None, .. }) => "not measured yet".to_owned(),
        None => "unavailable".to_owned(),
    };
    format!(":ping_pong:  Pong! Gateway ping: {latency}")
}

fn uptime_message(running_secs: u64) -> String {
    let weeks = running_secs / WEEK_SECS;
    let days = running_secs / DAY_SECS % 7;
    let hours = running_secs / 3_600 % 24;
    let minutes = running_secs / 60 % 60;
    let seconds = running_secs % 60;
    format!(
        ":alarm_clock:  Bot uptime: {weeks} weeks, {days} days, {hours} hours, {minutes} minutes, {seconds} seconds\n\
         :label:  **Version:** {VERSION}"
    )
}

/// The help text as pages for embeds. Each command is a block that is never split across pages.
fn help_pages(commands: &[Command<Data, Error>]) -> Vec<String> {
    let blocks: Vec<String> = commands.iter().map(command_block).collect();
    pack(&blocks, EMBED_DESCRIPTION_CHARS)
}

fn command_block(command: &Command<Data, Error>) -> String {
    let mut block = format!(
        "**`/{}`** — {}\n",
        command.name,
        command.description.as_deref().unwrap_or_default()
    );
    for subcommand in &command.subcommands {
        block.push_str(&format!(
            "  ↳ `{}` — {}\n",
            subcommand.name,
            subcommand.description.as_deref().unwrap_or_default()
        ));
    }
    block.push('\n');
    block
}

/// Joins whole blocks into pages of at most `limit` characters.
fn pack(blocks: &[String], limit: usize) -> Vec<String> {
    let mut pages = Vec::new();
    let mut page = String::new();
    for block in blocks {
        if !page.is_empty() && page.chars().count() + block.chars().count() > limit {
            pages.push(std::mem::take(&mut page));
        }
        page.push_str(block);
    }
    if !page.is_empty() {
        pages.push(page);
    }
    pages
}

/// Cuts `text` into pieces of at most `limit` characters, preferring to end a piece at a line break.
/// Line breaks that end a piece are dropped, so the pieces read as the text did.
fn split_message(text: &str, limit: usize) -> Vec<&str> {
    let limit = limit.max(1);
    let mut pieces = Vec::new();
    let mut rest = text;
    while rest.chars().count() > limit {
        // One character past the limit is searched too, because a line break there still ends a piece
        // that fits.
        let reach = char_index(rest, limit + 1);
        let cut = match rest[..reach].rfind('\n') {
            Some(newline) if newline > 0 => newline,
            _ => char_index(rest, limit),
        };
        let (piece, tail) = rest.split_at(cut);
        pieces.push(piece);
        rest = tail.trim_start_matches('\n');
    }
    if !rest.is_empty() {
        pieces.push(rest);
    }
    pieces
}

/// The byte index of the character at `position`, or the length of `text` when it is shorter.
fn char_index(text: &str, position: usize) -> usize {
    text.char_indices()
        .nth(position)
        .map_or(text.len(), |(index, _)| index)
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    const GATEWAY_CONNECTED: Gateway = Gateway {
        stage: ConnectionStage::Connected,
        latency: Some(Duration::from_millis(42)),
    };

    fn names_of(commands: &[poise::serenity_prelude::CreateCommand]) -> Vec<String> {
        commands
            .iter()
            .map(|command| {
                serde_json::to_value(command).expect("a command serializes")["name"]
                    .as_str()
                    .expect("a command has a name")
                    .to_owned()
            })
            .collect()
    }

    fn payloads() -> Vec<Value> {
        let commands = commands();
        poise::builtins::create_application_commands(&commands)
            .iter()
            .map(|command| serde_json::to_value(command).expect("a command serializes"))
            .collect()
    }

    fn find<'a>(payloads: &'a [Value], name: &str) -> &'a Value {
        payloads
            .iter()
            .find(|payload| payload["name"] == name)
            .unwrap_or_else(|| panic!("no /{name} command"))
    }

    fn option_names(payload: &Value) -> Vec<&str> {
        payload["options"]
            .as_array()
            .map(|options| {
                options
                    .iter()
                    .filter_map(|option| option["name"].as_str())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn name_is_valid(name: &str) -> bool {
        (1..=32).contains(&name.chars().count())
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    }

    fn description_is_valid(description: &str) -> bool {
        (1..=100).contains(&description.chars().count())
    }

    /// Checks one command or option, and everything nested in it, against Discord's limits.
    fn check_limits(value: &Value) {
        let name = value["name"].as_str().expect("every option has a name");
        assert!(name_is_valid(name), "invalid name {name:?}");
        let description = value["description"]
            .as_str()
            .expect("every option has a description");
        assert!(
            description_is_valid(description),
            "invalid description for {name}: {description:?}"
        );
        for nested in value["options"].as_array().into_iter().flatten() {
            check_limits(nested);
        }
    }

    #[test]
    fn the_general_commands_are_registered_under_their_java_names() {
        let names: Vec<String> = commands()
            .iter()
            .map(|command| command.name.to_string())
            .collect();
        assert_eq!(names, ["shutdown", "status", "debug", "help", "faq"]);
        let status = status();
        let debug = debug();
        let status_subs: Vec<&str> = status.subcommands.iter().map(|c| c.name.as_ref()).collect();
        let debug_subs: Vec<&str> = debug.subcommands.iter().map(|c| c.name.as_ref()).collect();
        assert_eq!(status_subs, ["health", "ping", "uptime", "guilds"]);
        assert_eq!(debug_subs, ["refresh-rules", "show-rules", "purge"]);
    }

    #[test]
    fn every_name_and_description_is_within_discords_limits() {
        for payload in payloads() {
            check_limits(&payload);
        }
    }

    #[test]
    fn the_payloads_match_the_java_descriptions_and_options() {
        let payloads = payloads();
        assert_eq!(
            find(&payloads, "shutdown")["description"],
            "Gracefully shutdown the bot"
        );
        assert_eq!(
            find(&payloads, "status")["description"],
            "Bot health and status monitoring"
        );
        assert_eq!(
            find(&payloads, "debug")["description"],
            "Debug and admin commands"
        );
        assert_eq!(
            find(&payloads, "help")["description"],
            "Lists all available bot commands and their descriptions"
        );
        assert_eq!(
            find(&payloads, "faq")["description"],
            "What Modcord does and how to get started"
        );
        assert_eq!(
            option_names(find(&payloads, "status")),
            ["health", "ping", "uptime", "guilds"]
        );
        assert_eq!(
            option_names(find(&payloads, "debug")),
            ["refresh-rules", "show-rules", "purge"]
        );
        let purge = find(&payloads, "debug")["options"]
            .as_array()
            .and_then(|options| options.iter().find(|option| option["name"] == "purge"))
            .expect("debug has a purge subcommand");
        let channel = &purge["options"][0];
        assert_eq!(channel["name"], "channel");
        assert_eq!(channel["description"], "Channel to delete and recreate");
        assert_eq!(channel["type"], 7, "the option is a channel");
        assert_eq!(channel["required"], true);
    }

    #[test]
    fn faq_is_only_offered_in_servers() {
        let payloads = payloads();
        let faq = find(&payloads, "faq");
        assert_eq!(faq["contexts"], serde_json::json!([0]));
    }

    #[test]
    fn command_names_in_the_payload_are_the_registered_ones() {
        let commands = commands();
        let names = names_of(&poise::builtins::create_application_commands(&commands));
        assert_eq!(names, ["shutdown", "status", "debug", "help", "faq"]);
    }

    #[test]
    fn the_help_pages_fit_in_embeds_and_list_every_command() {
        let commands = commands();
        let pages = help_pages(&commands);
        assert!(
            pages
                .iter()
                .all(|page| page.chars().count() <= EMBED_DESCRIPTION_CHARS)
        );
        let text = pages.concat();
        for command in &commands {
            assert!(text.contains(&format!("**`/{}`**", command.name)));
        }
        assert!(
            text.contains(
                "  ↳ `refresh-rules` — Refreshes the rules from the configured channel\n"
            )
        );
    }

    #[test]
    fn a_command_block_lists_its_subcommands_under_it() {
        let block = command_block(&debug());
        assert!(block.starts_with("**`/debug`** — Debug and admin commands\n"));
        assert!(block.contains("  ↳ `show-rules` — Shows the current rules\n"));
        assert!(block.ends_with("\n\n"));
    }

    #[test]
    fn pages_are_filled_with_whole_blocks() {
        let blocks = ["a\n".to_owned(), "a\n".to_owned(), "a\n".to_owned()];
        assert_eq!(pack(&blocks, 4), ["a\na\n", "a\n"]);
        assert!(pack(&[], 4).is_empty());
    }

    #[test]
    fn messages_are_cut_at_line_breaks_when_possible() {
        assert_eq!(split_message("short", 10), ["short"]);
        assert_eq!(split_message("aaa\nbbb\nccc", 7), ["aaa\nbbb", "ccc"]);
        assert_eq!(split_message("aaaa\n", 4), ["aaaa"]);
    }

    #[test]
    fn messages_without_line_breaks_are_cut_on_character_boundaries() {
        assert_eq!(split_message("ééééé", 2), ["éé", "éé", "é"]);
        let long = "x".repeat(4500);
        let pieces = split_message(&long, MESSAGE_CHARS);
        assert_eq!(pieces.len(), 3);
        assert_eq!(pieces.concat(), long);
        assert!(
            pieces
                .iter()
                .all(|piece| piece.chars().count() <= MESSAGE_CHARS)
        );
    }

    #[test]
    fn every_piece_of_a_long_message_fits_discords_limit() {
        let text: String = (0..400)
            .map(|line| format!("rule {line} is here\n"))
            .collect();
        let pieces = split_message(&text, MESSAGE_CHARS);
        assert!(pieces.len() > 1);
        assert!(
            pieces
                .iter()
                .all(|piece| piece.chars().count() <= MESSAGE_CHARS)
        );
        assert!(pieces.iter().all(|piece| !piece.starts_with('\n')));
    }

    #[test]
    fn uptime_is_counted_in_weeks_days_hours_minutes_and_seconds() {
        let secs = WEEK_SECS + 2 * DAY_SECS + 3 * 3_600 + 4 * 60 + 5;
        let message = uptime_message(secs);
        assert!(message.starts_with(
            ":alarm_clock:  Bot uptime: 1 weeks, 2 days, 3 hours, 4 minutes, 5 seconds\n"
        ));
        assert!(message.ends_with(&format!(":label:  **Version:** {VERSION}")));
        assert!(
            uptime_message(0)
                .contains("Bot uptime: 0 weeks, 0 days, 0 hours, 0 minutes, 0 seconds")
        );
    }

    #[test]
    fn ping_reports_the_latency_of_this_shard() {
        assert_eq!(
            ping_message(Some(&GATEWAY_CONNECTED)),
            ":ping_pong:  Pong! Gateway ping: 42ms"
        );
        let unmeasured = Gateway {
            stage: ConnectionStage::Connected,
            latency: None,
        };
        assert!(ping_message(Some(&unmeasured)).ends_with("not measured yet"));
        assert!(ping_message(None).ends_with("unavailable"));
    }

    #[test]
    fn a_pool_is_strained_when_callers_wait_or_every_connection_is_busy() {
        let idle = PoolStats {
            active: 1,
            idle: 9,
            total: 10,
            max: 10,
            waiting: 0,
        };
        assert!(!pool_is_strained(idle));
        assert!(pool_is_strained(PoolStats { waiting: 2, ..idle }));
        assert!(pool_is_strained(PoolStats {
            active: 10,
            idle: 0,
            ..idle
        }));
    }

    #[test]
    fn inference_is_failing_only_when_the_last_call_failed() {
        let earlier = DateTime::<Utc>::from_timestamp(1_000, 0).expect("valid");
        let later = DateTime::<Utc>::from_timestamp(2_000, 0).expect("valid");
        assert!(!inference_failing(None, None));
        assert!(inference_failing(None, Some(earlier)));
        assert!(!inference_failing(Some(earlier), None));
        assert!(inference_failing(Some(earlier), Some(later)));
        assert!(!inference_failing(Some(later), Some(earlier)));
    }

    #[test]
    fn times_are_shown_as_discord_relative_timestamps() {
        let time = DateTime::<Utc>::from_timestamp(1_700_000_000, 0).expect("valid");
        assert_eq!(relative_time(Some(time)), "<t:1700000000:R>");
        assert_eq!(relative_time(None), "never");
    }

    #[test]
    fn the_health_report_names_each_part_of_the_bot() {
        let pool = PoolStats {
            active: 2,
            idle: 8,
            total: 10,
            max: 10,
            waiting: 0,
        };
        let healthy = health_report(true, true, pool, None, None);
        assert!(healthy.starts_with(":robot:  **Bot Status:** Operational\n\n"));
        assert!(healthy.contains(":floppy_disk:  **Database Status:** Connected & Healthy\n"));
        assert!(
            healthy
                .contains(":bar_chart:  **DB Pool:** 2 active, 8 idle, 10/10 total, 0 waiting\n")
        );
        assert!(healthy.contains(":white_check_mark:  **AI Inference:** OK\n"));
        assert!(healthy.contains("Last success: never | Last failure: never\n"));

        let broken = health_report(false, false, pool, None, None);
        assert!(broken.starts_with(":x:  **Bot Status:** Not Connected\n\n"));
        assert!(broken.contains(":x:  **Database Status:** Broken or Unreachable\n"));
    }
}
