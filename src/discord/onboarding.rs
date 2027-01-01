//! Setting up a server: choosing its rules and audit log channels, and creating the audit log when the
//! server has no channel that fits. Setups are serialised, so two events cannot create the same channel.

use std::sync::LazyLock;

use anyhow::{Context as _, Result};
use regex::Regex;
use serenity::builder::CreateChannel;
use serenity::client::Context;
use serenity::model::Permissions;
use serenity::model::channel::{
    ChannelType, GuildChannel, PermissionOverwrite, PermissionOverwriteType,
};
use serenity::model::guild::Role;
use serenity::model::id::{ChannelId, GuildId, RoleId};
use tracing::{debug, info, warn};

use crate::app::App;
use crate::model::GuildPreferences;
use crate::moderation::timed;

pub const AUDIT_CHANNEL_NAME: &str = "modcord-audit-log";

static RULES_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:rules?|guidelines?|conduct|tos)\b").expect("the pattern is valid")
});

static AUDIT_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:audit|mod(?:eration)?|staff|admin|action|bot|case|punishment|infraction)[- ]?logs?\b",
    )
    .expect("the pattern is valid")
});

/// A text channel, as far as choosing onboarding channels is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextChannelInfo {
    pub id: ChannelId,
    pub name: String,
    pub position: u16,
}

/// What a server has that onboarding looks at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// The server's own rules channel, if it has one.
    pub rules_channel: Option<ChannelId>,
    /// The server's own safety alerts channel, if it has one.
    pub safety_alerts_channel: Option<ChannelId>,
    /// Every text channel, in sidebar order so that ties between channels resolve the same way each time.
    pub text_channels: Vec<TextChannelInfo>,
    /// Roles that may manage the server, which are given access to a newly created audit log.
    pub admin_roles: Vec<RoleId>,
}

impl Layout {
    fn new<'a>(
        guild: GuildId,
        rules_channel: Option<ChannelId>,
        safety_alerts_channel: Option<ChannelId>,
        channels: impl IntoIterator<Item = &'a GuildChannel>,
        roles: impl IntoIterator<Item = &'a Role>,
    ) -> Self {
        let mut text_channels: Vec<TextChannelInfo> = channels
            .into_iter()
            .filter(|channel| channel.kind == ChannelType::Text)
            .map(|channel| TextChannelInfo {
                id: channel.id,
                name: channel.name.clone(),
                position: channel.position,
            })
            .collect();
        text_channels.sort_by_key(|channel| (channel.position, channel.id));

        let everyone = RoleId::new(guild.get());
        let admin_roles = roles
            .into_iter()
            .filter(|role| role.id != everyone && !role.managed && is_admin_role(role))
            .map(|role| role.id)
            .collect();

        Self {
            rules_channel,
            safety_alerts_channel,
            text_channels,
            admin_roles,
        }
    }
}

/// Whether a role counts as an administrator's: it grants managing the server, and
/// Discord's Administrator permission implies every other permission.
fn is_admin_role(role: &Role) -> bool {
    role.permissions
        .intersects(Permissions::MANAGE_GUILD | Permissions::ADMINISTRATOR)
}

/// Sets up `guild`, keeping whatever channels are already chosen and filling the rest in. Returns the
/// preferences that were stored.
pub async fn setup_guild(app: &App, ctx: &Context, guild: GuildId) -> Result<GuildPreferences> {
    let _turn = app.onboarding.lock().await;
    let layout = load_layout(app, ctx, guild).await?;
    let mut preferences = app
        .db
        .preferences(guild)
        .await?
        .unwrap_or_else(|| GuildPreferences::new(guild));

    if preferences.rules_channel_id.is_none() {
        preferences.rules_channel_id = rules_channel(&layout);
        match preferences.rules_channel_id {
            Some(channel) => info!(guild = %guild, channel = %channel, "rules channel resolved"),
            None => warn!(guild = %guild, "no rules channel could be resolved"),
        }
    }
    if preferences.audit_log_channel_id.is_none() {
        preferences.audit_log_channel_id = match audit_channel(&layout) {
            Some(channel) => Some(channel),
            None => create_audit_channel(app, ctx, guild, &layout).await,
        };
        match preferences.audit_log_channel_id {
            Some(channel) => {
                info!(guild = %guild, channel = %channel, "audit log channel resolved")
            }
            None => warn!(guild = %guild, "no audit log channel could be resolved"),
        }
    }

    app.save_preferences(&preferences)
        .await
        .with_context(|| format!("could not store the settings of server {guild}"))?;
    Ok(preferences)
}

/// Onboards `guild` if its settings have never been stored. Scheduled tasks call this first, because
/// the rows they write refer to the server's settings.
pub async fn ensure_guild(app: &App, ctx: &Context, guild: GuildId) -> Result<()> {
    if app.db.preferences(guild).await?.is_some() {
        return Ok(());
    }
    debug!(guild = %guild, "no settings are stored, so the server is set up");
    setup_guild(app, ctx, guild).await.map(|_| ())
}

fn rules_channel(layout: &Layout) -> Option<ChannelId> {
    layout
        .rules_channel
        .or_else(|| pick_rules_channel(&layout.text_channels))
}

fn audit_channel(layout: &Layout) -> Option<ChannelId> {
    layout
        .safety_alerts_channel
        .or_else(|| pick_audit_channel(&layout.text_channels))
}

/// Where the server's channels come from: the cache when the server is in it, otherwise Discord.
async fn load_layout(app: &App, ctx: &Context, guild: GuildId) -> Result<Layout> {
    if let Some(layout) = cached_layout(ctx, guild) {
        return Ok(layout);
    }
    let limit = app.config.moderation.discord_request_timeout;
    let partial = timed(limit, ctx.http.get_guild(guild))
        .await
        .with_context(|| format!("could not load server {guild}"))?;
    let channels = timed(limit, ctx.http.get_channels(guild))
        .await
        .with_context(|| format!("could not load the channels of server {guild}"))?;
    Ok(Layout::new(
        guild,
        partial.rules_channel_id,
        partial.safety_alerts_channel_id,
        &channels,
        partial.roles.values(),
    ))
}

fn cached_layout(ctx: &Context, guild: GuildId) -> Option<Layout> {
    let cached = ctx.cache.guild(guild)?;
    Some(Layout::new(
        guild,
        cached.rules_channel_id,
        cached.safety_alerts_channel_id,
        cached.channels.values(),
        cached.roles.values(),
    ))
}

/// Creates the audit log channel, hidden from everyone but the bot and the server's administrators.
/// A failure is logged and leaves the channel unset, as the server can still be set up without one.
async fn create_audit_channel(
    app: &App,
    ctx: &Context,
    guild: GuildId,
    layout: &Layout,
) -> Option<ChannelId> {
    let bot = ctx.cache.current_user().id;
    let everyone = RoleId::new(guild.get());
    let mut overwrites = vec![
        PermissionOverwrite {
            allow: Permissions::empty(),
            deny: Permissions::VIEW_CHANNEL,
            kind: PermissionOverwriteType::Role(everyone),
        },
        PermissionOverwrite {
            allow: Permissions::VIEW_CHANNEL
                | Permissions::SEND_MESSAGES
                | Permissions::EMBED_LINKS,
            deny: Permissions::empty(),
            kind: PermissionOverwriteType::Member(bot),
        },
    ];
    overwrites.extend(layout.admin_roles.iter().map(|role| PermissionOverwrite {
        allow: Permissions::VIEW_CHANNEL,
        deny: Permissions::empty(),
        kind: PermissionOverwriteType::Role(*role),
    }));

    let builder = CreateChannel::new(AUDIT_CHANNEL_NAME)
        .kind(ChannelType::Text)
        .permissions(overwrites);
    let limit = app.config.moderation.discord_request_timeout;
    match timed(limit, guild.create_channel(ctx, builder)).await {
        Ok(channel) => {
            info!(guild = %guild, channel = %channel.id, "created the audit log channel");
            Some(channel.id)
        }
        Err(error) => {
            warn!(guild = %guild, "could not create an audit log channel: {error}");
            None
        }
    }
}

/// The text channel that best matches the rules naming pattern, or `None` when none match.
pub fn pick_rules_channel(channels: &[TextChannelInfo]) -> Option<ChannelId> {
    pick_best(
        channels,
        |name| RULES_NAME.is_match(name),
        |channel| rules_score(&channel.name, channel.position),
    )
}

/// The text channel that best matches the audit log naming pattern, or `None` when none match.
pub fn pick_audit_channel(channels: &[TextChannelInfo]) -> Option<ChannelId> {
    pick_best(
        channels,
        |name| AUDIT_NAME.is_match(name),
        |channel| audit_score(&channel.name),
    )
}

/// Among the channels whose name matches, the highest score wins. On a tie the channel that comes first
/// in the list wins, as it did in the original bot.
fn pick_best(
    channels: &[TextChannelInfo],
    matches: impl Fn(&str) -> bool,
    score: impl Fn(&TextChannelInfo) -> i64,
) -> Option<ChannelId> {
    let mut best: Option<(i64, ChannelId)> = None;
    for channel in channels.iter().filter(|channel| matches(&channel.name)) {
        let value = score(channel);
        if best.is_none_or(|(top, _)| value > top) {
            best = Some((value, channel.id));
        }
    }
    best.map(|(_, id)| id)
}

/// How well a rules channel name fits, penalising long names and channels low in the sidebar.
pub fn rules_score(name: &str, position: u16) -> i64 {
    let name = name.to_lowercase();
    let tier = match name.as_str() {
        "rules" => 10,
        "guidelines" => 8,
        "conduct" | "tos" => 7,
        "server-rules" | "guild-rules" => 9,
        _ if name.starts_with("rules-") || name.ends_with("-rules") => 7,
        _ if name.starts_with("rules") => 6,
        _ if name.contains("rules") => 4,
        _ if name.contains("guidelines") || name.contains("conduct") => 3,
        _ => 0,
    };
    let length = i64::try_from(name.chars().count()).unwrap_or(i64::MAX);
    tier - length / 3 - i64::from(position) / 5
}

/// How well an audit log channel name fits, penalising long names.
pub fn audit_score(name: &str) -> i64 {
    let name = name.to_lowercase();
    let has_log = name.contains("log");
    let tier = match name.as_str() {
        "mod-log" | "modlog" | "audit-log" | "auditlog" => 10,
        "mod-logs" | "modlogs" | "audit-logs" | "auditlogs" => 9,
        _ if name.starts_with("mod-log")
            || name.starts_with("modlog")
            || name.starts_with("audit-log")
            || name.starts_with("auditlog")
            || name.starts_with("moderation-log")
            || name.starts_with("moderationlog") =>
        {
            7
        }
        _ if has_log && name.contains("mod") => 5,
        _ if has_log && name.contains("audit") => 5,
        _ if has_log && (name.contains("staff") || name.contains("admin")) => 4,
        _ if has_log
            && (name.contains("action")
                || name.contains("punishment")
                || name.contains("case")) =>
        {
            3
        }
        _ => 0,
    };
    let length = i64::try_from(name.chars().count()).unwrap_or(i64::MAX);
    tier - length / 4
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(id: u64, name: &str, position: u16) -> TextChannelInfo {
        TextChannelInfo {
            id: ChannelId::new(id),
            name: name.to_owned(),
            position,
        }
    }

    #[test]
    fn a_rules_channel_is_found_by_its_name_whatever_the_case_or_surroundings() {
        assert!(RULES_NAME.is_match("rules"));
        assert!(RULES_NAME.is_match("Server-Rules"));
        assert!(RULES_NAME.is_match("community-guidelines"));
        assert!(RULES_NAME.is_match("code-of-conduct"));
        assert!(RULES_NAME.is_match("tos"));
        assert!(!RULES_NAME.is_match("rulebook"));
        assert!(!RULES_NAME.is_match("general"));
    }

    #[test]
    fn an_audit_channel_is_found_by_its_name_in_its_usual_spellings() {
        assert!(AUDIT_NAME.is_match("mod-log"));
        assert!(AUDIT_NAME.is_match("Moderation Logs"));
        assert!(AUDIT_NAME.is_match("staff-logs"));
        assert!(AUDIT_NAME.is_match("bot-logs"));
        assert!(AUDIT_NAME.is_match("punishmentlog"));
        assert!(!AUDIT_NAME.is_match("logs-archive-room"));
        assert!(!AUDIT_NAME.is_match("general"));
    }

    #[test]
    fn a_rules_channel_named_exactly_outranks_a_longer_name_with_the_keyword() {
        assert!(rules_score("rules", 0) > rules_score("server-rules-and-info", 0));
        assert!(rules_score("server-rules", 0) > rules_score("rules-archive-old", 0));
    }

    #[test]
    fn a_lower_rules_channel_scores_below_one_higher_up_with_the_same_name() {
        assert!(rules_score("rules", 0) > rules_score("rules", 50));
    }

    #[test]
    fn the_rules_scores_match_the_original_tiers_and_length_penalty() {
        assert_eq!(rules_score("rules", 0), 9);
        assert_eq!(rules_score("server-rules", 0), 5);
        assert_eq!(rules_score("rules-info", 0), 4);
        assert_eq!(rules_score("info-rules", 0), 4);
        assert_eq!(rules_score("all-the-rules", 0), 3);
        assert_eq!(rules_score("guidelines", 0), 5);
        assert_eq!(rules_score("conduct", 0), 5);
        assert_eq!(rules_score("general", 0), -2);
    }

    #[test]
    fn the_rules_position_penalty_is_applied_in_whole_steps_of_five() {
        assert_eq!(rules_score("rules", 4), 9);
        assert_eq!(rules_score("rules", 5), 8);
    }

    #[test]
    fn the_audit_canonical_names_outrank_the_prefixed_ones_which_outrank_the_keyword_pairs() {
        assert!(audit_score("mod-log") > audit_score("mod-logs"));
        assert!(audit_score("mod-logs") > audit_score("mod-log-archive"));
        assert!(audit_score("mod-log-archive") > audit_score("staff-log"));
        assert!(audit_score("staff-log") > audit_score("action-log"));
    }

    #[test]
    fn the_rules_pick_takes_the_only_match_without_scoring_it() {
        let channels = [channel(1, "general", 0), channel(2, "house-rules", 9)];
        assert_eq!(pick_rules_channel(&channels), Some(ChannelId::new(2)));
    }

    #[test]
    fn the_rules_pick_prefers_the_best_scored_of_several_matches() {
        let channels = [
            channel(1, "rules-archive-from-2019", 0),
            channel(2, "rules", 3),
            channel(3, "guidelines", 1),
        ];
        assert_eq!(pick_rules_channel(&channels), Some(ChannelId::new(2)));
    }

    #[test]
    fn the_first_of_equally_scored_channels_wins() {
        let channels = [channel(7, "mod-log", 0), channel(8, "mod-log", 1)];
        assert_eq!(pick_audit_channel(&channels), Some(ChannelId::new(7)));
    }

    #[test]
    fn no_match_means_the_audit_channel_has_to_be_created() {
        let channels = [channel(1, "general", 0), channel(2, "memes", 1)];
        assert_eq!(pick_audit_channel(&channels), None);
        assert_eq!(pick_rules_channel(&channels), None);
    }

    #[test]
    fn an_empty_name_or_position_does_not_overflow_the_score() {
        assert!(rules_score("", u16::MAX) < 0);
        assert_eq!(audit_score(""), 0);
    }
}
