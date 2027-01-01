//! What every command group needs: who may use a command, and how to answer privately.

use poise::CreateReply;
use serenity::model::id::UserId;
use serenity::model::permissions::Permissions;
use tracing::warn;

use crate::app::App;
use crate::discord::client::{Data, Error};

pub(super) type Context<'a> = poise::Context<'a, Data, Error>;

/// Whether the user is listed as a special user, who passes every permission check. An unreadable
/// list counts as not listed.
pub(super) async fn is_special(app: &App, user: UserId) -> bool {
    app.db.is_special_user(user).await.unwrap_or_else(|error| {
        warn!(user = %user, "could not read the special users: {error:#}");
        false
    })
}

/// Whether a member holding `held` has any of the `required` permissions. Administrators have all.
pub(super) fn grants(held: Permissions, required: Permissions) -> bool {
    held.contains(Permissions::ADMINISTRATOR) || held.intersects(required)
}

/// [`grants`] for the user of a slash command, letting special users through.
pub(super) async fn allowed(ctx: Context<'_>, required: Permissions) -> bool {
    let held = ctx
        .author_member()
        .await
        .and_then(|member| member.permissions);
    held.is_some_and(|held| grants(held, required))
        || is_special(&ctx.data().app, ctx.author().id).await
}

/// Answers so that only the user who ran the command sees it.
pub(super) async fn reply(ctx: Context<'_>, text: impl Into<String>) -> Result<(), Error> {
    ctx.send(CreateReply::default().content(text).ephemeral(true))
        .await?;
    Ok(())
}
