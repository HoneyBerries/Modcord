//! `/appeal`, and the select menu, modal and buttons of the appeal workflow.
//!
//! A user appeals one of their own actions, from `/appeal submit`, which also works in DMs where a
//! banned user can still reach the bot. The appeal goes to the server's audit log with Accept and
//! Reject buttons. Every press is checked again: only an administrator of that server can resolve
//! the appeal, and it can be resolved only once.

use std::collections::HashSet;
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use chrono::Utc;
use poise::{Command, CreateReply};
use serenity::builder::{
    CreateActionRow, CreateInputText, CreateInteractionResponse, CreateInteractionResponseMessage,
    CreateMessage, CreateModal, CreateSelectMenu, CreateSelectMenuKind, CreateSelectMenuOption,
    EditInteractionResponse,
};
use serenity::client::Context as DiscordContext;
use serenity::http::Http;
use serenity::model::application::{
    ActionRow, ActionRowComponent, ComponentInteraction, ComponentInteractionDataKind,
    InputTextStyle, Interaction, ModalInteraction,
};
use serenity::model::channel::MessageFlags;
use serenity::model::id::{GuildId, UserId};
use serenity::model::permissions::Permissions;
use tracing::{error, info, warn};
use uuid::Uuid;

use super::shared::{Context, allowed, grants, is_special, reply};
use crate::app::App;
use crate::db::Gone;
use crate::discord::client::{Data, Error};
use crate::discord::embeds::{
    AppealVerdict, appeal_decision_dm, appeal_for_admins, appeal_for_appellant, appeal_resolved,
};
use crate::model::{Action, Appeal};
use crate::moderation::execute::{dm, post_audit};
use crate::moderation::rollback::rollback;
use crate::moderation::timed;

const ACTION_SELECT: &str = "appeal_action_select";
const SUBMIT_PREFIX: &str = "appeal:submit:";
const ACCEPT_PREFIX: &str = "appeal:accept:";
const REJECT_PREFIX: &str = "appeal:reject:";
const REASON_INPUT: &str = "reason";

const DEFAULT_LIMIT: i64 = 5;
/// Discord allows 25 options in a select menu, and 100 characters in each label.
const MAX_OPTIONS: usize = 25;
const MAX_LABEL_CHARS: usize = 100;
const MAX_REASON_PREVIEW_CHARS: usize = 40;

const APPEALS_DISABLED: &str = "Appeals are disabled for this server.";
const NO_ACTIONS: &str = "You have no recorded actions to appeal.";
const NO_LONGER_EXISTS: &str = "The action you are appealing no longer exists.";
const NOT_APPEALABLE: &str = "This action cannot be appealed.";
const ALREADY_APPEALED: &str = "You already have an open appeal for this action.";
const ALREADY_REVERSED: &str = "This action was already reversed, so it cannot be appealed.";
const SUBMIT_FAILED: &str = "Failed to submit appeal. Please try again later.";
const INVALID_MODAL_ID: &str = "Invalid appeal modal ID.";
const INVALID_ACTION_ID: &str = "Invalid action ID format.";
const ONLY_ADMINS_RESOLVE: &str = "Only administrators can resolve appeals.";
const ONLY_ADMINS_VIEW: &str = "Only administrators can view appeals.";
const ONLY_ADMINS_CLOSE: &str = "Only administrators can close appeals.";
const INVALID_BUTTON_ID: &str = "Invalid appeal ID.";
const MISSING_APPEAL_ID: &str = "Please provide the appeal UUID.";
const INVALID_APPEAL_ID: &str = "Invalid appeal ID format. Please provide a valid UUID.";
const GUILD_NOT_FOUND: &str = "Guild not found.";
const ALREADY_RESOLVED: &str = "This appeal has already been resolved or does not exist.";
const ROLLBACK_FAILED: &str = "Failed to rollback the action. Please check bot permissions.";
const APPEAL_NOT_FOUND: &str = "Appeal not found in this guild or has been resolved.";
const APPELLANT_UNKNOWN: &str = "Could not retrieve appellant information.";
const UNEXPECTED: &str = "An unexpected error occurred.";
const NO_SUBCOMMAND: &str = "Please specify a subcommand.";
const LIST_GUILD_ONLY: &str = "List can only be used inside a server.";
const USER_GUILD_ONLY: &str = "User appeals can only be checked inside a server.";
const GET_GUILD_ONLY: &str = "Get can only be used inside a server.";
const CLOSE_GUILD_ONLY: &str = "Close can only be used inside a server.";
const NO_OPEN_APPEALS: &str = "No open appeals for this server.";
const LIMIT_NOT_POSITIVE: &str = "Limit must be a positive number.";

pub(super) fn commands() -> Vec<Command<Data, Error>> {
    vec![appeal()]
}

/// Ban/moderation appeal system
#[poise::command(
    slash_command,
    interaction_context = "Guild|BotDm",
    subcommands("submit", "list", "user", "get", "close")
)]
async fn appeal(ctx: Context<'_>) -> Result<(), Error> {
    reply(ctx, NO_SUBCOMMAND).await
}

/// Submit an appeal for a moderation action (works in DMs)
#[poise::command(slash_command)]
async fn submit(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer_ephemeral().await?;
    let app = &ctx.data().app;
    let user = ctx.author().id;
    let guild = ctx.guild_id();
    if let Some(guild) = guild
        && !app.preferences(guild).await?.appeals_enabled
    {
        return reply(ctx, APPEALS_DISABLED).await;
    }

    let choices = appealable_actions(app, user, guild).await?;
    if choices.is_empty() {
        return reply(ctx, NO_ACTIONS).await;
    }

    let cache = &ctx.serenity_context().cache;
    let in_dm = guild.is_none();
    let options = choices
        .iter()
        .map(|action| {
            let guild_name = cache.guild(action.guild_id).map(|guild| guild.name.clone());
            CreateSelectMenuOption::new(
                option_label(action, guild_name.as_deref(), in_dm),
                action.id.to_string(),
            )
        })
        .collect();
    let menu = CreateSelectMenu::new(ACTION_SELECT, CreateSelectMenuKind::String { options })
        .placeholder("Select an action to appeal");

    ctx.send(
        CreateReply::default()
            .content("Select an action to appeal below:")
            .components(vec![CreateActionRow::SelectMenu(menu)])
            .ephemeral(true),
    )
    .await?;
    Ok(())
}

/// List open appeals (administrator only, guild only)
#[poise::command(slash_command)]
async fn list(
    ctx: Context<'_>,
    #[description = "Number of appeals to show (default 5)"] limit: Option<i64>,
) -> Result<(), Error> {
    let Some(guild) = ctx.guild_id() else {
        return reply(ctx, LIST_GUILD_ONLY).await;
    };
    ctx.defer_ephemeral().await?;
    if !allowed(ctx, Permissions::ADMINISTRATOR).await {
        return reply(ctx, ONLY_ADMINS_VIEW).await;
    }
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if limit <= 0 {
        return reply(ctx, LIMIT_NOT_POSITIVE).await;
    }

    let appeals = ctx.data().app.db.open_appeals(guild).await?;
    if appeals.is_empty() {
        return reply(ctx, NO_OPEN_APPEALS).await;
    }
    let total = appeals.len();
    let shown: Vec<Appeal> = appeals
        .into_iter()
        .take(usize::try_from(limit).unwrap_or(usize::MAX))
        .collect();
    reply(ctx, format!("Open appeals ({} of {total}):", shown.len())).await?;

    for appeal in &shown {
        if let Some(face) = appellant_face(ctx, appeal.user_id).await {
            follow_up(ctx, appeal_for_admins(appeal, &face)).await?;
        }
    }
    Ok(())
}

/// List open appeals for a user (administrator only, guild only)
#[poise::command(slash_command)]
async fn user(
    ctx: Context<'_>,
    #[description = "The user to check"] user: serenity::model::user::User,
) -> Result<(), Error> {
    let Some(guild) = ctx.guild_id() else {
        return reply(ctx, USER_GUILD_ONLY).await;
    };
    ctx.defer_ephemeral().await?;
    if !allowed(ctx, Permissions::ADMINISTRATOR).await {
        return reply(ctx, ONLY_ADMINS_VIEW).await;
    }

    let appeals = ctx
        .data()
        .app
        .db
        .open_appeals_for_member(guild, user.id)
        .await?;
    if appeals.is_empty() {
        let text = format!("No open appeals for user {} in this server.", user.face());
        return reply(ctx, text).await;
    }
    reply(
        ctx,
        format!(
            "Open appeals for {} ({}):",
            user.display_name(),
            appeals.len()
        ),
    )
    .await?;
    let face = user.face();
    for appeal in &appeals {
        follow_up(ctx, appeal_for_admins(appeal, &face)).await?;
    }
    Ok(())
}

/// Get details of a specific appeal (administrator only, guild only)
#[poise::command(slash_command)]
async fn get(
    ctx: Context<'_>,
    #[description = "UUID of the appeal to view"] appeal_id: String,
) -> Result<(), Error> {
    let Some(guild) = ctx.guild_id() else {
        return reply(ctx, GET_GUILD_ONLY).await;
    };
    ctx.defer_ephemeral().await?;
    if !allowed(ctx, Permissions::ADMINISTRATOR).await {
        return reply(ctx, ONLY_ADMINS_VIEW).await;
    }
    let appeal_id = match parse_appeal_id(&appeal_id) {
        Ok(id) => id,
        Err(text) => return reply(ctx, text).await,
    };

    let Some(appeal) = ctx.data().app.db.appeal(guild, appeal_id).await? else {
        return reply(ctx, APPEAL_NOT_FOUND).await;
    };
    let Some(face) = appellant_face(ctx, appeal.user_id).await else {
        return reply(ctx, APPELLANT_UNKNOWN).await;
    };
    edit_original(ctx, appeal_for_admins(&appeal, &face)).await
}

/// Close/resolve an appeal (administrator only, guild only)
#[poise::command(slash_command)]
async fn close(
    ctx: Context<'_>,
    #[description = "UUID of the appeal to close"] appeal_id: String,
    #[description = "Optional resolution note visible in the audit trail"] note: Option<String>,
) -> Result<(), Error> {
    let Some(guild) = ctx.guild_id() else {
        return reply(ctx, CLOSE_GUILD_ONLY).await;
    };
    ctx.defer_ephemeral().await?;
    if !allowed(ctx, Permissions::ADMINISTRATOR).await {
        return reply(ctx, ONLY_ADMINS_CLOSE).await;
    }
    let appeal_id = match parse_appeal_id(&appeal_id) {
        Ok(id) => id,
        Err(text) => return reply(ctx, text).await,
    };

    let note = note.unwrap_or_else(|| "No note provided.".to_owned());
    let closed = ctx
        .data()
        .app
        .db
        .close_appeal(guild, appeal_id, &note)
        .await?;
    if closed {
        info!(
            appeal = %appeal_id,
            moderator = %ctx.author().id,
            guild = %guild,
            note = %note,
            "appeal closed"
        );
        reply(ctx, format!("Appeal `{appeal_id}` has been closed.")).await
    } else {
        reply(
            ctx,
            format!(
                "Could not close appeal `{appeal_id}`. It may not exist or is already resolved."
            ),
        )
        .await
    }
}

/// Routes the appeal select menu, the reason modal and the accept and reject buttons.
pub(super) async fn interaction(app: &Arc<App>, ctx: &DiscordContext, interaction: &Interaction) {
    match interaction {
        Interaction::Component(component) => {
            let custom_id = component.data.custom_id.as_str();
            if custom_id == ACTION_SELECT {
                choose_action(ctx, component).await;
            } else if custom_id.starts_with(ACCEPT_PREFIX) || custom_id.starts_with(REJECT_PREFIX) {
                resolve_button(app, ctx, component).await;
            }
        }
        Interaction::Modal(modal) if modal.data.custom_id.starts_with(SUBMIT_PREFIX) => {
            submit_modal(app, ctx, modal).await;
        }
        _ => {}
    }
}

/// Opens the reason form for the chosen action. The form is only a prompt: the action is checked
/// again when the form is submitted.
async fn choose_action(ctx: &DiscordContext, select: &ComponentInteraction) {
    let ComponentInteractionDataKind::StringSelect { values } = &select.data.kind else {
        return;
    };
    let response = match values.first().and_then(|raw| Uuid::parse_str(raw).ok()) {
        Some(action) => CreateInteractionResponse::Modal(appeal_modal(action)),
        None => CreateInteractionResponse::Message(
            CreateInteractionResponseMessage::new()
                .content(INVALID_ACTION_ID)
                .ephemeral(true),
        ),
    };
    if let Err(error) = select.create_response(ctx, response).await {
        error!(user = %select.user.id, "could not answer the appeal action selection: {error}");
    }
}

fn appeal_modal(action: Uuid) -> CreateModal {
    let reason = CreateInputText::new(
        InputTextStyle::Paragraph,
        "Why are you appealing?",
        REASON_INPUT,
    )
    .min_length(20)
    .max_length(1000)
    .required(true)
    .placeholder("Explain why you believe this action should be reversed...");
    CreateModal::new(format!("{SUBMIT_PREFIX}{action}"), "Submit Appeal")
        .components(vec![CreateActionRow::InputText(reason)])
}

/// Stores the appeal, then tells the moderators and the appellant. The reply is always sent, with
/// the reason a failure was not stored for, so the user is never left with a spinner.
async fn submit_modal(app: &App, ctx: &DiscordContext, modal: &ModalInteraction) {
    if let Err(error) = modal.defer_ephemeral(ctx).await {
        error!(user = %modal.user.id, "could not acknowledge the appeal form: {error}");
        return;
    }
    let text = match send_appeal(app, ctx, modal).await {
        Ok(text) => text,
        Err(error) => {
            error!(user = %modal.user.id, "could not submit the appeal: {error:#}");
            UNEXPECTED.to_owned()
        }
    };
    if let Err(error) = modal
        .edit_response(ctx, EditInteractionResponse::new().content(text))
        .await
    {
        error!(user = %modal.user.id, "could not answer the appeal form: {error}");
    }
}

/// Returns the text to answer the submitter with.
async fn send_appeal(app: &App, ctx: &DiscordContext, modal: &ModalInteraction) -> Result<String> {
    let user = modal.user.id;
    let action_id = match parse_modal_id(&modal.data.custom_id) {
        Ok(id) => id,
        Err(text) => return Ok(text.to_owned()),
    };

    let Some(action) = app.db.action(action_id).await? else {
        return Ok(NO_LONGER_EXISTS.to_owned());
    };
    // Answered the same as a missing action, so a member cannot probe for other people's actions.
    if action.user_id != user {
        warn!(action = %action_id, user = %user, "an appeal was submitted for someone else's action");
        return Ok(NO_LONGER_EXISTS.to_owned());
    }
    if !app.preferences(action.guild_id).await?.appeals_enabled {
        return Ok(APPEALS_DISABLED.to_owned());
    }
    if !action.kind.is_appealable() {
        return Ok(NOT_APPEALABLE.to_owned());
    }
    if app
        .db
        .appealed_action_ids(user, Some(action.guild_id))
        .await?
        .contains(&action.id)
    {
        return Ok(ALREADY_APPEALED.to_owned());
    }
    let Some(reason) = reason_of(&modal.data.components) else {
        bail!("the appeal form for action {action_id} arrived without a reason");
    };

    let appeal_id = match app
        .db
        .create_appeal(action.guild_id, user, action.id, reason)
        .await
    {
        Ok(Some(id)) => id,
        Ok(None) => return Ok(ALREADY_REVERSED.to_owned()),
        Err(error) if error.is::<Gone>() => return Ok(NO_LONGER_EXISTS.to_owned()),
        Err(error) => {
            error!(action = %action_id, user = %user, "could not store the appeal: {error:#}");
            return Ok(SUBMIT_FAILED.to_owned());
        }
    };

    let appeal = app
        .db
        .appeal(action.guild_id, appeal_id)
        .await?
        .ok_or_else(|| anyhow!("appeal {appeal_id} was stored but cannot be read back"))?;
    let face = modal.user.face();
    post_audit(app, ctx, appeal.guild_id, appeal_for_admins(&appeal, &face)).await;
    dm(ctx, user, appeal_for_appellant(&appeal, &face)).await;
    Ok(format!(
        "Your appeal has been submitted. Appeal ID: `{appeal_id}`"
    ))
}

/// Accept or reject. Acknowledged at once, as the rollback and the messages can take a while, and
/// the outcome follows as an ephemeral message.
async fn resolve_button(app: &App, ctx: &DiscordContext, button: &ComponentInteraction) {
    if let Err(error) = button.defer(ctx).await {
        error!(user = %button.user.id, "could not acknowledge the appeal button: {error}");
        return;
    }
    let text = match resolve(app, ctx, button).await {
        Ok(text) => text,
        Err(error) => {
            error!(user = %button.user.id, "could not resolve the appeal: {error:#}");
            UNEXPECTED.to_owned()
        }
    };
    if let Err(error) =
        follow_up_http(&ctx.http, &button.token, CreateMessage::new().content(text)).await
    {
        error!(user = %button.user.id, "could not answer the appeal button: {error}");
    }
}

/// Returns the text to answer the moderator with.
///
/// The appeal is claimed before anything else is done, so of two presses (Accept and Reject, say) only
/// the one that closes the appeal goes on. If accepting cannot be carried out, the appeal is opened again.
async fn resolve(app: &App, ctx: &DiscordContext, button: &ComponentInteraction) -> Result<String> {
    if !may_resolve(app, button).await {
        return Ok(ONLY_ADMINS_RESOLVE.to_owned());
    }
    let Some((verdict, appeal_id)) = parse_resolution(&button.data.custom_id) else {
        return Ok(INVALID_BUTTON_ID.to_owned());
    };
    let Some(guild) = button.guild_id else {
        return Ok(GUILD_NOT_FOUND.to_owned());
    };
    let Some(appeal) = app.db.appeal(guild, appeal_id).await? else {
        return Ok(ALREADY_RESOLVED.to_owned());
    };

    let moderator = &button.user;
    let note = verdict_note(verdict, &moderator.name);
    if !app.db.close_appeal(guild, appeal_id, &note).await? {
        return Ok(ALREADY_RESOLVED.to_owned());
    }
    if verdict == AppealVerdict::Accepted {
        match undo_for_accepted(app, ctx, guild, &appeal, &moderator.name).await {
            Ok(true) => {}
            Ok(false) => return Ok(reopened_after_failure(app, guild, appeal_id).await),
            Err(error) => {
                error!(appeal = %appeal_id, guild = %guild, "could not undo the action of an accepted appeal: {error:#}");
                return Ok(reopened_after_failure(app, guild, appeal_id).await);
            }
        }
    }

    let decision = appeal_decision_dm(
        &appeal,
        verdict,
        moderator.id,
        &moderator.face(),
        Utc::now(),
    );
    dm(ctx, appeal.user_id, decision).await;

    let resolved = appeal_resolved(&appeal, verdict, moderator.id);
    button
        .edit_response(
            ctx,
            EditInteractionResponse::new()
                .embed(resolved)
                .components(Vec::new()),
        )
        .await?;
    Ok(resolved_text(verdict).to_owned())
}

/// The answer when accepting an appeal could not be carried out. The appeal is opened again, so a
/// moderator can still decide it once the action can be undone.
async fn reopened_after_failure(app: &App, guild: GuildId, appeal_id: Uuid) -> String {
    match app.db.reopen_appeal(guild, appeal_id).await {
        Ok(true) => format!("{ROLLBACK_FAILED} The appeal is open again."),
        Ok(false) | Err(_) => {
            error!(appeal = %appeal_id, guild = %guild, "could not open the appeal again after its accepting failed");
            format!(
                "{ROLLBACK_FAILED} The appeal could not be opened again, so check it in the audit log."
            )
        }
    }
}

/// Undoes the action of an accepted appeal. An action that was already reversed needs nothing more.
async fn undo_for_accepted(
    app: &App,
    ctx: &DiscordContext,
    guild: GuildId,
    appeal: &Appeal,
    moderator: &str,
) -> Result<bool> {
    if app.db.action_reversed(appeal.action.id).await? {
        return Ok(true);
    }
    let reason = format!("Appeal accepted by {moderator}");
    rollback(app, ctx, guild, appeal.action.id, &reason).await
}

/// Checked on every press, from the permissions the press itself carries.
async fn may_resolve(app: &App, button: &ComponentInteraction) -> bool {
    let held = button.member.as_ref().and_then(|member| member.permissions);
    held.is_some_and(|held| grants(held, Permissions::ADMINISTRATOR))
        || is_special(app, button.user.id).await
}

/// The appeals that may be selected: actions the user could appeal and has not appealed yet, in
/// servers where appeals are on.
async fn appealable_actions(
    app: &App,
    user: UserId,
    guild: Option<GuildId>,
) -> Result<Vec<Action>> {
    let (actions, appealed) = match guild {
        Some(guild) => (
            app.db.actions_for_member(guild, user).await?,
            app.db.appealed_action_ids(user, Some(guild)).await?,
        ),
        None => (
            app.db.actions_for_user(user).await?,
            app.db.appealed_action_ids(user, None).await?,
        ),
    };
    let candidates: Vec<Action> = actions
        .into_iter()
        .filter(|action| is_candidate(action, &appealed))
        .collect();

    let guilds: HashSet<GuildId> = candidates.iter().map(|action| action.guild_id).collect();
    let mut enabled = HashSet::new();
    for guild in guilds {
        if app.preferences(guild).await?.appeals_enabled {
            enabled.insert(guild);
        }
    }
    Ok(offered(candidates, &enabled))
}

fn is_candidate(action: &Action, appealed: &HashSet<Uuid>) -> bool {
    action.kind.is_appealable() && !appealed.contains(&action.id)
}

fn offered(candidates: Vec<Action>, enabled: &HashSet<GuildId>) -> Vec<Action> {
    candidates
        .into_iter()
        .filter(|action| enabled.contains(&action.guild_id))
        .take(MAX_OPTIONS)
        .collect()
}

/// The text of one select menu option. Outside the server, the server's name tells the actions
/// apart. A server the bot is no longer in is shown as a DM.
fn option_label(action: &Action, guild_name: Option<&str>, in_dm: bool) -> String {
    let kind = action.kind.db_name();
    let reason = shorten(&action.reason, MAX_REASON_PREVIEW_CHARS);
    let label = match guild_name {
        None => format!("{kind} (DM)"),
        Some(name) if in_dm => format!("{kind} (from {name} — {reason})"),
        Some(_) => format!("{kind} — {reason}"),
    };
    shorten(&label, MAX_LABEL_CHARS)
}

/// Cuts `text` to at most `max_chars` characters, ending with an ellipsis when it was cut.
fn shorten(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{kept}...")
}

fn parse_appeal_id(raw: &str) -> std::result::Result<Uuid, &'static str> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(MISSING_APPEAL_ID);
    }
    Uuid::parse_str(raw).map_err(|_| INVALID_APPEAL_ID)
}

fn parse_modal_id(custom_id: &str) -> std::result::Result<Uuid, &'static str> {
    let raw = custom_id
        .strip_prefix(SUBMIT_PREFIX)
        .ok_or(INVALID_MODAL_ID)?;
    Uuid::parse_str(raw).map_err(|_| INVALID_ACTION_ID)
}

fn parse_resolution(custom_id: &str) -> Option<(AppealVerdict, Uuid)> {
    let (verdict, raw) = match custom_id.strip_prefix(ACCEPT_PREFIX) {
        Some(raw) => (AppealVerdict::Accepted, raw),
        None => (
            AppealVerdict::Rejected,
            custom_id.strip_prefix(REJECT_PREFIX)?,
        ),
    };
    Some((verdict, Uuid::parse_str(raw).ok()?))
}

fn verdict_note(verdict: AppealVerdict, moderator: &str) -> String {
    match verdict {
        AppealVerdict::Accepted => format!("Accepted by {moderator}"),
        AppealVerdict::Rejected => format!("Rejected by {moderator}"),
    }
}

fn resolved_text(verdict: AppealVerdict) -> &'static str {
    match verdict {
        AppealVerdict::Accepted => "Appeal accepted.",
        AppealVerdict::Rejected => "Appeal rejected.",
    }
}

/// The reason typed into the form. The first input with the reason's id wins.
fn reason_of(rows: &[ActionRow]) -> Option<&str> {
    rows.iter()
        .flat_map(|row| &row.components)
        .find_map(|component| match component {
            ActionRowComponent::InputText(input) if input.custom_id == REASON_INPUT => input
                .value
                .as_deref()
                .map(str::trim)
                .filter(|reason| !reason.is_empty()),
            _ => None,
        })
}

/// The appellant's avatar, or `None` when Discord cannot say who they are. The appeal is then
/// left out of the list, as the Java bot did.
async fn appellant_face(ctx: Context<'_>, user: UserId) -> Option<String> {
    let limit = ctx.data().app.config.moderation.discord_request_timeout;
    match timed(limit, ctx.http().get_user(user)).await {
        Ok(user) => Some(user.face()),
        Err(error) => {
            warn!(user = %user, "could not load the appellant: {error}");
            None
        }
    }
}

/// An ephemeral message after the command's reply, for an appeal with its own embed and buttons.
async fn follow_up(ctx: Context<'_>, message: CreateMessage) -> Result<(), Error> {
    let poise::Context::Application(application) = ctx else {
        bail!("/appeal is only registered as a slash command");
    };
    follow_up_http(ctx.http(), &application.interaction.token, message).await?;
    Ok(())
}

/// Replaces the deferred reply of the command with an appeal embed and its buttons.
async fn edit_original(ctx: Context<'_>, message: CreateMessage) -> Result<(), Error> {
    let poise::Context::Application(application) = ctx else {
        bail!("/appeal is only registered as a slash command");
    };
    ctx.http()
        .edit_original_interaction_response(&application.interaction.token, &message, Vec::new())
        .await?;
    Ok(())
}

async fn follow_up_http(http: &Http, token: &str, message: CreateMessage) -> serenity::Result<()> {
    http.create_followup_message(token, &message.flags(MessageFlags::EPHEMERAL), Vec::new())
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use serenity::model::id::UserId;

    use super::*;
    use crate::model::ActionType;

    fn action(kind: ActionType, guild: u64, reason: &str) -> Action {
        Action {
            id: Uuid::from_u128(u128::from(guild) << 32 | 1),
            created_at: DateTime::<Utc>::UNIX_EPOCH,
            guild_id: GuildId::new(guild),
            user_id: UserId::new(9),
            moderator_id: UserId::new(2),
            kind,
            reason: reason.to_owned(),
            timeout_secs: 0,
            ban_secs: 0,
            deletions: Vec::new(),
        }
    }

    #[test]
    fn an_appeal_id_is_trimmed_and_must_be_a_uuid() {
        let id = Uuid::from_u128(77);
        assert_eq!(parse_appeal_id(&format!("  {id} ")), Ok(id));
        assert_eq!(parse_appeal_id("   "), Err(MISSING_APPEAL_ID));
        assert_eq!(parse_appeal_id("not-a-uuid"), Err(INVALID_APPEAL_ID));
    }

    #[test]
    fn a_button_id_names_its_verdict_and_appeal() {
        let id = Uuid::from_u128(5);
        assert_eq!(
            parse_resolution(&format!("appeal:accept:{id}")),
            Some((AppealVerdict::Accepted, id))
        );
        assert_eq!(
            parse_resolution(&format!("appeal:reject:{id}")),
            Some((AppealVerdict::Rejected, id))
        );
        assert_eq!(parse_resolution("appeal:accept:nope"), None);
        assert_eq!(parse_resolution(&format!("appeal:close:{id}")), None);
    }

    #[test]
    fn a_modal_id_names_the_action_being_appealed() {
        let id = Uuid::from_u128(8);
        assert_eq!(parse_modal_id(&format!("appeal:submit:{id}")), Ok(id));
        assert_eq!(parse_modal_id("appeal:submit:x"), Err(INVALID_ACTION_ID));
        assert_eq!(parse_modal_id("appeal:other:x"), Err(INVALID_MODAL_ID));
    }

    #[test]
    fn only_bans_kicks_and_timeouts_are_offered() {
        let appealed = HashSet::new();
        assert!(is_candidate(&action(ActionType::Ban, 1, ""), &appealed));
        assert!(is_candidate(&action(ActionType::Kick, 1, ""), &appealed));
        assert!(is_candidate(&action(ActionType::Timeout, 1, ""), &appealed));
        assert!(!is_candidate(&action(ActionType::Warn, 1, ""), &appealed));
        assert!(!is_candidate(&action(ActionType::Delete, 1, ""), &appealed));
        assert!(!is_candidate(&action(ActionType::Unban, 1, ""), &appealed));
        assert!(!is_candidate(&action(ActionType::Null, 1, ""), &appealed));
    }

    #[test]
    fn an_action_already_appealed_is_not_offered_again() {
        let ban = action(ActionType::Ban, 1, "");
        let appealed = HashSet::from([ban.id]);
        assert!(!is_candidate(&ban, &appealed));
    }

    #[test]
    fn actions_from_servers_with_appeals_off_are_dropped_and_the_list_is_capped() {
        let enabled = HashSet::from([GuildId::new(1)]);
        let mut candidates: Vec<Action> = (0..30)
            .map(|index| {
                let mut action = action(ActionType::Ban, 1, "");
                action.id = Uuid::from_u128(index);
                action
            })
            .collect();
        candidates.insert(0, action(ActionType::Ban, 2, ""));

        let offered = offered(candidates, &enabled);

        assert_eq!(offered.len(), MAX_OPTIONS);
        assert!(
            offered
                .iter()
                .all(|action| action.guild_id == GuildId::new(1))
        );
        assert_eq!(offered[0].id, Uuid::from_u128(0));
    }

    #[test]
    fn a_label_names_the_kind_and_reason_in_a_server() {
        let ban = action(ActionType::Ban, 1, "spam");
        assert_eq!(option_label(&ban, Some("Home"), false), "BAN — spam");
    }

    #[test]
    fn a_label_in_a_dm_names_the_server() {
        let timeout = action(ActionType::Timeout, 1, "spam");
        assert_eq!(
            option_label(&timeout, Some("Home"), true),
            "TIMEOUT (from Home — spam)"
        );
    }

    #[test]
    fn a_label_for_an_unknown_server_says_dm() {
        let kick = action(ActionType::Kick, 1, "spam");
        assert_eq!(option_label(&kick, None, true), "KICK (DM)");
    }

    #[test]
    fn a_long_reason_is_cut_and_a_label_never_exceeds_the_limit() {
        let ban = action(ActionType::Ban, 1, &"r".repeat(200));
        let label = option_label(&ban, Some(&"g".repeat(200)), true);
        assert!(label.chars().count() <= MAX_LABEL_CHARS);
        assert!(label.ends_with("..."));

        let short = option_label(
            &action(ActionType::Ban, 1, &"r".repeat(200)),
            Some("Home"),
            false,
        );
        assert_eq!(
            short.chars().count(),
            "BAN — ".chars().count() + MAX_REASON_PREVIEW_CHARS
        );
    }

    #[test]
    fn shortening_counts_characters_not_bytes() {
        assert_eq!(shorten("abcdef", 6), "abcdef");
        assert_eq!(shorten("abcdef", 4), "a...");
        assert_eq!(shorten("ééééé", 4), "é...");
    }

    #[test]
    fn a_verdict_names_the_moderator_in_its_note() {
        assert_eq!(
            verdict_note(AppealVerdict::Accepted, "mod"),
            "Accepted by mod"
        );
        assert_eq!(
            verdict_note(AppealVerdict::Rejected, "mod"),
            "Rejected by mod"
        );
        assert_eq!(resolved_text(AppealVerdict::Accepted), "Appeal accepted.");
        assert_eq!(resolved_text(AppealVerdict::Rejected), "Appeal rejected.");
    }

    #[test]
    fn the_reason_is_read_from_the_form_and_a_blank_one_is_missing() {
        let form = |value: &str| -> Vec<ActionRow> {
            serde_json::from_value(serde_json::json!([{
                "type": 1,
                "components": [{
                    "type": 4,
                    "custom_id": REASON_INPUT,
                    "style": 2,
                    "value": value,
                }]
            }]))
            .expect("a well-formed form row")
        };
        assert_eq!(reason_of(&form("  I was wrong  ")), Some("I was wrong"));
        assert_eq!(reason_of(&form("   ")), None);
    }

    #[test]
    fn a_modal_without_the_reason_input_has_no_reason() {
        let rows: Vec<ActionRow> = serde_json::from_value(serde_json::json!([{
            "type": 1,
            "components": [{
                "type": 4,
                "custom_id": "other",
                "style": 2,
                "value": "text",
            }]
        }]))
        .expect("a well-formed form row");
        assert_eq!(reason_of(&rows), None);
    }
}
