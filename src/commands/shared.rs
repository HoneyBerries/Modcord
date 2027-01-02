//! What every command group needs: who may use a command, and how to answer privately.

use poise::CreateReply;
use serenity::model::application::ComponentInteraction;
use serenity::model::id::{GuildId, UserId};
use serenity::model::permissions::Permissions;
use tracing::warn;

use crate::app::App;
use crate::discord::client::{Data, Error};

pub(super) type Context<'a> = poise::Context<'a, Data, Error>;

/// Whether the user is listed as a special user, who passes every permission check. An unreadable
/// list counts as not listed.
pub(super) async fn is_special(app: &App, user: UserId) -> bool {
    app.database
        .is_special_user(user)
        .await
        .unwrap_or_else(|error| {
            warn!(user = %user, "could not read the special users: {error:#}");
            false
        })
}

/// Whether a member holding `held` has any of the `required` permissions. Administrators have all.
fn grants(held: Permissions, required: Permissions) -> bool {
    held.contains(Permissions::ADMINISTRATOR) || held.intersects(required)
}

/// Whether the user of a slash command may use it: they hold `required`, or they are special.
async fn allowed(ctx: Context<'_>, required: Permissions) -> bool {
    let held = ctx
        .author_member()
        .await
        .and_then(|member| member.permissions);
    held.is_some_and(|held| grants(held, required))
        || is_special(&ctx.data().app, ctx.author().id).await
}

/// Whether the user of a button or menu press may use it. The press carries the presser's
/// permissions, so nothing is fetched.
pub(super) async fn pressed_allowed(
    app: &App,
    press: &ComponentInteraction,
    required: Permissions,
) -> bool {
    let held = press.member.as_ref().and_then(|member| member.permissions);
    held.is_some_and(|held| grants(held, required)) || is_special(app, press.user.id).await
}

/// Acknowledges a slash command, then checks that it came from a server and that its user may use it.
/// Replies with `outside_server` or `denied` and returns `None` when either check fails.
pub(super) async fn guild_for(
    ctx: Context<'_>,
    required: Permissions,
    outside_server: &str,
    denied: &str,
) -> Result<Option<GuildId>, Error> {
    ctx.defer_ephemeral().await?;
    let Some(guild) = ctx.guild_id() else {
        reply(ctx, outside_server).await?;
        return Ok(None);
    };
    if !allowed(ctx, required).await {
        reply(ctx, denied).await?;
        return Ok(None);
    }
    Ok(Some(guild))
}

/// Answers so that only the user who ran the command sees it.
pub(super) async fn reply(ctx: Context<'_>, text: impl Into<String>) -> Result<(), Error> {
    ctx.send(CreateReply::default().content(text).ephemeral(true))
        .await?;
    Ok(())
}
