//! `/exclude`: the users, roles and channels that automated moderation leaves alone.

use std::collections::HashMap;

use anyhow::Result;
use serenity::model::channel::{ChannelType, PartialChannel};
use serenity::model::guild::Role;
use serenity::model::id::{ChannelId, GuildId, RoleId, UserId};
use serenity::model::user::User;
use serenity::prelude::Mentionable;
use tracing::error;

use crate::app::App;
use crate::commands::shared::{self, Context as CommandContext};
use crate::discord::client::Error;
use crate::model::Exempt;
use crate::moderation::{error_code, timed};

use super::managed_guild;

/// The check is Manage Server, but the refusal names Administrator, as it always has.
const ADMINISTRATOR_REFUSAL: &str = "You need **Administrator** permissions to use this command.";
const UNEXPECTED: &str = "An unexpected error occurred. Please try again.";
/// What Discord answers for a member who is not in the server.
const UNKNOWN_MEMBER: isize = 10_007;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verb {
    Add,
    Remove,
}

/// One thing the command was asked to change. A channel of a kind that cannot carry messages is refused
/// rather than excluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Planned {
    Exclude(Exempt),
    Unexcludable(ChannelId),
}

#[poise::command(
    slash_command,
    subcommands("add", "remove", "list"),
    subcommand_required
)]
/// Manage moderation exclusions
pub async fn exclude(_ctx: CommandContext<'_>) -> Result<(), Error> {
    Ok(())
}

#[poise::command(slash_command)]
/// Exclude users, roles, and/or channels from moderation
pub async fn add(
    ctx: CommandContext<'_>,
    #[description = "Target user"] user: Option<User>,
    #[description = "Target role"] role: Option<Role>,
    #[description = "Target channel"] channel: Option<PartialChannel>,
) -> Result<(), Error> {
    change(ctx, Verb::Add, user, role, channel).await
}

#[poise::command(slash_command)]
/// Remove users, roles, and/or channels from exclusion
pub async fn remove(
    ctx: CommandContext<'_>,
    #[description = "Target user"] user: Option<User>,
    #[description = "Target role"] role: Option<Role>,
    #[description = "Target channel"] channel: Option<PartialChannel>,
) -> Result<(), Error> {
    change(ctx, Verb::Remove, user, role, channel).await
}

#[poise::command(slash_command)]
/// Show excluded users, roles, and channels
pub async fn list(ctx: CommandContext<'_>) -> Result<(), Error> {
    let Some(guild) = managed_guild(ctx, ADMINISTRATOR_REFUSAL).await? else {
        return Ok(());
    };
    let text = match listing(ctx, guild).await {
        Ok(text) => text,
        Err(error) => {
            error!(guild = %guild, "could not list the exclusions: {error:#}");
            UNEXPECTED.to_owned()
        }
    };
    shared::reply(ctx, text).await
}

async fn change(
    ctx: CommandContext<'_>,
    verb: Verb,
    user: Option<User>,
    role: Option<Role>,
    channel: Option<PartialChannel>,
) -> Result<(), Error> {
    let Some(guild) = managed_guild(ctx, ADMINISTRATOR_REFUSAL).await? else {
        return Ok(());
    };
    let planned = plan(
        user.map(|user| user.id),
        role.map(|role| role.id),
        channel.as_ref(),
    );
    if planned.is_empty() {
        return shared::reply(ctx, "Please provide at least one user, role, or channel.").await;
    }

    let app = &ctx.data().app;
    let mut lines = Vec::with_capacity(planned.len());
    for entry in planned {
        let line = match entry {
            Planned::Exclude(target) => {
                let applied = apply(app, verb, guild, target).await;
                outcome(verb, target, applied)
            }
            Planned::Unexcludable(channel) => {
                format!("✗ Channel type cannot be excluded: {}", channel.mention())
            }
        };
        lines.push(line);
    }
    shared::reply(ctx, lines.join("\n")).await
}

/// Applies one change. A failure is logged and reported back as not applied, so the other changes in the
/// same command still go ahead.
async fn apply(app: &App, verb: Verb, guild: GuildId, target: Exempt) -> bool {
    let result = match verb {
        Verb::Add => app.add_exemption(guild, target).await,
        Verb::Remove => app.remove_exemption(guild, target).await,
    };
    match result {
        Ok(()) => true,
        Err(error) => {
            error!(guild = %guild, ?verb, ?target, "could not change an exclusion: {error:#}");
            false
        }
    }
}

/// Decides what a command asked for, in the order the command lists its options.
fn plan(
    user: Option<UserId>,
    role: Option<RoleId>,
    channel: Option<&PartialChannel>,
) -> Vec<Planned> {
    let mut planned = Vec::new();
    if let Some(user) = user {
        planned.push(Planned::Exclude(Exempt::User(user)));
    }
    if let Some(role) = role {
        planned.push(Planned::Exclude(Exempt::Role(role)));
    }
    if let Some(channel) = channel {
        planned.push(if can_be_excluded(channel.kind) {
            Planned::Exclude(Exempt::Channel(channel.id))
        } else {
            Planned::Unexcludable(channel.id)
        });
    }
    planned
}

/// Channels that carry messages, which is what the moderation looks at.
fn can_be_excluded(kind: ChannelType) -> bool {
    matches!(
        kind,
        ChannelType::Text
            | ChannelType::News
            | ChannelType::Voice
            | ChannelType::NewsThread
            | ChannelType::PublicThread
            | ChannelType::PrivateThread
    )
}

fn outcome(verb: Verb, target: Exempt, applied: bool) -> String {
    let (label, mention) = describe(target);
    match (verb, applied) {
        (Verb::Add, true) => format!("✓ Excluded {label} {mention}"),
        (Verb::Add, false) => format!("✗ Failed to exclude {label} {mention}"),
        (Verb::Remove, true) => format!("✓ Removed exclusion for {label} {mention}"),
        (Verb::Remove, false) => format!("✗ Failed to remove {label} exclusion: {mention}"),
    }
}

fn describe(target: Exempt) -> (&'static str, String) {
    match target {
        Exempt::User(user) => ("user", user.mention().to_string()),
        Exempt::Role(role) => ("role", role.mention().to_string()),
        Exempt::Channel(channel) => ("channel", channel.mention().to_string()),
    }
}

async fn listing(ctx: CommandContext<'_>, guild: GuildId) -> Result<String> {
    let app = &ctx.data().app;
    let discord = ctx.serenity_context();
    let limit = app.config.moderation.discord_request_timeout;
    let exclusions = app.exemptions(guild).await?;
    if exclusions.users.is_empty() && exclusions.roles.is_empty() && exclusions.channels.is_empty()
    {
        return Ok("There are no excluded users, roles, or channels in this server.".to_owned());
    }

    let mut users = Vec::with_capacity(exclusions.users.len());
    for &user in &exclusions.users {
        let listed = match timed(limit, guild.member(discord, user)).await {
            Ok(_) => "",
            Err(error) if error_code(&error) == Some(UNKNOWN_MEMBER) => {
                " (not in server or deleted user)"
            }
            Err(error) => return Err(error.into()),
        };
        users.push(format!("- {}{listed}", user.mention()));
    }

    let guild_roles = if exclusions.roles.is_empty() {
        HashMap::new()
    } else {
        timed(limit, guild.roles(&discord.http)).await?
    };
    let roles: Vec<String> = exclusions
        .roles
        .iter()
        .map(|role| {
            let gone = if guild_roles.contains_key(role) {
                ""
            } else {
                " (deleted role)"
            };
            format!("- {}{gone}", role.mention())
        })
        .collect();

    let guild_channels = if exclusions.channels.is_empty() {
        HashMap::new()
    } else {
        timed(limit, guild.channels(&discord.http)).await?
    };
    let channels: Vec<String> = exclusions
        .channels
        .iter()
        .map(|channel| {
            let gone = if guild_channels.contains_key(channel) {
                ""
            } else {
                " (deleted channel)"
            };
            format!("- {}{gone}", channel.mention())
        })
        .collect();

    Ok(render_listing(&users, &roles, &channels))
}

/// Discord's limit for one message.
const MESSAGE_LIMIT: usize = 2000;

/// The listing, shortened if it would not fit in one message. Entries are dropped from the end of the
/// longest section until it fits, and each section says how many it left out.
fn render_listing(users: &[String], roles: &[String], channels: &[String]) -> String {
    let sections = [users, roles, channels];
    let mut shown = sections.map(<[String]>::len);
    loop {
        let text = render(sections, shown);
        if text.chars().count() <= MESSAGE_LIMIT || shown.iter().all(|&count| count == 0) {
            return text;
        }
        let longest = (0..shown.len())
            .max_by_key(|&index| shown[index])
            .unwrap_or(0);
        shown[longest] -= 1;
    }
}

fn render(sections: [&[String]; 3], shown: [usize; 3]) -> String {
    format!(
        "**Excluded users (highest priority):**\n{}\n\n**Excluded roles:**\n{}\n\n**Excluded channels:**\n{}",
        section(sections[0], shown[0]),
        section(sections[1], shown[1]),
        section(sections[2], shown[2])
    )
}

/// The first `shown` entries, then a line saying how many were left out.
fn section(lines: &[String], shown: usize) -> String {
    if lines.is_empty() {
        return "None".to_owned();
    }
    let mut rows = lines[..shown].to_vec();
    let hidden = lines.len() - shown;
    if hidden > 0 {
        rows.push(format!("and {hidden} more"));
    }
    rows.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_channels_that_carry_messages_can_be_excluded() {
        for kind in [
            ChannelType::Text,
            ChannelType::News,
            ChannelType::Voice,
            ChannelType::PublicThread,
        ] {
            assert!(can_be_excluded(kind), "{kind:?}");
        }
        for kind in [
            ChannelType::Category,
            ChannelType::Forum,
            ChannelType::Private,
        ] {
            assert!(!can_be_excluded(kind), "{kind:?}");
        }
    }

    #[test]
    fn the_plan_keeps_the_option_order_and_refuses_unmessageable_channels() {
        let category: PartialChannel = serde_json::from_value(serde_json::json!({
            "id": "3", "type": 4, "name": "general"
        }))
        .expect("a partial channel");
        let planned = plan(Some(UserId::new(1)), Some(RoleId::new(2)), Some(&category));
        assert_eq!(
            planned,
            [
                Planned::Exclude(Exempt::User(UserId::new(1))),
                Planned::Exclude(Exempt::Role(RoleId::new(2))),
                Planned::Unexcludable(ChannelId::new(3)),
            ]
        );
        assert!(plan(None, None, None).is_empty());
    }

    #[test]
    fn outcomes_say_what_happened_to_what() {
        let user = Exempt::User(UserId::new(10));
        let channel = Exempt::Channel(ChannelId::new(20));
        assert_eq!(outcome(Verb::Add, user, true), "✓ Excluded user <@10>");
        assert_eq!(
            outcome(Verb::Add, channel, false),
            "✗ Failed to exclude channel <#20>"
        );
        assert_eq!(
            outcome(Verb::Remove, Exempt::Role(RoleId::new(30)), true),
            "✓ Removed exclusion for role <@&30>"
        );
        assert_eq!(
            outcome(Verb::Remove, user, false),
            "✗ Failed to remove user exclusion: <@10>"
        );
    }

    #[test]
    fn an_empty_section_is_written_as_none() {
        let text = render_listing(&[], &[], &[]);
        assert_eq!(
            text,
            "**Excluded users (highest priority):**\nNone\n\n**Excluded roles:**\nNone\n\n**Excluded channels:**\nNone"
        );
    }

    #[test]
    fn entries_are_listed_one_per_line() {
        let text = render_listing(
            &[
                "- <@1>".to_owned(),
                "- <@2> (not in server or deleted user)".to_owned(),
            ],
            &["- <@&3> (deleted role)".to_owned()],
            &[],
        );
        assert_eq!(
            text,
            "**Excluded users (highest priority):**\n- <@1>\n- <@2> (not in server or deleted user)\n\n**Excluded roles:**\n- <@&3> (deleted role)\n\n**Excluded channels:**\nNone"
        );
    }

    #[test]
    fn a_listing_too_long_for_one_message_says_how_many_are_left_out() {
        let users: Vec<String> = (0..400).map(|id| format!("- <@{id}>")).collect();
        let text = render_listing(&users, &[], &[]);
        assert!(text.chars().count() <= MESSAGE_LIMIT);
        assert!(text.contains("- <@0>\n"));
        let shown = text.matches("- <@").count();
        assert!(text.contains(&format!("and {} more", 400 - shown)));
    }
}
