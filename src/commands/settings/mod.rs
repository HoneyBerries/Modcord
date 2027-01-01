//! `/preferences`, `/setup` and `/exclude`, and the buttons and menus their messages carry. Those messages
//! outlive a restart, so the custom ids defined here must stay exactly as the Java bot wrote them.

mod exclude;
mod preferences;
mod setup;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use poise::Command;
use serenity::builder::{
    CreateActionRow, CreateEmbed, CreateInteractionResponseFollowup, EditInteractionResponse,
};
use serenity::client::Context;
use serenity::model::application::{ComponentInteraction, Interaction};
use serenity::model::id::{ChannelId, GuildId};
use serenity::model::permissions::Permissions;
use tracing::{error, warn};

use crate::app::App;
use crate::commands::shared::{self, Context as CommandContext};
use crate::discord::client::{Data, Error};
use crate::moderation::timed;

/// Manage Server, which every settings command requires. Special users pass as well.
const MANAGE_PERMISSION: Permissions = Permissions::MANAGE_GUILD;
const SERVERS_ONLY: &str = "This command can only be used in servers!";
pub(super) const MANAGE_REFUSAL: &str =
    "You need the **Manage Server** permission or higher to use this command.";
const UNEXPECTED: &str = "An unexpected error occurred while processing the command.";

pub(super) fn commands() -> Vec<Command<Data, Error>> {
    vec![
        preferences::preferences(),
        setup::setup(),
        exclude::exclude(),
    ]
}

/// Presses on the panels this module creates. Each press is acknowledged first, then checked against the
/// presser's permissions, then handled by the panel that owns the custom id.
pub(super) async fn interaction(app: &Arc<App>, ctx: &Context, interaction: &Interaction) {
    let Interaction::Component(component) = interaction else {
        return;
    };
    let id = component.data.custom_id.as_str();
    if !(id.starts_with(preferences::PREFIX) || id.starts_with(setup::PREFIX)) {
        return;
    }
    if let Err(error) = respond(app, ctx, component).await {
        error!(custom_id = id, "could not handle the press: {error:#}");
        if let Err(reply_error) = answer_privately(ctx, component, UNEXPECTED).await {
            warn!("could not tell the user that the press failed: {reply_error:#}");
        }
    }
}

async fn respond(app: &Arc<App>, ctx: &Context, component: &ComponentInteraction) -> Result<()> {
    acknowledge(ctx, component).await?;
    if !may_manage(app, component).await {
        return answer_privately(ctx, component, MANAGE_REFUSAL).await;
    }
    if component.data.custom_id.starts_with(preferences::PREFIX) {
        preferences::component(app, ctx, component).await
    } else {
        setup::component(app, ctx, component).await
    }
}

/// Defers the reply first, because the checks read the database. Returns the server when the invoker may
/// manage it; otherwise the refusal is the reply and `None` comes back.
pub(super) async fn managed_guild(
    ctx: CommandContext<'_>,
    refusal: &str,
) -> Result<Option<GuildId>> {
    ctx.defer_ephemeral().await?;
    let Some(guild) = ctx.guild_id() else {
        shared::reply(ctx, SERVERS_ONLY).await?;
        return Ok(None);
    };
    if !shared::allowed(ctx, MANAGE_PERMISSION).await {
        shared::reply(ctx, refusal).await?;
        return Ok(None);
    }
    Ok(Some(guild))
}

/// The same check as [`managed_guild`] for a press, which carries the presser's permissions with it.
async fn may_manage(app: &App, component: &ComponentInteraction) -> bool {
    let held = component
        .member
        .as_ref()
        .and_then(|member| member.permissions);
    held.is_some_and(|held| shared::grants(held, MANAGE_PERMISSION))
        || shared::is_special(app, component.user.id).await
}

/// Whether the server still has the channel. The server's own channel list is asked for, not the cache,
/// so a channel created since startup is not reported as missing.
async fn channel_exists(
    app: &App,
    ctx: &Context,
    guild: GuildId,
    channel: ChannelId,
) -> Result<bool> {
    let channels = timed(discord_timeout(app), guild.channels(&ctx.http))
        .await
        .context("could not list the server's channels")?;
    Ok(channels.contains_key(&channel))
}

fn discord_timeout(app: &App) -> Duration {
    app.config.moderation.discord_request_timeout
}

/// Acknowledges a press without changing its message, so Discord does not show the press as failed while
/// the settings are read and saved. The message is changed afterwards with [`edit_message`].
async fn acknowledge(ctx: &Context, component: &ComponentInteraction) -> Result<()> {
    component
        .defer(ctx)
        .await
        .context("could not acknowledge the press")
}

/// Replaces the embed and components of the message the press came from.
async fn edit_message(
    ctx: &Context,
    component: &ComponentInteraction,
    embed: CreateEmbed,
    rows: Vec<CreateActionRow>,
) -> Result<()> {
    component
        .edit_response(
            ctx,
            EditInteractionResponse::new().embed(embed).components(rows),
        )
        .await
        .context("could not update the message")?;
    Ok(())
}

/// Tells only the presser something, in a message of its own.
async fn answer_privately(
    ctx: &Context,
    component: &ComponentInteraction,
    text: &str,
) -> Result<()> {
    component
        .create_followup(
            ctx,
            CreateInteractionResponseFollowup::new()
                .content(text)
                .ephemeral(true),
        )
        .await
        .context("could not answer the presser")?;
    Ok(())
}
