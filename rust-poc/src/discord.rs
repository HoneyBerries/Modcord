//! Port of `discord/slashCommands/ModerationCommands.java` (308 lines) using poise/serenity.
//!
//! What JDA code does by hand and poise does declaratively:
//!  * `registerModerationCommands` (building SlashCommandData/SubcommandData/OptionData) -> `#[poise::command]` attrs
//!  * `onSlashCommandInteraction` name check + `switch (subcommand)` -> one fn per subcommand
//!  * `event.getOption("minutes", OptionMapping::getAsLong)` + null checks -> typed, required parameters
//!  * the 1..=40320 / 1..=365 range checks -> `#[min]/#[max]`, enforced by Discord *before* the bot sees it
//!    (the manual check is kept as defence in depth, as in Java)
//!  * try/catch around the switch -> the framework `on_error` hook (not shown)
use crate::{action::{ActionData, ActionType}, db::special_users::SpecialUsersRepository, ids::{GuildId, UserId}};
use chrono::Utc;
use poise::serenity_prelude::{self as serenity, Mentionable};
use uuid::Uuid;

const DEFAULT_REASON: &str = "No reason provided.";
const MAX_TIMEOUT_MINUTES: i64 = 40_320; // Discord hard limit: 28 days
const MAX_BAN_DAYS: i64 = 365;

/// Replaces the Java singletons (`SpecialUsersRepository.getInstance()`, `ActionHandler.getInstance()`, ...):
/// shared state is passed explicitly through the framework.
pub struct Data {
    pub special_users: SpecialUsersRepository,
    // pub actions: GuildModerationActionsRepository, pub handler: ActionHandler, ...
}
pub type Error = Box<dyn std::error::Error + Send + Sync>;
type Context<'a> = poise::Context<'a, Data, Error>;

/// Java `DiscordUtils.hasAnyModerationPermission`: Moderate/Kick/Ban Members or Administrator.
async fn has_any_moderation_permission(ctx: Context<'_>) -> Result<bool, Error> {
    let perms = ctx.author_member().await.and_then(|m| m.permissions).unwrap_or_default();
    let ok = perms.administrator() || perms.moderate_members() || perms.kick_members() || perms.ban_members();
    if !ok {
        ctx.send(poise::CreateReply::default().ephemeral(true)
            .content("You need moderation permissions to use this command.")).await?;
    }
    Ok(ok)
}

#[poise::command(
    slash_command, guild_only, check = "has_any_moderation_permission",
    subcommands("warn", "timeout", "kick", "ban", "unban"), subcommand_required
)]
pub async fn r#mod(_: Context<'_>) -> Result<(), Error> { Ok(()) }

/// Warn a user
#[poise::command(slash_command, guild_only)]
async fn warn(ctx: Context<'_>, #[description = "User to warn"] user: serenity::User,
              #[description = "Reason for the warning"] reason: Option<String>) -> Result<(), Error> {
    execute(ctx, user, ActionType::Warn, reason, 0, 0).await
}

/// Timeout a user
#[poise::command(slash_command, guild_only)]
async fn timeout(ctx: Context<'_>, #[description = "User to timeout"] user: serenity::User,
                 #[description = "Timeout duration in minutes (1-40320)"] #[min = 1] #[max = 40320] minutes: i64,
                 #[description = "Reason for the timeout"] reason: Option<String>) -> Result<(), Error> {
    if !(1..=MAX_TIMEOUT_MINUTES).contains(&minutes) {
        ctx.send(poise::CreateReply::default().ephemeral(true).content("Timeout duration must be between 1 and 40320 minutes.")).await?;
        return Ok(());
    }
    execute(ctx, user, ActionType::Timeout, reason, minutes * 60, 0).await
}

/// Kick a user
#[poise::command(slash_command, guild_only)]
async fn kick(ctx: Context<'_>, #[description = "User to kick"] user: serenity::User,
              #[description = "Reason for the kick"] reason: Option<String>) -> Result<(), Error> {
    execute(ctx, user, ActionType::Kick, reason, 0, 0).await
}

/// Ban a user
#[poise::command(slash_command, guild_only)]
async fn ban(ctx: Context<'_>, #[description = "User to ban"] user: serenity::User,
             #[description = "Ban duration in days (1-365)"] #[min = 1] #[max = 365] days: i64,
             #[description = "Reason for the ban"] reason: Option<String>) -> Result<(), Error> {
    if !(1..=MAX_BAN_DAYS).contains(&days) {
        ctx.send(poise::CreateReply::default().ephemeral(true).content("Ban duration must be between 1 and 365 days.")).await?;
        return Ok(());
    }
    execute(ctx, user, ActionType::Ban, reason, 0, days * 86_400).await
}

/// Unban a user
#[poise::command(slash_command, guild_only)]
async fn unban(ctx: Context<'_>, #[description = "User to unban"] user: serenity::User,
               #[description = "Reason for the unban"] reason: Option<String>) -> Result<(), Error> {
    execute(ctx, user, ActionType::Unban, reason, 0, 0).await
}

/// Java `executeAction` + `resolveModeratorIdentity`.
async fn execute(ctx: Context<'_>, target: serenity::User, action: ActionType, reason: Option<String>,
                 timeout_secs: i64, ban_secs: i64) -> Result<(), Error> {
    // Acknowledge immediately (Discord drops interactions not acked within 3s) — same as `event.deferReply(true)`.
    ctx.defer_ephemeral().await?;
    let guild_id = ctx.guild_id().ok_or("guild only")?;

    let author = UserId(ctx.author().id.get());
    let moderator_id = if ctx.data().special_users.is_special_user(author).await.unwrap_or(false) {
        UserId(ctx.cache().current_user().id.get()) // special users act as the bot
    } else { author };

    let data = ActionData {
        id: Uuid::new_v4(), timestamp: Utc::now(),
        guild_id: GuildId(guild_id.get()), user_id: UserId(target.id.get()), moderator_id,
        action, reason: reason.unwrap_or_else(|| DEFAULT_REASON.into()),
        timeout_duration: timeout_secs, ban_duration: ban_secs, deletions: vec![],
    };
    // repo.add_action(&data).await (log+continue on failure); let applied = handler.process_action(&data).await;
    let applied = true; // ActionHandler port is out of PoC scope
    let msg = if applied { format!("Applied **{}** to {}.", data.action, target.mention()) }
              else { format!("Failed to apply {} for {}.", data.action, target.mention()) };
    ctx.say(msg).await?; // after defer_ephemeral this is an ephemeral followup
    Ok(())
}
