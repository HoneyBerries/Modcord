use std::sync::Arc;

use poise::Command;
use serenity::client::Context;
use serenity::model::application::Interaction;

use crate::app::App;
use crate::discord::client::{Data, Error};

pub(super) fn commands() -> Vec<Command<Data, Error>> {
    Vec::new()
}

pub(super) async fn interaction(_app: &Arc<App>, _ctx: &Context, _interaction: &Interaction) {}
