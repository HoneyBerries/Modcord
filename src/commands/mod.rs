//! The slash commands and the component and modal interactions. Each group of commands gets its own
//! module. None exist yet, so nothing is registered.

use poise::Command;

use crate::discord::client::{Data, Error};

pub fn all() -> Vec<Command<Data, Error>> {
    Vec::new()
}
