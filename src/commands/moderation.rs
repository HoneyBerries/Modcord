//! `/mod`, `/action` and `/rollback`: manual moderation, browsing the stored actions, and undoing them.
//!
//! Every action is written to the database before Discord is asked to carry it out, so a moderator
//! never gets a ban that the bot cannot later lift. Action ids come from the command and are checked
//! against the server the command was sent from.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use poise::{Command, CreateReply};
use serenity::builder::CreateEmbed;
use serenity::client::Context as SerenityContext;
use serenity::model::application::Interaction;
use serenity::model::id::{GuildId, RoleId, UserId};
use serenity::model::permissions::Permissions;
use serenity::model::user::User;
use tracing::{error, warn};
use uuid::Uuid;

use super::shared::{self, Context};
use crate::app::App;
use crate::discord::client::{Data, Error};
use crate::discord::embeds;
use crate::model::{Action, ActionType};
use crate::moderation::execute;
use crate::moderation::rollback;
use crate::moderation::{error_code, timed};

const MODERATION_PERMISSIONS: Permissions = Permissions::MODERATE_MEMBERS
    .union(Permissions::KICK_MEMBERS)
    .union(Permissions::BAN_MEMBERS);

const DEFAULT_REASON: &str = "No reason provided.";
const MAX_TIMEOUT_MINUTES: i64 = 40_320;
const MAX_BAN_DAYS: i64 = 365;
const SECONDS_PER_MINUTE: i64 = 60;
const SECONDS_PER_DAY: i64 = 86_400;
const DEFAULT_LIST_LIMIT: i64 = 5;
/// Each listed action costs a user lookup and a message, so the list stays short.
const MAX_LIST_LIMIT: u32 = 25;

/// Discord's code for "that user is not a member of this server".
const UNKNOWN_MEMBER: isize = 10_007;

pub(super) fn commands() -> Vec<Command<Data, Error>> {
    vec![mod_root(), action_root(), rollback_root()]
}

/// Nothing to do: these commands have no buttons, menus or autocomplete.
pub(super) async fn interaction(
    _app: &Arc<App>,
    _ctx: &SerenityContext,
    _interaction: &Interaction,
) {
}

#[poise::command(
    slash_command,
    rename = "mod",
    subcommands("mod_warn", "mod_timeout", "mod_kick", "mod_ban", "mod_unban")
)]
/// Manual moderation commands
async fn mod_root(ctx: Context<'_>) -> Result<(), Error> {
    shared::reply(ctx, "Please specify a moderation action.").await
}

#[poise::command(slash_command, rename = "warn")]
/// Warn a user
async fn mod_warn(
    ctx: Context<'_>,
    #[description = "User to warn"] user: User,
    #[description = "Reason for the warning"] reason: Option<String>,
) -> Result<(), Error> {
    let Some(guild) = moderator_guild(ctx).await? else {
        return Ok(());
    };
    act(ctx, guild, &user, ActionType::Warn, reason, 0, 0).await
}

#[poise::command(slash_command, rename = "timeout")]
/// Timeout a user
async fn mod_timeout(
    ctx: Context<'_>,
    #[description = "User to timeout"] user: User,
    #[description = "Timeout duration in minutes (1-40320)"] minutes: i64,
    #[description = "Reason for the timeout"] reason: Option<String>,
) -> Result<(), Error> {
    let Some(guild) = moderator_guild(ctx).await? else {
        return Ok(());
    };
    let Some(seconds) = timeout_seconds(minutes) else {
        shared::reply(ctx, "Timeout duration must be between 1 and 40320 minutes.").await?;
        return Ok(());
    };
    act(ctx, guild, &user, ActionType::Timeout, reason, seconds, 0).await
}

#[poise::command(slash_command, rename = "kick")]
/// Kick a user
async fn mod_kick(
    ctx: Context<'_>,
    #[description = "User to kick"] user: User,
    #[description = "Reason for the kick"] reason: Option<String>,
) -> Result<(), Error> {
    let Some(guild) = moderator_guild(ctx).await? else {
        return Ok(());
    };
    act(ctx, guild, &user, ActionType::Kick, reason, 0, 0).await
}

#[poise::command(slash_command, rename = "ban")]
/// Ban a user
async fn mod_ban(
    ctx: Context<'_>,
    #[description = "User to ban"] user: User,
    #[description = "Ban duration in days (1-365)"] days: i64,
    #[description = "Reason for the ban"] reason: Option<String>,
) -> Result<(), Error> {
    let Some(guild) = moderator_guild(ctx).await? else {
        return Ok(());
    };
    let Some(seconds) = ban_seconds(days) else {
        shared::reply(ctx, "Ban duration must be between 1 and 365 days.").await?;
        return Ok(());
    };
    act(ctx, guild, &user, ActionType::Ban, reason, 0, seconds).await
}

#[poise::command(slash_command, rename = "unban")]
/// Unban a user
async fn mod_unban(
    ctx: Context<'_>,
    #[description = "User to unban"] user: User,
    #[description = "Reason for the unban"] reason: Option<String>,
) -> Result<(), Error> {
    let Some(guild) = moderator_guild(ctx).await? else {
        return Ok(());
    };
    act(ctx, guild, &user, ActionType::Unban, reason, 0, 0).await
}

#[poise::command(
    slash_command,
    rename = "action",
    subcommands("action_list", "action_user", "action_get")
)]
/// Browse moderation actions
async fn action_root(ctx: Context<'_>) -> Result<(), Error> {
    shared::reply(ctx, "Please specify a subcommand.").await
}

#[poise::command(slash_command, rename = "list")]
/// List recent active moderation actions
async fn action_list(
    ctx: Context<'_>,
    #[description = "Number of recent actions to show (default: 5)"] limit: Option<i64>,
) -> Result<(), Error> {
    let Some(guild) = administrator_guild(ctx, BROWSE_DENIED).await? else {
        return Ok(());
    };
    let Some(limit) = list_limit(limit) else {
        shared::reply(ctx, "Limit must be a positive number.").await?;
        return Ok(());
    };
    let app = Arc::clone(&ctx.data().app);
    let actions = app.db.recent_actions(guild, limit).await?;
    if actions.is_empty() {
        shared::reply(
            ctx,
            "No recent active moderation actions found for this server.",
        )
        .await?;
        return Ok(());
    }
    shared::reply(ctx, "Recent active moderation actions:").await?;
    for action in &actions {
        if let Some(user) = fetch_user(ctx, action.user_id).await {
            send_embed(ctx, embeds::action_embed(action, &user.face())).await?;
        }
    }
    Ok(())
}

#[poise::command(slash_command, rename = "user")]
/// List all actions for a specific user
async fn action_user(
    ctx: Context<'_>,
    #[description = "User to look up"] user: User,
) -> Result<(), Error> {
    let Some(guild) = administrator_guild(ctx, BROWSE_DENIED).await? else {
        return Ok(());
    };
    let app = Arc::clone(&ctx.data().app);
    let actions = app.db.actions_for_member(guild, user.id).await?;
    if actions.is_empty() {
        shared::reply(ctx, "No actions found for that user.").await?;
        return Ok(());
    }
    shared::reply(ctx, format!("Moderation actions for <@{}>:", user.id)).await?;
    let avatar = user.face();
    for action in &actions {
        send_embed(ctx, embeds::action_embed(action, &avatar)).await?;
    }
    Ok(())
}

#[poise::command(slash_command, rename = "get")]
/// Retrieve a specific moderation action by ID
async fn action_get(
    ctx: Context<'_>,
    #[description = "UUID of the action"] action_id: String,
) -> Result<(), Error> {
    let Some(guild) = administrator_guild(ctx, BROWSE_DENIED).await? else {
        return Ok(());
    };
    let id = match parse_action_id(&action_id) {
        Ok(id) => id,
        Err(error) => {
            shared::reply(ctx, error.message()).await?;
            return Ok(());
        }
    };
    let app = Arc::clone(&ctx.data().app);
    let Some(action) = app.db.action(id).await? else {
        shared::reply(ctx, format!("Action `{id}` not found.")).await?;
        return Ok(());
    };
    if action.guild_id != guild {
        shared::reply(ctx, format!("Action `{id}` does not belong to this guild.")).await?;
        return Ok(());
    }
    let Some(user) = fetch_user(ctx, action.user_id).await else {
        shared::reply(ctx, format!("Could not resolve user for action `{id}`.")).await?;
        return Ok(());
    };
    send_embed(ctx, embeds::action_embed(&action, &user.face())).await
}

#[poise::command(slash_command, rename = "rollback", subcommands("rollback_action"))]
/// Undo a previously applied moderation action
async fn rollback_root(ctx: Context<'_>) -> Result<(), Error> {
    shared::reply(ctx, "Please specify a subcommand.").await
}

#[poise::command(slash_command, rename = "action")]
/// Reverse a specific moderation action by its ID
async fn rollback_action(
    ctx: Context<'_>,
    #[description = "UUID of the action to roll back"] action_id: String,
    #[description = "Reason for the rollback"] reason: Option<String>,
) -> Result<(), Error> {
    let Some(guild) = administrator_guild(ctx, ROLLBACK_DENIED).await? else {
        return Ok(());
    };
    let id = match parse_action_id(&action_id) {
        Ok(id) => id,
        Err(error) => {
            shared::reply(ctx, error.message()).await?;
            return Ok(());
        }
    };
    let reason = reason.unwrap_or_else(|| DEFAULT_REASON.to_owned());
    let app = Arc::clone(&ctx.data().app);
    let Some(action) = app.db.action(id).await? else {
        shared::reply(ctx, format!("Action `{id}` not found in the database.")).await?;
        return Ok(());
    };
    if action.guild_id != guild {
        shared::reply(ctx, format!("Action `{id}` does not belong to this guild.")).await?;
        return Ok(());
    }

    let serenity = ctx.serenity_context();
    if !rollback::rollback(&app, serenity, guild, id, &reason).await? {
        shared::reply(
            ctx,
            format!(
                "Failed to roll back action `{id}`. It may not exist, may have already been \
                 reversed, or the bot lacks permissions."
            ),
        )
        .await?;
        return Ok(());
    }

    match fetch_user(ctx, action.user_id).await {
        Some(target) => {
            let notice = embeds::rollback(
                &action,
                &target.face(),
                ctx.author().id,
                &reason,
                Utc::now(),
            );
            execute::dm(&app, serenity, action.user_id, notice.clone()).await;
            execute::post_audit(&app, serenity, guild, notice).await;
        }
        None => {
            warn!(action = %id, user = %action.user_id, "the target could not be loaded, so no rollback notice is sent")
        }
    }
    shared::reply(ctx, format!("✅ Successfully rolled back action `{id}`.")).await
}

const BROWSE_DENIED: &str = "Only administrators can browse moderation actions.";
const ROLLBACK_DENIED: &str = "Only administrators can roll back moderation actions.";

/// Acknowledges the command, then checks that it came from a server and that the user holds
/// `required`. Replies and returns `None` when either fails.
async fn guild_with(
    ctx: Context<'_>,
    outside_server: &str,
    required: Permissions,
    denied: &str,
) -> Result<Option<GuildId>, Error> {
    ctx.defer_ephemeral().await?;
    let Some(guild) = ctx.guild_id() else {
        shared::reply(ctx, outside_server).await?;
        return Ok(None);
    };
    if !shared::allowed(ctx, required).await {
        shared::reply(ctx, denied).await?;
        return Ok(None);
    }
    Ok(Some(guild))
}

/// [`guild_with`] for the moderator commands.
async fn moderator_guild(ctx: Context<'_>) -> Result<Option<GuildId>, Error> {
    guild_with(
        ctx,
        "This command can only be used in servers!",
        MODERATION_PERMISSIONS,
        "You need moderation permissions to use this command.",
    )
    .await
}

/// [`guild_with`] for the administrator-only commands, which reply to a browsing or rollback request.
async fn administrator_guild(ctx: Context<'_>, denied: &str) -> Result<Option<GuildId>, Error> {
    guild_with(
        ctx,
        "This command can only be used in servers.",
        Permissions::ADMINISTRATOR,
        denied,
    )
    .await
}

/// Carries out one moderator-chosen action. Returns after telling the moderator how it went.
async fn act(
    ctx: Context<'_>,
    guild: GuildId,
    target: &User,
    kind: ActionType,
    reason: Option<String>,
    timeout_secs: i64,
    ban_secs: i64,
) -> Result<(), Error> {
    let app = Arc::clone(&ctx.data().app);
    let serenity = ctx.serenity_context();

    match check_hierarchy(ctx, guild, kind, target.id).await {
        Ok(None) => {}
        Ok(Some(refusal)) => {
            shared::reply(ctx, refusal.message()).await?;
            return Ok(());
        }
        Err(error) => {
            error!(guild = %guild, target = %target.id, "could not read the role order: {error}");
            shared::reply(
                ctx,
                "Could not check the role order right now, so nothing was done.",
            )
            .await?;
            return Ok(());
        }
    }

    let moderator = ctx.author().id;
    let action = Action {
        id: Uuid::new_v4(),
        created_at: Utc::now(),
        guild_id: guild,
        user_id: target.id,
        moderator_id: moderator_identity(&app, serenity, moderator).await,
        kind,
        reason: reason.unwrap_or_else(|| DEFAULT_REASON.to_owned()),
        timeout_secs,
        ban_secs,
        deletions: Vec::new(),
    };

    if let Err(error) = app.db.record_action(&action).await {
        error!(action = %action.id, guild = %guild, "could not record the moderator's action: {error:#}");
        shared::reply(ctx, "Could not record the action, so nothing was done.").await?;
        return Ok(());
    }

    let applied = execute::execute(&app, serenity, &action).await;
    let text = if applied {
        format!("Applied **{}** to <@{}>.", kind.as_str(), target.id)
    } else {
        format!("Failed to apply {} for <@{}>.", kind.as_str(), target.id)
    };
    shared::reply(ctx, text).await
}

/// The identity stored with an action and shown in its notices. Special users are shown as the bot
/// so that their own identity is not exposed to the target.
async fn moderator_identity(app: &App, serenity: &SerenityContext, moderator: UserId) -> UserId {
    if shared::is_special(app, moderator).await {
        serenity.cache.current_user().id
    } else {
        moderator
    }
}

/// Why a moderator may not act on a target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    Myself,
    Bot,
    Owner,
    ModeratorRole,
    BotRole,
}

impl Refusal {
    fn message(self) -> &'static str {
        match self {
            Self::Myself => "You cannot moderate yourself.",
            Self::Bot => "You cannot moderate Modcord.",
            Self::Owner => "You cannot moderate the server owner.",
            Self::ModeratorRole => {
                "Your highest role must be above the target's highest role to moderate them."
            }
            Self::BotRole => {
                "Modcord's highest role must be above the target's highest role. Run `/setup` to diagnose."
            }
        }
    }
}

/// Who takes part in an action and where their highest roles sit in the server's role order.
struct Parties {
    moderator: UserId,
    /// `None` for the server owner, who outranks every role.
    moderator_position: Option<u16>,
    owner: UserId,
    bot: UserId,
    bot_position: u16,
}

/// Whether Discord itself needs Modcord's role to outrank the target for this action.
fn needs_bot_rank(kind: ActionType) -> bool {
    matches!(
        kind,
        ActionType::Timeout | ActionType::Kick | ActionType::Ban
    )
}

/// The rules for who may be moderated by whom. `target_position` is `None` when the target is not in
/// the server, in which case no role order applies.
fn check_target(
    kind: ActionType,
    parties: &Parties,
    target: UserId,
    target_position: Option<u16>,
) -> Result<(), Refusal> {
    if target == parties.moderator {
        return Err(Refusal::Myself);
    }
    if target == parties.bot {
        return Err(Refusal::Bot);
    }
    if target == parties.owner {
        return Err(Refusal::Owner);
    }
    if let Some(position) = target_position {
        if parties
            .moderator_position
            .is_some_and(|mine| position >= mine)
        {
            return Err(Refusal::ModeratorRole);
        }
        if needs_bot_rank(kind) && position >= parties.bot_position {
            return Err(Refusal::BotRole);
        }
    }
    Ok(())
}

/// The highest position among the roles, or 0 for none. Roles the server no longer has count as none.
fn highest_position(roles: &[RoleId], positions: &HashMap<RoleId, u16>) -> u16 {
    roles
        .iter()
        .filter_map(|role| positions.get(role))
        .copied()
        .max()
        .unwrap_or(0)
}

/// Looks up everything the role rules need and returns the refusal, if any. Failing to read any of it is
/// an error, so that a moderation is never allowed on a guess.
async fn check_hierarchy(
    ctx: Context<'_>,
    guild: GuildId,
    kind: ActionType,
    target: UserId,
) -> serenity::Result<Option<Refusal>> {
    let limit = ctx.data().app.config.moderation.discord_request_timeout;
    let serenity = ctx.serenity_context();
    let positions = role_positions(serenity, limit, guild).await?;
    let owner = timed(limit, guild.to_partial_guild(serenity))
        .await?
        .owner_id;
    let bot = serenity.cache.current_user().id;

    let moderator = ctx.author().id;
    let moderator_position = if moderator == owner {
        None
    } else {
        let roles = ctx
            .author_member()
            .await
            .map(|member| member.roles.clone())
            .unwrap_or_default();
        Some(highest_position(&roles, &positions))
    };

    let bot_roles = timed(limit, guild.member(serenity, bot)).await?.roles;
    let target_position = match timed(limit, guild.member(serenity, target)).await {
        Ok(member) => Some(highest_position(&member.roles, &positions)),
        Err(error) if error_code(&error) == Some(UNKNOWN_MEMBER) => None,
        Err(error) => return Err(error),
    };

    let parties = Parties {
        moderator,
        moderator_position,
        owner,
        bot,
        bot_position: highest_position(&bot_roles, &positions),
    };
    Ok(check_target(kind, &parties, target, target_position).err())
}

async fn role_positions(
    serenity: &SerenityContext,
    limit: Duration,
    guild: GuildId,
) -> serenity::Result<HashMap<RoleId, u16>> {
    let roles = timed(limit, serenity.http.get_guild_roles(guild)).await?;
    Ok(roles
        .into_iter()
        .map(|role| (role.id, role.position))
        .collect())
}

/// The user from the cache or else from Discord. A user that cannot be loaded is logged and skipped by the caller.
async fn fetch_user(ctx: Context<'_>, user: UserId) -> Option<User> {
    let serenity = ctx.serenity_context();
    if let Some(cached) = serenity.cache.user(user) {
        return Some(cached.clone());
    }
    let limit = ctx.data().app.config.moderation.discord_request_timeout;
    match timed(limit, serenity.http.get_user(user)).await {
        Ok(user) => Some(user),
        Err(error) => {
            warn!(user = %user, "could not load the user: {error}");
            None
        }
    }
}

/// Sends one ephemeral embed as its own follow-up.
async fn send_embed(ctx: Context<'_>, embed: CreateEmbed) -> Result<(), Error> {
    ctx.send(CreateReply::default().embed(embed).ephemeral(true))
        .await?;
    Ok(())
}

/// The timeout length in seconds for a number of minutes, if Discord accepts it.
fn timeout_seconds(minutes: i64) -> Option<i64> {
    (1..=MAX_TIMEOUT_MINUTES)
        .contains(&minutes)
        .then(|| minutes * SECONDS_PER_MINUTE)
}

/// The ban length in seconds for a number of days, if the command accepts it.
fn ban_seconds(days: i64) -> Option<i64> {
    (1..=MAX_BAN_DAYS)
        .contains(&days)
        .then(|| days * SECONDS_PER_DAY)
}

/// The number of actions to list. `None` when the request is not positive; anything above the cap is
/// cut down to it.
fn list_limit(requested: Option<i64>) -> Option<u32> {
    let requested = requested.unwrap_or(DEFAULT_LIST_LIMIT);
    (requested > 0).then(|| {
        u32::try_from(requested)
            .unwrap_or(MAX_LIST_LIMIT)
            .min(MAX_LIST_LIMIT)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActionIdError {
    Missing,
    Malformed,
}

impl ActionIdError {
    fn message(self) -> &'static str {
        match self {
            Self::Missing => "Please provide a valid action UUID.",
            Self::Malformed => {
                "Invalid action ID format. Please provide a valid UUID (e.g. `a1b2c3d4-...`)."
            }
        }
    }
}

fn parse_action_id(raw: &str) -> Result<Uuid, ActionIdError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(ActionIdError::Missing);
    }
    Uuid::parse_str(raw).map_err(|_| ActionIdError::Malformed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUILD: GuildId = GuildId::new(100);
    const OWNER: UserId = UserId::new(1);
    const BOT: UserId = UserId::new(2);
    const MODERATOR: UserId = UserId::new(3);
    const TARGET: UserId = UserId::new(4);

    fn parties(moderator_position: Option<u16>, bot_position: u16) -> Parties {
        Parties {
            moderator: MODERATOR,
            moderator_position,
            owner: OWNER,
            bot: BOT,
            bot_position,
        }
    }

    #[test]
    fn a_moderator_cannot_act_on_themselves_the_bot_or_the_owner() {
        let parties = parties(Some(50), 50);
        assert_eq!(
            check_target(ActionType::Warn, &parties, MODERATOR, None),
            Err(Refusal::Myself)
        );
        assert_eq!(
            check_target(ActionType::Warn, &parties, BOT, None),
            Err(Refusal::Bot)
        );
        assert_eq!(
            check_target(ActionType::Kick, &parties, OWNER, Some(1)),
            Err(Refusal::Owner)
        );
    }

    #[test]
    fn the_owner_moderates_anyone_below_the_bot_and_the_owner_is_still_protected() {
        let parties = parties(None, 10);
        assert_eq!(
            check_target(ActionType::Ban, &parties, TARGET, Some(9)),
            Ok(())
        );
        assert_eq!(
            check_target(ActionType::Ban, &parties, OWNER, Some(0)),
            Err(Refusal::Owner)
        );
    }

    #[test]
    fn the_moderator_must_outrank_the_target_strictly() {
        let parties = parties(Some(20), 50);
        assert_eq!(
            check_target(ActionType::Warn, &parties, TARGET, Some(19)),
            Ok(())
        );
        assert_eq!(
            check_target(ActionType::Warn, &parties, TARGET, Some(20)),
            Err(Refusal::ModeratorRole)
        );
        assert_eq!(
            check_target(ActionType::Warn, &parties, TARGET, Some(30)),
            Err(Refusal::ModeratorRole)
        );
    }

    #[test]
    fn the_bot_must_outrank_the_target_for_timeouts_kicks_and_bans() {
        let parties = parties(None, 20);
        for kind in [ActionType::Timeout, ActionType::Kick, ActionType::Ban] {
            assert_eq!(
                check_target(kind, &parties, TARGET, Some(20)),
                Err(Refusal::BotRole),
                "{kind}"
            );
            assert_eq!(
                check_target(kind, &parties, TARGET, Some(19)),
                Ok(()),
                "{kind}"
            );
        }
    }

    #[test]
    fn warnings_and_unbans_do_not_depend_on_the_bots_role_order() {
        let parties = parties(None, 5);
        for kind in [ActionType::Warn, ActionType::Unban] {
            assert_eq!(
                check_target(kind, &parties, TARGET, Some(50)),
                Ok(()),
                "{kind}"
            );
        }
    }

    #[test]
    fn a_target_who_is_not_in_the_server_has_no_role_order_to_respect() {
        let parties = parties(Some(1), 1);
        assert_eq!(
            check_target(ActionType::Ban, &parties, TARGET, None),
            Ok(())
        );
    }

    #[test]
    fn a_member_is_placed_by_the_highest_role_they_hold_that_the_server_has() {
        let positions = HashMap::from([
            (RoleId::new(GUILD.get()), 0),
            (RoleId::new(7), 12),
            (RoleId::new(8), 40),
        ]);
        let held = [RoleId::new(7), RoleId::new(99), RoleId::new(8)];
        assert_eq!(highest_position(&held, &positions), 40);
        assert_eq!(highest_position(&[RoleId::new(99)], &positions), 0);
        assert_eq!(highest_position(&[], &positions), 0);
    }

    #[test]
    fn timeouts_run_from_one_minute_to_twenty_eight_days() {
        assert_eq!(timeout_seconds(1), Some(60));
        assert_eq!(
            timeout_seconds(MAX_TIMEOUT_MINUTES),
            Some(28 * 24 * 60 * 60)
        );
        assert_eq!(timeout_seconds(0), None);
        assert_eq!(timeout_seconds(-5), None);
        assert_eq!(timeout_seconds(MAX_TIMEOUT_MINUTES + 1), None);
    }

    #[test]
    fn bans_run_from_one_day_to_one_year() {
        assert_eq!(ban_seconds(1), Some(86_400));
        assert_eq!(ban_seconds(MAX_BAN_DAYS), Some(365 * 86_400));
        assert_eq!(ban_seconds(0), None);
        assert_eq!(ban_seconds(MAX_BAN_DAYS + 1), None);
        assert_eq!(ban_seconds(i64::MAX), None);
    }

    #[test]
    fn listings_default_to_five_and_never_exceed_the_cap() {
        assert_eq!(list_limit(None), Some(5));
        assert_eq!(list_limit(Some(3)), Some(3));
        assert_eq!(list_limit(Some(10_000)), Some(MAX_LIST_LIMIT));
        assert_eq!(list_limit(Some(i64::MAX)), Some(MAX_LIST_LIMIT));
        assert_eq!(list_limit(Some(0)), None);
        assert_eq!(list_limit(Some(-1)), None);
    }

    #[test]
    fn action_ids_are_trimmed_and_must_be_uuids() {
        let id = "a1b2c3d4-0000-4000-8000-000000000001";
        assert_eq!(
            parse_action_id(&format!("  {id} ")).map(|id| id.to_string()),
            Ok(id.to_owned())
        );
        assert_eq!(parse_action_id("   "), Err(ActionIdError::Missing));
        assert_eq!(parse_action_id(""), Err(ActionIdError::Missing));
        assert_eq!(parse_action_id("not-a-uuid"), Err(ActionIdError::Malformed));
    }

    #[test]
    fn every_refusal_has_a_message() {
        for refusal in [
            Refusal::Myself,
            Refusal::Bot,
            Refusal::Owner,
            Refusal::ModeratorRole,
            Refusal::BotRole,
        ] {
            assert!(!refusal.message().is_empty());
        }
    }
}
