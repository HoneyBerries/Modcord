//! The slash commands and the component and modal interactions. Each group of commands has its own
//! module.

mod appeal;
mod general;
mod moderation;
mod settings;
mod shared;

use std::sync::Arc;

use poise::Command;
use serenity::client::Context;
use serenity::model::application::Interaction;

use crate::app::App;
use crate::discord::client::{Data, Error};

pub fn all() -> Vec<Command<Data, Error>> {
    [
        general::commands(),
        settings::commands(),
        moderation::commands(),
        appeal::commands(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Buttons, select menus and modals. Each module acts only on its own custom ids.
pub async fn interaction(app: &Arc<App>, ctx: &Context, interaction: &Interaction) {
    general::interaction(app, ctx, interaction).await;
    settings::interaction(app, ctx, interaction).await;
    moderation::interaction(app, ctx, interaction).await;
    appeal::interaction(app, ctx, interaction).await;
}
