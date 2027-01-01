//! `/setup`: a checklist of what Modcord needs in a server, in three pages. Reading the server is kept
//! apart from building the report, so the report can be tested without Discord.

use std::sync::Arc;

use anyhow::{Result, anyhow};
use poise::CreateReply;
use serenity::builder::{
    CreateActionRow, CreateButton, CreateEmbed, CreateEmbedFooter, CreateSelectMenu,
    CreateSelectMenuKind, CreateSelectMenuOption,
};
use serenity::client::Context;
use serenity::model::application::{
    ButtonStyle, ComponentInteraction, ComponentInteractionDataKind,
};
use serenity::model::colour::Colour;
use serenity::model::id::{ChannelId, GuildId, RoleId};
use serenity::model::permissions::Permissions;
use serenity::prelude::Mentionable;

use crate::app::App;
use crate::commands::shared::Context as CommandContext;
use crate::discord::client::Error;
use crate::model::GuildPreferences;

use super::{MANAGE_REFUSAL, edit_message, managed_guild};

pub(super) const PREFIX: &str = "setup_";
const NAVIGATE_ID: &str = "setup_nav";
const RECHECK_PREFIX: &str = "setup_recheck:";

/// How many roles above the bot are named before the rest are only counted.
const MAX_ROLES_LISTED: usize = 5;
const OK: &str = "✅ ";
const BAD: &str = "❌ ";
const WARN: &str = "⚠️ ";
const GREEN: Colour = Colour::new(0x00FF00);
const ORANGE: Colour = Colour::new(0xFFC800);
const CYAN: Colour = Colour::new(0x00FFFF);

/// Each permission Modcord can need, with the name Discord shows for it. The checklist lists them in
/// this order.
const PERMISSION_NAMES: [(Permissions, &str); 8] = [
    (Permissions::VIEW_CHANNEL, "View Channels"),
    (Permissions::READ_MESSAGE_HISTORY, "Read Message History"),
    (Permissions::SEND_MESSAGES, "Send Messages"),
    (Permissions::EMBED_LINKS, "Embed Links"),
    (Permissions::MANAGE_MESSAGES, "Manage Messages"),
    (Permissions::MODERATE_MEMBERS, "Timeout Members"),
    (Permissions::KICK_MEMBERS, "Kick Members"),
    (Permissions::BAN_MEMBERS, "Ban Members"),
];

const RULES_NEEDS: Permissions = Permissions::VIEW_CHANNEL;
const AUDIT_NEEDS: Permissions = Permissions::VIEW_CHANNEL
    .union(Permissions::SEND_MESSAGES)
    .union(Permissions::EMBED_LINKS);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Page {
    Status,
    Permissions,
    Guide,
}

impl Page {
    const ALL: [Self; 3] = [Self::Status, Self::Permissions, Self::Guide];

    fn value(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Permissions => "permissions",
            Self::Guide => "guide",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|page| page.value() == value)
    }

    fn nav_label(self) -> &'static str {
        match self {
            Self::Status => "Status",
            Self::Permissions => "Permissions detail",
            Self::Guide => "How to use Modcord",
        }
    }

    fn nav_description(self) -> &'static str {
        match self {
            Self::Status => "Is Modcord ready to moderate?",
            Self::Permissions => "What's missing and how to fix it",
            Self::Guide => "A quick overview for admins",
        }
    }
}

/// The permissions Modcord needs for the actions the server has switched on.
pub(super) fn required_permissions(preferences: &GuildPreferences) -> Permissions {
    let mut required = Permissions::VIEW_CHANNEL
        | Permissions::READ_MESSAGE_HISTORY
        | Permissions::SEND_MESSAGES
        | Permissions::EMBED_LINKS;
    if preferences.auto_delete {
        required |= Permissions::MANAGE_MESSAGES;
    }
    if preferences.auto_timeout {
        required |= Permissions::MODERATE_MEMBERS;
    }
    if preferences.auto_kick {
        required |= Permissions::KICK_MEMBERS;
    }
    if preferences.auto_ban {
        required |= Permissions::BAN_MEMBERS;
    }
    required
}

/// What the report is built from. Everything here was read from Discord, and nothing is read again
/// while the report is made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Facts {
    pub ai_enabled: bool,
    pub required: Permissions,
    /// The bot's permissions across the whole server.
    pub granted: Permissions,
    pub rules: ChannelFact,
    pub audit: ChannelFact,
    /// Names of the roles above the bot's highest role, highest first. Managed roles and `@everyone`
    /// are left out, because the bot cannot move them.
    pub roles_above: Vec<String>,
    /// The bot's highest role, or `@everyone` when it has none.
    pub top_role: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChannelFact {
    NotSet,
    Gone(ChannelId),
    Found {
        id: ChannelId,
        /// The bot's permissions in this channel, overwrites included.
        granted: Permissions,
    },
}

/// One line of a page, already carrying its marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Line {
    ok: bool,
    text: String,
}

impl Line {
    fn ok(text: impl AsRef<str>) -> Self {
        Self {
            ok: true,
            text: format!("{OK}{}", text.as_ref()),
        }
    }

    fn bad(text: impl AsRef<str>) -> Self {
        Self {
            ok: false,
            text: format!("{BAD}{}", text.as_ref()),
        }
    }

    fn warn(text: impl AsRef<str>) -> Self {
        Self {
            ok: false,
            text: format!("{WARN}{}", text.as_ref()),
        }
    }
}

/// Everything the three pages show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Report {
    configuration: Vec<Line>,
    permissions: Line,
    role_order: Line,
    required: Vec<Line>,
    roles_detail: Line,
    issues: usize,
}

impl Report {
    pub(super) fn from_facts(facts: &Facts) -> Self {
        let configuration = vec![
            if facts.ai_enabled {
                Line::ok("AI moderation on")
            } else {
                Line::bad("AI moderation off. Fix: `/preferences ai`")
            },
            channel_line(
                &facts.rules,
                "Rules channel",
                "/preferences rules_channel",
                RULES_NEEDS,
            ),
            channel_line(
                &facts.audit,
                "Audit channel",
                "/preferences audit_channel",
                AUDIT_NEEDS,
            ),
        ];

        let missing = missing_permissions(facts.required, facts.granted);
        let permissions = if missing.is_empty() {
            Line::ok("All granted")
        } else {
            Line::bad(format!("Missing {}", missing.join(", ")))
        };
        let above = facts.roles_above.len();
        let role_order = if above == 0 {
            Line::ok("No roles above Modcord")
        } else {
            Line::warn(format!("{above} role(s) above Modcord"))
        };

        let mut required: Vec<(&str, Line)> = PERMISSION_NAMES
            .into_iter()
            .filter(|(permission, _)| facts.required.contains(*permission))
            .map(|(_, name)| {
                let line = if missing.contains(&name) {
                    Line::bad(format!("{name}: Server Settings > Roles > Modcord"))
                } else {
                    Line::ok(name)
                };
                (name, line)
            })
            .collect();
        required.sort_by_key(|(name, _)| *name);

        let issues = configuration
            .iter()
            .chain([&permissions, &role_order])
            .filter(|line| !line.ok)
            .count();

        Self {
            configuration,
            permissions,
            role_order,
            required: required.into_iter().map(|(_, line)| line).collect(),
            roles_detail: roles_detail(facts),
            issues,
        }
    }
}

/// The permissions the bot lacks, by name, in checklist order. An administrator lacks nothing.
fn missing_permissions(required: Permissions, granted: Permissions) -> Vec<&'static str> {
    if granted.contains(Permissions::ADMINISTRATOR) {
        return Vec::new();
    }
    PERMISSION_NAMES
        .into_iter()
        .filter(|(permission, _)| required.contains(*permission) && !granted.contains(*permission))
        .map(|(_, name)| name)
        .collect()
}

fn channel_line(fact: &ChannelFact, label: &str, fix: &str, needs: Permissions) -> Line {
    match *fact {
        ChannelFact::NotSet => Line::bad(format!("{label} not set. Fix: `{fix}`")),
        ChannelFact::Gone(id) => {
            Line::bad(format!("{label} <#{id}> no longer exists. Fix: `{fix}`"))
        }
        ChannelFact::Found { id, granted } => {
            let lacking: Vec<&str> = PERMISSION_NAMES
                .into_iter()
                .filter(|(permission, _)| {
                    needs.contains(*permission) && !granted.contains(*permission)
                })
                .map(|(_, name)| name)
                .collect();
            if lacking.is_empty() {
                Line::ok(format!("{label} {}", id.mention()))
            } else {
                Line::bad(format!(
                    "{label} {}: bot lacks {}",
                    id.mention(),
                    lacking.join(", ")
                ))
            }
        }
    }
}

fn roles_detail(facts: &Facts) -> Line {
    if facts.roles_above.is_empty() {
        return Line::ok("No roles rank above Modcord.");
    }
    let listed = facts
        .roles_above
        .iter()
        .take(MAX_ROLES_LISTED)
        .map(|name| format!("**{name}**"))
        .collect::<Vec<_>>()
        .join(", ");
    let more = facts.roles_above.len().saturating_sub(MAX_ROLES_LISTED);
    let more = if more == 0 {
        String::new()
    } else {
        format!(" and {more} more")
    };
    Line::warn(format!(
        "Above **{}**: {listed}{more}\nDrag Modcord above them in Server Settings > Roles.",
        facts.top_role
    ))
}

fn status_embed(report: &Report) -> CreateEmbed {
    let (description, colour) = if report.issues == 0 {
        (Line::ok("All good").text, GREEN)
    } else {
        (
            Line::warn(format!("{} thing(s) need attention", report.issues)).text,
            ORANGE,
        )
    };
    let configuration = report
        .configuration
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    CreateEmbed::new()
        .title("Modcord Setup · Status")
        .description(description)
        .colour(colour)
        .field("Configuration", configuration, false)
        .field("Permissions", &report.permissions.text, false)
        .field("Role order", &report.role_order.text, false)
        .footer(CreateEmbedFooter::new("Use the menu below for details"))
}

fn permissions_embed(report: &Report) -> CreateEmbed {
    let needed = report
        .required
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    CreateEmbed::new()
        .title("Modcord Setup · Permissions")
        .colour(CYAN)
        .field("Needed for your enabled actions", needed, false)
        .field("Role order", &report.roles_detail.text, false)
        .footer(CreateEmbedFooter::new(
            "The server owner can never be punished by a bot.",
        ))
}

fn guide_embed() -> CreateEmbed {
    CreateEmbed::new()
        .title("Modcord Setup · How to use")
        .colour(CYAN)
        .description(
            "• Modcord reviews messages in batches and acts on rule breaks.\n\
             • Change settings with `/preferences`.\n\
             • Users can appeal actions by DM.\n\
             • Every action is logged in your audit channel.",
        )
}

/// The embed and menus of one page. The same message serves a new reply and an edit of an old one.
fn page_parts(report: &Report, page: Page) -> (CreateEmbed, Vec<CreateActionRow>) {
    let embed = match page {
        Page::Status => status_embed(report),
        Page::Permissions => permissions_embed(report),
        Page::Guide => guide_embed(),
    };
    let navigation = CreateSelectMenu::new(
        NAVIGATE_ID,
        CreateSelectMenuKind::String {
            options: Page::ALL
                .into_iter()
                .map(|option| {
                    CreateSelectMenuOption::new(option.nav_label(), option.value())
                        .description(option.nav_description())
                        .default_selection(option == page)
                })
                .collect(),
        },
    );
    let refresh = CreateButton::new(format!("{RECHECK_PREFIX}{}", page.value()))
        .label("🔄 Refresh")
        .style(ButtonStyle::Primary);
    (
        embed,
        vec![
            CreateActionRow::SelectMenu(navigation),
            CreateActionRow::Buttons(vec![refresh]),
        ],
    )
}

#[poise::command(slash_command)]
/// Check this server's Modcord setup (permissions, channels, role order)
pub async fn setup(ctx: CommandContext<'_>) -> Result<(), Error> {
    let Some(guild) = managed_guild(ctx, MANAGE_REFUSAL).await? else {
        return Ok(());
    };
    let report = inspect(&ctx.data().app, ctx.serenity_context(), guild).await?;
    let (embed, rows) = page_parts(&report, Page::Status);
    ctx.send(
        CreateReply::default()
            .embed(embed)
            .components(rows)
            .ephemeral(true),
    )
    .await?;
    Ok(())
}

/// Handles a press on the setup message. The press has been acknowledged and the presser checked.
pub(super) async fn component(
    app: &Arc<App>,
    ctx: &Context,
    component: &ComponentInteraction,
) -> Result<()> {
    let Some(guild) = component.guild_id else {
        return Ok(());
    };
    let page = match Control::parse(&component.data.custom_id) {
        Some(Control::Navigate) => match &component.data.kind {
            ComponentInteractionDataKind::StringSelect { values } => values
                .first()
                .and_then(|value| Page::parse(value))
                .unwrap_or(Page::Status),
            _ => Page::Status,
        },
        Some(Control::Recheck(page)) => page,
        None => return Ok(()),
    };
    let report = inspect(app, ctx, guild).await?;
    let (embed, rows) = page_parts(&report, page);
    edit_message(ctx, component, embed, rows).await
}

/// The presses of the setup message.
#[derive(Debug, PartialEq, Eq)]
enum Control {
    Navigate,
    Recheck(Page),
}

impl Control {
    /// A refresh of a page name this version does not know shows the status page, as the first
    /// page does.
    fn parse(custom_id: &str) -> Option<Self> {
        if custom_id == NAVIGATE_ID {
            return Some(Self::Navigate);
        }
        custom_id
            .strip_prefix(RECHECK_PREFIX)
            .map(|value| Self::Recheck(Page::parse(value).unwrap_or(Page::Status)))
    }
}

async fn inspect(app: &App, ctx: &Context, guild: GuildId) -> Result<Report> {
    let preferences = app.preferences(guild).await?;
    let facts = read_facts(ctx, guild, &preferences)?;
    Ok(Report::from_facts(&facts))
}

/// Reads the server from the cache. The guard is dropped before this returns, so nothing awaits while it
/// is held.
fn read_facts(ctx: &Context, guild_id: GuildId, preferences: &GuildPreferences) -> Result<Facts> {
    let bot_id = ctx.cache.current_user().id;
    let guild = ctx
        .cache
        .guild(guild_id)
        .ok_or_else(|| anyhow!("server {guild_id} is not in the cache"))?;
    let bot = guild
        .members
        .get(&bot_id)
        .ok_or_else(|| anyhow!("the bot is not cached as a member of server {guild_id}"))?;

    let top = bot
        .roles
        .iter()
        .filter_map(|id| guild.roles.get(id))
        .max_by_key(|role| role.position);
    let top_position = top.map_or(0, |role| role.position);
    let everyone = RoleId::new(guild_id.get());
    let mut above: Vec<_> = guild
        .roles
        .values()
        .filter(|role| role.position > top_position && !role.managed && role.id != everyone)
        .collect();
    above.sort_by(|a, b| {
        b.position
            .cmp(&a.position)
            .then_with(|| a.name.cmp(&b.name))
    });

    let channel = |id: Option<ChannelId>| match id {
        None => ChannelFact::NotSet,
        Some(id) => match guild.channels.get(&id) {
            None => ChannelFact::Gone(id),
            Some(channel) => ChannelFact::Found {
                id,
                granted: guild.user_permissions_in(channel, bot),
            },
        },
    };

    Ok(Facts {
        ai_enabled: preferences.ai_enabled,
        required: required_permissions(preferences),
        granted: guild.member_permissions(bot),
        rules: channel(preferences.rules_channel_id),
        audit: channel(preferences.audit_log_channel_id),
        roles_above: above.iter().map(|role| role.name.clone()).collect(),
        top_role: top.map_or_else(|| "@everyone".to_owned(), |role| role.name.clone()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUILD: GuildId = GuildId::new(7);
    const AUDIT: ChannelId = ChannelId::new(55);

    fn facts() -> Facts {
        Facts {
            ai_enabled: true,
            required: required_permissions(&GuildPreferences::new(GUILD)),
            granted: Permissions::all(),
            rules: ChannelFact::Found {
                id: ChannelId::new(54),
                granted: RULES_NEEDS,
            },
            audit: ChannelFact::Found {
                id: AUDIT,
                granted: AUDIT_NEEDS,
            },
            roles_above: Vec::new(),
            top_role: "Modcord".to_owned(),
        }
    }

    fn texts(lines: &[Line]) -> Vec<&str> {
        lines.iter().map(|line| line.text.as_str()).collect()
    }

    #[test]
    fn every_action_needs_its_permission() {
        let mut preferences = GuildPreferences::new(GUILD);
        assert_eq!(
            required_permissions(&preferences),
            Permissions::VIEW_CHANNEL
                | Permissions::READ_MESSAGE_HISTORY
                | Permissions::SEND_MESSAGES
                | Permissions::EMBED_LINKS
                | Permissions::MANAGE_MESSAGES
                | Permissions::MODERATE_MEMBERS
                | Permissions::KICK_MEMBERS
                | Permissions::BAN_MEMBERS
        );
        preferences.auto_timeout = false;
        preferences.auto_ban = false;
        let required = required_permissions(&preferences);
        assert!(!required.contains(Permissions::MODERATE_MEMBERS));
        assert!(!required.contains(Permissions::BAN_MEMBERS));
        assert!(required.contains(Permissions::KICK_MEMBERS));
    }

    #[test]
    fn a_server_with_everything_in_place_is_all_good() {
        let report = Report::from_facts(&facts());
        assert_eq!(report.issues, 0);
        assert_eq!(report.permissions.text, "✅ All granted");
        assert_eq!(report.role_order.text, "✅ No roles above Modcord");
        assert_eq!(
            texts(&report.configuration),
            [
                "✅ AI moderation on",
                "✅ Rules channel <#54>",
                "✅ Audit channel <#55>",
            ]
        );
    }

    #[test]
    fn administrators_lack_nothing_even_without_the_individual_grants() {
        let mut facts = facts();
        facts.granted = Permissions::ADMINISTRATOR;
        let report = Report::from_facts(&facts);
        assert_eq!(report.permissions.text, "✅ All granted");
        assert!(report.required.iter().all(|line| line.ok));
    }

    #[test]
    fn a_missing_permission_is_named_in_both_pages_in_checklist_order() {
        let mut facts = facts();
        facts.granted = facts.required - Permissions::MODERATE_MEMBERS - Permissions::KICK_MEMBERS;
        let report = Report::from_facts(&facts);
        assert_eq!(
            report.permissions.text,
            "❌ Missing Timeout Members, Kick Members"
        );
        assert_eq!(report.issues, 1);
        assert!(
            report
                .required
                .iter()
                .any(|line| line.text == "❌ Timeout Members: Server Settings > Roles > Modcord")
        );
        let lines: Vec<&str> = report
            .required
            .iter()
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(
            lines,
            [
                "✅ Ban Members",
                "✅ Embed Links",
                "❌ Kick Members: Server Settings > Roles > Modcord",
                "✅ Manage Messages",
                "✅ Read Message History",
                "✅ Send Messages",
                "❌ Timeout Members: Server Settings > Roles > Modcord",
                "✅ View Channels",
            ],
            "the detail page lists permissions by name"
        );
    }

    #[test]
    fn a_channel_the_bot_cannot_post_in_is_reported_with_what_it_lacks() {
        let mut facts = facts();
        facts.audit = ChannelFact::Found {
            id: AUDIT,
            granted: Permissions::VIEW_CHANNEL,
        };
        let report = Report::from_facts(&facts);
        assert_eq!(
            report.configuration[2].text,
            "❌ Audit channel <#55>: bot lacks Send Messages, Embed Links"
        );
        assert_eq!(report.issues, 1);
    }

    #[test]
    fn unset_and_deleted_channels_point_at_the_command_that_fixes_them() {
        let mut facts = facts();
        facts.rules = ChannelFact::NotSet;
        facts.audit = ChannelFact::Gone(AUDIT);
        facts.ai_enabled = false;
        let report = Report::from_facts(&facts);
        assert_eq!(
            texts(&report.configuration),
            [
                "❌ AI moderation off. Fix: `/preferences ai`",
                "❌ Rules channel not set. Fix: `/preferences rules_channel`",
                "❌ Audit channel <#55> no longer exists. Fix: `/preferences audit_channel`",
            ]
        );
        assert_eq!(report.issues, 3);
    }

    #[test]
    fn roles_above_the_bot_are_counted_and_only_the_first_five_are_named() {
        let mut facts = facts();
        facts.roles_above = (1..=7).map(|n| format!("Role {n}")).collect();
        let report = Report::from_facts(&facts);
        assert_eq!(report.role_order.text, "⚠️ 7 role(s) above Modcord");
        assert_eq!(
            report.roles_detail.text,
            "⚠️ Above **Modcord**: **Role 1**, **Role 2**, **Role 3**, **Role 4**, **Role 5** and 2 more\nDrag Modcord above them in Server Settings > Roles."
        );
        assert_eq!(report.issues, 1);
    }

    #[test]
    fn a_role_count_of_one_names_that_one_role_with_no_more() {
        let mut facts = facts();
        facts.roles_above = vec!["Mods".to_owned()];
        let report = Report::from_facts(&facts);
        assert!(report.roles_detail.text.ends_with(
            "Above **Modcord**: **Mods**\nDrag Modcord above them in Server Settings > Roles."
        ));
    }

    #[test]
    fn issues_are_counted_across_the_status_lines() {
        let mut facts = facts();
        facts.ai_enabled = false;
        facts.granted = Permissions::empty();
        facts.roles_above = vec!["Mods".to_owned()];
        let report = Report::from_facts(&facts);
        assert_eq!(report.issues, 3);
    }

    #[test]
    fn page_values_round_trip_and_unknown_pages_are_refused() {
        for page in Page::ALL {
            assert_eq!(Page::parse(page.value()), Some(page));
        }
        assert_eq!(Page::parse("settings"), None);
    }

    #[test]
    fn refresh_buttons_name_the_page_they_redraw() {
        assert_eq!(
            Control::parse("setup_recheck:permissions"),
            Some(Control::Recheck(Page::Permissions))
        );
        assert_eq!(
            Control::parse("setup_recheck:nonsense"),
            Some(Control::Recheck(Page::Status))
        );
        assert_eq!(Control::parse("setup_nav"), Some(Control::Navigate));
        assert_eq!(Control::parse("pref_nav"), None);
    }

    #[test]
    fn every_page_stays_within_discord_limits() {
        let report = Report::from_facts(&facts());
        for page in Page::ALL {
            let (_, rows) = page_parts(&report, page);
            assert!(rows.len() <= 5);
            let value = serde_json::to_value(&rows).expect("rows serialise");
            let menu_options = value[0]["components"][0]["options"]
                .as_array()
                .expect("the page menu has options");
            assert_eq!(menu_options.len(), Page::ALL.len());
            assert!(menu_options.len() <= 25);
            let selected: Vec<_> = menu_options
                .iter()
                .filter(|option| option["default"] == true)
                .collect();
            assert_eq!(selected.len(), 1, "exactly the current page is selected");
            assert_eq!(selected[0]["value"], page.value());
        }
    }
}
