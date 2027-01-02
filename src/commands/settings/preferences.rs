//! `/preferences`: the moderation switches of a server as commands, and the settings panel that sets them
//! with buttons and menus.

use std::fmt::Write as _;
use std::sync::Arc;

use anyhow::Result;
use poise::{ChoiceParameter, CreateReply};
use serenity::builder::{
    CreateActionRow, CreateButton, CreateEmbed, CreateSelectMenu, CreateSelectMenuKind,
    CreateSelectMenuOption,
};
use serenity::client::Context;
use serenity::model::application::{
    ButtonStyle, ComponentInteraction, ComponentInteractionDataKind,
};
use serenity::model::channel::{ChannelType, PartialChannel};
use serenity::model::colour::Colour;
use serenity::model::id::{ChannelId, GuildId};
use serenity::prelude::Mentionable;
use tracing::error;

use crate::app::App;
use crate::commands::shared::{self, Context as CommandContext};
use crate::discord::client::Error;
use crate::model::{ActionType, GuildPreferences};

use super::{MANAGE_REFUSAL, answer_privately, channel_exists, edit_message, managed_guild};

pub(super) const PREFIX: &str = "pref_";
const NAVIGATE_ID: &str = "pref_nav";
const AI_BUTTON_ID: &str = "pref_ai_toggle";
const REMOVE_ON_DELETE_BUTTON_ID: &str = "pref_remove_on_delete_toggle";
const APPEALS_BUTTON_ID: &str = "pref_appeals_toggle";
const ACTION_BUTTON_PREFIX: &str = "pref_action_";
const RULES_SELECT_ID: &str = "pref_rules_channel";
const AUDIT_SELECT_ID: &str = "pref_audit_channel";

const UPDATE_FAILED: &str = "Failed to update preference. Please try again.";
const RESET_FAILED: &str = "Failed to reset preferences. Please try again.";
const PANEL_COLOUR: Colour = Colour::new(0x00FFFF);

/// The panels of the settings message, one per category of switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Category {
    General,
    Actions,
    Flags,
}

impl Category {
    const ALL: [Self; 3] = [Self::General, Self::Actions, Self::Flags];

    fn value(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Actions => "actions",
            Self::Flags => "flags",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|category| category.value() == value)
    }

    fn title(self) -> &'static str {
        match self {
            Self::General => "Guild Preferences: General",
            Self::Actions => "Guild Preferences: Automated Actions",
            Self::Flags => "Guild Preferences: Feature Flags",
        }
    }

    fn nav_label(self) -> &'static str {
        match self {
            Self::General => "General Settings",
            Self::Actions => "Automated Actions",
            Self::Flags => "Feature Flags",
        }
    }

    fn nav_description(self) -> &'static str {
        match self {
            Self::General => "AI, Rules, Audit Logs",
            Self::Actions => "Toggles for Warn, Ban, etc.",
            Self::Flags => "Additional one-off toggles",
        }
    }
}

/// A switch that is flipped by a button or set by a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Toggle {
    Ai,
    RemoveOnDelete,
    Appeals,
    Action(ActionType),
}

impl Toggle {
    fn get(self, preferences: &GuildPreferences) -> bool {
        match self {
            Self::Ai => preferences.ai_enabled,
            Self::RemoveOnDelete => preferences.remove_on_delete,
            Self::Appeals => preferences.appeals_enabled,
            Self::Action(kind) => preferences.allows(kind),
        }
    }

    fn set(self, preferences: &mut GuildPreferences, on: bool) {
        match self {
            Self::Ai => preferences.ai_enabled = on,
            Self::RemoveOnDelete => preferences.remove_on_delete = on,
            Self::Appeals => preferences.appeals_enabled = on,
            Self::Action(kind) => preferences.set_allowed(kind, on),
        }
    }

    fn flip(self, preferences: &mut GuildPreferences) {
        let on = !self.get(preferences);
        self.set(preferences, on);
    }

    /// The category whose panel shows this switch.
    fn panel(self) -> Category {
        match self {
            Self::Ai | Self::Action(_) => Category::Actions,
            Self::RemoveOnDelete | Self::Appeals => Category::Flags,
        }
    }

    /// The reply to `/preferences` when asked for the current state.
    fn report(self, on: bool) -> String {
        match self {
            Self::Ai => format!(
                "AI moderation is currently **{}** for this guild.",
                word(on)
            ),
            Self::RemoveOnDelete => format!(
                "Remove-on-delete is currently **{}** for this guild (when disabled, deleted messages are still evaluated — catching ghost pings).",
                word(on)
            ),
            Self::Appeals => format!(
                "Moderation appeals are currently **{}** for this guild.",
                word(on)
            ),
            Self::Action(kind) => format!("The **{kind}** action is currently **{}**.", word(on)),
        }
    }

    /// The reply to `/preferences` after the state has been changed.
    fn updated(self, on: bool) -> String {
        match self {
            Self::Ai => format!("AI moderation has been **{}** for this guild.", word(on)),
            Self::RemoveOnDelete => {
                format!("Remove-on-delete has been **{}** for this guild.", word(on))
            }
            Self::Appeals => format!(
                "Moderation appeals have been **{}** for this guild.",
                word(on)
            ),
            Self::Action(kind) => format!("The **{kind}** action has been **{}**.", word(on)),
        }
    }
}

fn word(on: bool) -> &'static str {
    if on { "enabled" } else { "disabled" }
}

/// The two channels a server can configure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChannelSetting {
    Rules,
    Audit,
}

impl ChannelSetting {
    fn get(self, preferences: &GuildPreferences) -> Option<ChannelId> {
        match self {
            Self::Rules => preferences.rules_channel_id,
            Self::Audit => preferences.audit_log_channel_id,
        }
    }

    fn set(self, preferences: &mut GuildPreferences, channel: Option<ChannelId>) {
        match self {
            Self::Rules => preferences.rules_channel_id = channel,
            Self::Audit => preferences.audit_log_channel_id = channel,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Rules => "Rules channel",
            Self::Audit => "Audit log channel",
        }
    }
}

/// The moderation actions that `/preferences action` accepts.
#[derive(Debug, Clone, Copy, ChoiceParameter)]
pub(super) enum ActionChoice {
    #[name = "warn"]
    Warn,
    #[name = "timeout"]
    Timeout,
    #[name = "delete"]
    Delete,
    #[name = "kick"]
    Kick,
    #[name = "ban"]
    Ban,
}

impl ActionChoice {
    fn toggle(self) -> Toggle {
        Toggle::Action(match self {
            Self::Warn => ActionType::Warn,
            Self::Timeout => ActionType::Timeout,
            Self::Delete => ActionType::Delete,
            Self::Kick => ActionType::Kick,
            Self::Ban => ActionType::Ban,
        })
    }
}

/// Every action a server can switch on and off, in the order the settings panel shows them.
const PANEL_ACTIONS: [ActionType; 5] = [
    ActionType::Warn,
    ActionType::Delete,
    ActionType::Timeout,
    ActionType::Kick,
    ActionType::Ban,
];

#[poise::command(
    slash_command,
    subcommands(
        "ai",
        "rules_channel",
        "audit_channel",
        "settings",
        "reset",
        "action",
        "remove_on_delete",
        "appeals"
    ),
    subcommand_required
)]
/// Manage guild preferences and settings
pub async fn preferences(_ctx: CommandContext<'_>) -> Result<(), Error> {
    Ok(())
}

#[poise::command(slash_command)]
/// Enable or disable AI moderation (or view current setting)
pub async fn ai(
    ctx: CommandContext<'_>,
    #[description = "Enable or disable AI (leave empty to view current)"] enabled: Option<bool>,
) -> Result<(), Error> {
    toggle_command(ctx, Toggle::Ai, enabled).await
}

#[poise::command(slash_command)]
/// Set the rules channel for this guild (or view current channel)
pub async fn rules_channel(
    ctx: CommandContext<'_>,
    #[description = "Channel for rules (leave empty to view current)"] channel: Option<
        PartialChannel,
    >,
) -> Result<(), Error> {
    channel_command(
        ctx,
        ChannelSetting::Rules,
        channel.map(|channel| channel.id),
    )
    .await
}

#[poise::command(slash_command)]
/// Set the audit log channel for this guild (or view current channel)
pub async fn audit_channel(
    ctx: CommandContext<'_>,
    #[description = "Channel for audit logs (leave empty to view current)"] channel: Option<
        PartialChannel,
    >,
) -> Result<(), Error> {
    channel_command(
        ctx,
        ChannelSetting::Audit,
        channel.map(|channel| channel.id),
    )
    .await
}

#[poise::command(slash_command)]
/// View and manage guild preferences with a graphical interface
pub async fn settings(ctx: CommandContext<'_>) -> Result<(), Error> {
    let Some(guild) = managed_guild(ctx, MANAGE_REFUSAL).await? else {
        return Ok(());
    };
    let preferences = ctx.data().app.preferences(guild).await?;
    let reply = CreateReply::default()
        .embed(panel_embed(Category::General))
        .components(panel_components(&preferences, Category::General))
        .ephemeral(true);
    ctx.send(reply).await?;
    Ok(())
}

#[poise::command(slash_command)]
/// Reset all preferences to their default values
async fn reset(ctx: CommandContext<'_>) -> Result<(), Error> {
    let Some(guild) = managed_guild(ctx, MANAGE_REFUSAL).await? else {
        return Ok(());
    };
    let text = match ctx
        .data()
        .app
        .save_preferences(&GuildPreferences::new(guild))
        .await
    {
        Ok(()) => "All preferences have been reset to their default values.".to_owned(),
        Err(error) => {
            error!(guild = %guild, "could not reset the preferences: {error:#}");
            RESET_FAILED.to_owned()
        }
    };
    shared::reply(ctx, text).await
}

#[poise::command(slash_command)]
/// Enable or disable a specific moderation action (or view all actions)
pub async fn action(
    ctx: CommandContext<'_>,
    #[description = "The moderation action to toggle (leave empty to view all)"] action: Option<
        ActionChoice,
    >,
    #[description = "Enable or disable this action (leave empty to view current)"] enabled: Option<
        bool,
    >,
) -> Result<(), Error> {
    let Some(guild) = managed_guild(ctx, MANAGE_REFUSAL).await? else {
        return Ok(());
    };
    let app = &ctx.data().app;
    let text = match (action, enabled) {
        (None, None) => action_overview(app, guild).await,
        (None, Some(_)) => Ok("Please specify an action to enable or disable.".to_owned()),
        (Some(choice), None) => {
            let toggle = choice.toggle();
            app.preferences(guild)
                .await
                .map(|preferences| toggle.report(toggle.get(&preferences)))
        }
        (Some(choice), Some(on)) => {
            let toggle = choice.toggle();
            update(app, guild, |preferences| toggle.set(preferences, on))
                .await
                .map(|()| toggle.updated(on))
        }
    };
    let text = text.unwrap_or_else(|error| {
        error!(guild = %guild, "could not handle /preferences action: {error:#}");
        UPDATE_FAILED.to_owned()
    });
    shared::reply(ctx, text).await
}

#[poise::command(slash_command)]
/// Enable or disable removing deleted messages from the moderation queue (or view current setting)
pub async fn remove_on_delete(
    ctx: CommandContext<'_>,
    #[description = "true = remove on delete (old behavior); false = catch ghost pings (leave empty to view)"]
    enabled: Option<bool>,
) -> Result<(), Error> {
    toggle_command(ctx, Toggle::RemoveOnDelete, enabled).await
}

#[poise::command(slash_command)]
/// Enable or disable whether users can submit moderation appeals (or view current setting)
pub async fn appeals(
    ctx: CommandContext<'_>,
    #[description = "Allow or block moderation appeals (leave empty to view current)"]
    enabled: Option<bool>,
) -> Result<(), Error> {
    toggle_command(ctx, Toggle::Appeals, enabled).await
}

async fn toggle_command(
    ctx: CommandContext<'_>,
    toggle: Toggle,
    enabled: Option<bool>,
) -> Result<(), Error> {
    let Some(guild) = managed_guild(ctx, MANAGE_REFUSAL).await? else {
        return Ok(());
    };
    let app = &ctx.data().app;
    let text = match enabled {
        None => app
            .preferences(guild)
            .await
            .map(|preferences| toggle.report(toggle.get(&preferences))),
        Some(on) => update(app, guild, |preferences| toggle.set(preferences, on))
            .await
            .map(|()| toggle.updated(on)),
    };
    let text = text.unwrap_or_else(|error| {
        error!(guild = %guild, "could not handle the preference: {error:#}");
        UPDATE_FAILED.to_owned()
    });
    shared::reply(ctx, text).await
}

async fn channel_command(
    ctx: CommandContext<'_>,
    setting: ChannelSetting,
    channel: Option<ChannelId>,
) -> Result<(), Error> {
    let Some(guild) = managed_guild(ctx, MANAGE_REFUSAL).await? else {
        return Ok(());
    };
    let app = &ctx.data().app;
    let discord = ctx.serenity_context();
    let text = match channel {
        None => describe_channel(app, discord, guild, setting).await,
        Some(channel) => update(app, guild, |preferences| {
            setting.set(preferences, Some(channel));
        })
        .await
        .map(|()| format!("{} has been set to {}", setting.label(), channel.mention())),
    };
    let text = text.unwrap_or_else(|error| {
        error!(guild = %guild, "could not handle the channel preference: {error:#}");
        UPDATE_FAILED.to_owned()
    });
    shared::reply(ctx, text).await
}

/// Says which channel is configured, and whether it still exists.
async fn describe_channel(
    app: &App,
    discord: &Context,
    guild: GuildId,
    setting: ChannelSetting,
) -> Result<String> {
    let preferences = app.preferences(guild).await?;
    let label = setting.label();
    let Some(channel) = setting.get(&preferences) else {
        return Ok(format!("No {label} is currently configured."));
    };
    if channel_exists(app, discord, guild, channel).await? {
        Ok(format!("{label} is currently set to {}", channel.mention()))
    } else {
        Ok(format!(
            "{label} is configured but no longer exists (ID: `{channel}`)"
        ))
    }
}

async fn action_overview(app: &App, guild: GuildId) -> Result<String> {
    let preferences = app.preferences(guild).await?;
    let mut text = String::from("**Current Moderation Actions:**\n");
    for kind in PANEL_ACTIONS {
        let state = if Toggle::Action(kind).get(&preferences) {
            "✅ enabled"
        } else {
            "❌ disabled"
        };
        writeln!(text, "• **{kind}**: {state}")?;
    }
    Ok(text)
}

/// Loads the server's preferences, applies `change` and saves them. Preferences are read through the
/// cache, and saving invalidates it, so the change is what the next read sees.
async fn update(
    app: &App,
    guild: GuildId,
    change: impl FnOnce(&mut GuildPreferences),
) -> Result<()> {
    let mut preferences = app.preferences(guild).await?;
    change(&mut preferences);
    app.save_preferences(&preferences).await
}

/// One control on the settings panel that the panel's handler must understand.
#[derive(Debug, PartialEq, Eq)]
enum Control {
    Navigate,
    Flip(Toggle),
    Channel(ChannelSetting),
}

impl Control {
    fn parse(custom_id: &str) -> Option<Self> {
        match custom_id {
            NAVIGATE_ID => Some(Self::Navigate),
            AI_BUTTON_ID => Some(Self::Flip(Toggle::Ai)),
            REMOVE_ON_DELETE_BUTTON_ID => Some(Self::Flip(Toggle::RemoveOnDelete)),
            APPEALS_BUTTON_ID => Some(Self::Flip(Toggle::Appeals)),
            RULES_SELECT_ID => Some(Self::Channel(ChannelSetting::Rules)),
            AUDIT_SELECT_ID => Some(Self::Channel(ChannelSetting::Audit)),
            _ => custom_id
                .strip_prefix(ACTION_BUTTON_PREFIX)?
                .parse::<ActionType>()
                .ok()
                .filter(|kind| PANEL_ACTIONS.contains(kind))
                .map(|kind| Self::Flip(Toggle::Action(kind))),
        }
    }
}

/// Handles a press on the settings panel. The press has been acknowledged and the presser checked.
pub(super) async fn component(
    app: &Arc<App>,
    ctx: &Context,
    component: &ComponentInteraction,
) -> Result<()> {
    let Some(guild) = component.guild_id else {
        return Ok(());
    };
    let Some(control) = Control::parse(&component.data.custom_id) else {
        return Ok(());
    };
    let shown = match control {
        Control::Navigate => match &component.data.kind {
            ComponentInteractionDataKind::StringSelect { values } => values
                .first()
                .and_then(|value| Category::parse(value))
                .unwrap_or(Category::General),
            _ => Category::General,
        },
        Control::Flip(toggle) => {
            if let Err(error) = update(app, guild, |preferences| toggle.flip(preferences)).await {
                report_update_failure(ctx, component, guild, &error).await?;
            }
            toggle.panel()
        }
        Control::Channel(setting) => {
            if let ComponentInteractionDataKind::ChannelSelect { values } = &component.data.kind
                && let Some(&channel) = values.first()
                && let Err(error) = update(app, guild, |preferences| {
                    setting.set(preferences, Some(channel));
                })
                .await
            {
                report_update_failure(ctx, component, guild, &error).await?;
            }
            Category::General
        }
    };
    let preferences = app.preferences(guild).await?;
    edit_message(
        ctx,
        component,
        panel_embed(shown),
        panel_components(&preferences, shown),
    )
    .await
}

async fn report_update_failure(
    ctx: &Context,
    component: &ComponentInteraction,
    guild: GuildId,
    error: &anyhow::Error,
) -> Result<()> {
    error!(guild = %guild, "could not save a preference from the settings panel: {error:#}");
    answer_privately(ctx, component, UPDATE_FAILED).await
}

fn panel_embed(category: Category) -> CreateEmbed {
    CreateEmbed::new()
        .title(category.title())
        .description("Configure your moderation settings below.")
        .colour(PANEL_COLOUR)
}

/// The rows of the panel for `category`: its controls, then the menu that switches categories. Discord
/// allows at most five rows.
fn panel_components(preferences: &GuildPreferences, category: Category) -> Vec<CreateActionRow> {
    let mut rows = match category {
        Category::General => vec![
            channel_row(
                RULES_SELECT_ID,
                "Select Rules Channel",
                preferences.rules_channel_id,
            ),
            channel_row(
                AUDIT_SELECT_ID,
                "Select Audit Log Channel",
                preferences.audit_log_channel_id,
            ),
        ],
        Category::Actions => vec![
            CreateActionRow::Buttons(vec![toggle_button(Toggle::Ai, preferences)]),
            CreateActionRow::Buttons(
                PANEL_ACTIONS
                    .into_iter()
                    .map(|kind| toggle_button(Toggle::Action(kind), preferences))
                    .collect(),
            ),
        ],
        Category::Flags => vec![
            CreateActionRow::Buttons(vec![toggle_button(Toggle::RemoveOnDelete, preferences)]),
            CreateActionRow::Buttons(vec![toggle_button(Toggle::Appeals, preferences)]),
        ],
    };
    rows.push(navigation_row(category));
    rows
}

fn toggle_button(toggle: Toggle, preferences: &GuildPreferences) -> CreateButton {
    let on = toggle.get(preferences);
    let (id, label, style) = match toggle {
        Toggle::Ai => (
            AI_BUTTON_ID.to_owned(),
            format!("AI Moderation: {}", on_off(on)),
            success_if(on),
        ),
        // Catching ghost pings is the default, so it is the green state.
        Toggle::RemoveOnDelete => (
            REMOVE_ON_DELETE_BUTTON_ID.to_owned(),
            format!("Catch Ghost Pings: {}", on_off(!on)),
            success_if(!on),
        ),
        Toggle::Appeals => (
            APPEALS_BUTTON_ID.to_owned(),
            format!("Appeals: {}", on_off(on)),
            success_if(on),
        ),
        Toggle::Action(kind) => (
            format!("{ACTION_BUTTON_PREFIX}{}", kind.database_name()),
            kind.database_name().to_owned(),
            success_if(on),
        ),
    };
    CreateButton::new(id).label(label).style(style)
}

fn on_off(on: bool) -> &'static str {
    if on { "ON" } else { "OFF" }
}

fn success_if(on: bool) -> ButtonStyle {
    if on {
        ButtonStyle::Success
    } else {
        ButtonStyle::Danger
    }
}

fn channel_row(id: &str, placeholder: &str, selected: Option<ChannelId>) -> CreateActionRow {
    CreateActionRow::SelectMenu(
        CreateSelectMenu::new(
            id,
            CreateSelectMenuKind::Channel {
                channel_types: Some(vec![ChannelType::Text]),
                default_channels: selected.map(|channel| vec![channel]),
            },
        )
        .placeholder(placeholder),
    )
}

fn navigation_row(current: Category) -> CreateActionRow {
    let options = Category::ALL
        .into_iter()
        .map(|category| {
            CreateSelectMenuOption::new(category.nav_label(), category.value())
                .description(category.nav_description())
                .default_selection(category == current)
        })
        .collect();
    CreateActionRow::SelectMenu(CreateSelectMenu::new(
        NAVIGATE_ID,
        CreateSelectMenuKind::String { options },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUILD: GuildId = GuildId::new(5);
    const STYLE_SUCCESS: u64 = 3;
    const STYLE_DANGER: u64 = 4;

    fn custom_ids(rows: &[CreateActionRow]) -> Vec<String> {
        let value = serde_json::to_value(rows).expect("rows serialise");
        value
            .as_array()
            .expect("an array of rows")
            .iter()
            .flat_map(|row| row["components"].as_array().cloned().unwrap_or_default())
            .filter_map(|component| component["custom_id"].as_str().map(str::to_owned))
            .collect()
    }

    /// Discord refuses a message with more than five rows, more than five buttons in a row, a menu with
    /// more than 25 options, or a custom id longer than 100 characters.
    fn assert_within_discord_limits(rows: &[CreateActionRow]) {
        assert!(rows.len() <= 5, "{} rows", rows.len());
        let value = serde_json::to_value(rows).expect("rows serialise");
        for row in value.as_array().expect("an array of rows") {
            let components = row["components"].as_array().expect("components");
            assert!(
                components.len() <= 5,
                "{} components in one row",
                components.len()
            );
            for component in components {
                let id = component["custom_id"].as_str().expect("custom id");
                assert!(id.chars().count() <= 100, "{id}");
                if let Some(options) = component["options"].as_array() {
                    assert!(options.len() <= 25, "{} options", options.len());
                }
            }
        }
    }

    fn preferences() -> GuildPreferences {
        GuildPreferences::new(GUILD)
    }

    #[test]
    fn custom_ids_parse_to_their_controls() {
        assert_eq!(Control::parse("pref_nav"), Some(Control::Navigate));
        assert_eq!(
            Control::parse("pref_ai_toggle"),
            Some(Control::Flip(Toggle::Ai))
        );
        assert_eq!(
            Control::parse("pref_remove_on_delete_toggle"),
            Some(Control::Flip(Toggle::RemoveOnDelete))
        );
        assert_eq!(
            Control::parse("pref_appeals_toggle"),
            Some(Control::Flip(Toggle::Appeals))
        );
        assert_eq!(
            Control::parse("pref_rules_channel"),
            Some(Control::Channel(ChannelSetting::Rules))
        );
        assert_eq!(
            Control::parse("pref_audit_channel"),
            Some(Control::Channel(ChannelSetting::Audit))
        );
    }

    #[test]
    fn action_buttons_parse_case_insensitively_and_only_for_panel_actions() {
        assert_eq!(
            Control::parse("pref_action_WARN"),
            Some(Control::Flip(Toggle::Action(ActionType::Warn)))
        );
        assert_eq!(
            Control::parse("pref_action_ban"),
            Some(Control::Flip(Toggle::Action(ActionType::Ban)))
        );
        assert_eq!(Control::parse("pref_action_UNBAN"), None);
        assert_eq!(Control::parse("pref_action_NULL"), None);
        assert_eq!(Control::parse("pref_action_softban"), None);
    }

    #[test]
    fn other_ids_are_not_settings_controls() {
        assert_eq!(Control::parse("setup_nav"), None);
        assert_eq!(Control::parse("pref_unknown"), None);
        assert_eq!(Control::parse(""), None);
    }

    #[test]
    fn categories_parse_from_their_menu_values() {
        for category in Category::ALL {
            assert_eq!(Category::parse(category.value()), Some(category));
        }
        assert_eq!(Category::parse("Actions"), None);
    }

    #[test]
    fn the_actions_panel_shows_each_action_button_in_the_java_order() {
        let rows = panel_components(&preferences(), Category::Actions);
        assert_eq!(
            custom_ids(&rows),
            [
                "pref_ai_toggle",
                "pref_action_WARN",
                "pref_action_DELETE",
                "pref_action_TIMEOUT",
                "pref_action_KICK",
                "pref_action_BAN",
                "pref_nav",
            ]
        );
    }

    #[test]
    fn the_general_panel_has_both_channel_menus() {
        let rows = panel_components(&preferences(), Category::General);
        assert_eq!(
            custom_ids(&rows),
            ["pref_rules_channel", "pref_audit_channel", "pref_nav"]
        );
    }

    #[test]
    fn the_flags_panel_has_both_feature_toggles() {
        let rows = panel_components(&preferences(), Category::Flags);
        assert_eq!(
            custom_ids(&rows),
            [
                "pref_remove_on_delete_toggle",
                "pref_appeals_toggle",
                "pref_nav"
            ]
        );
    }

    #[test]
    fn every_panel_stays_within_discord_limits_in_every_state() {
        let mut preferences = preferences();
        preferences.rules_channel_id = Some(ChannelId::new(9));
        preferences.audit_log_channel_id = Some(ChannelId::new(10));
        for (ai, remove, appeals) in [(true, true, true), (false, false, false)] {
            preferences.ai_enabled = ai;
            preferences.remove_on_delete = remove;
            preferences.appeals_enabled = appeals;
            for category in Category::ALL {
                assert_within_discord_limits(&panel_components(&preferences, category));
            }
        }
    }

    #[test]
    fn the_ghost_ping_button_reads_on_while_deleted_messages_are_kept() {
        let kept = panel_components(&preferences(), Category::Flags);
        let value = serde_json::to_value(&kept).expect("rows serialise");
        let button = &value[0]["components"][0];
        assert_eq!(button["label"], "Catch Ghost Pings: ON");
        assert_eq!(button["style"], STYLE_SUCCESS);

        let mut removing = preferences();
        removing.remove_on_delete = true;
        let value = serde_json::to_value(panel_components(&removing, Category::Flags))
            .expect("rows serialise");
        assert_eq!(value[0]["components"][0]["label"], "Catch Ghost Pings: OFF");
        assert_eq!(value[0]["components"][0]["style"], STYLE_DANGER);
    }

    #[test]
    fn panel_titles_name_their_category() {
        assert_eq!(Category::General.title(), "Guild Preferences: General");
        assert_eq!(
            Category::Actions.title(),
            "Guild Preferences: Automated Actions"
        );
        assert_eq!(Category::Flags.title(), "Guild Preferences: Feature Flags");
    }

    #[test]
    fn replies_name_the_switch_and_its_state() {
        assert_eq!(
            Toggle::Ai.report(true),
            "AI moderation is currently **enabled** for this guild."
        );
        assert_eq!(
            Toggle::Appeals.updated(false),
            "Moderation appeals have been **disabled** for this guild."
        );
        assert_eq!(
            Toggle::Action(ActionType::Timeout).updated(true),
            "The **timeout** action has been **enabled**."
        );
    }

    #[test]
    fn a_toggle_flips_the_preference_it_names_and_no_other() {
        let mut preferences = preferences();
        Toggle::Action(ActionType::Kick).flip(&mut preferences);
        assert!(!preferences.allows(ActionType::Kick));
        assert!(preferences.allows(ActionType::Ban));
        assert!(preferences.ai_enabled);
        Toggle::RemoveOnDelete.flip(&mut preferences);
        assert!(preferences.remove_on_delete);
        assert!(preferences.appeals_enabled);
    }

    #[test]
    fn the_panel_opened_by_a_toggle_is_the_one_that_shows_it() {
        assert_eq!(Toggle::Ai.panel(), Category::Actions);
        assert_eq!(Toggle::Action(ActionType::Warn).panel(), Category::Actions);
        assert_eq!(Toggle::Appeals.panel(), Category::Flags);
        assert_eq!(Toggle::RemoveOnDelete.panel(), Category::Flags);
    }
}
