//! The messages Modcord posts about moderation actions, appeals, rollbacks and its own arrival.
//!
//! Everything here is pure: callers pass in the domain values plus any Discord lookups (avatars)
//! and receive builders ready to send. Discord rejects over-long titles, descriptions and field
//! values, so text is cut on a character boundary, and blank values get a visible fallback
//! because Discord rejects empty field values.

use std::borrow::Cow;

use chrono::{DateTime, Utc};
use serenity::builder::{
    CreateActionRow, CreateButton, CreateEmbed, CreateEmbedFooter, CreateMessage,
};
use serenity::model::application::ButtonStyle;
use serenity::model::colour::Colour;
use serenity::model::id::{ChannelId, UserId};

use crate::model::{Action, ActionType, Appeal};

const TITLE_MAX_CHARS: usize = 256;
const DESCRIPTION_MAX_CHARS: usize = 4096;
const FIELD_VALUE_MAX_CHARS: usize = 1024;
const FOOTER_MAX_CHARS: usize = 2048;

const NO_REASON: &str = "No reason given";
const NO_APPEAL_REASON: &str = "Not recorded";

const EXPIRES: &str = "expires";
const WOULD_HAVE_EXPIRED: &str = "would have expired";

const YELLOW: Colour = Colour::from_rgb(255, 255, 0);
const ORANGE: Colour = Colour::from_rgb(255, 200, 0);
const RED: Colour = Colour::from_rgb(255, 0, 0);
const DARK_RED: Colour = Colour::from_rgb(144, 0, 0);
const GREEN: Colour = Colour::from_rgb(0, 255, 0);
const CYAN: Colour = Colour::from_rgb(0, 255, 255);
const WHITE: Colour = Colour::from_rgb(255, 255, 255);

const WELCOME_TITLE: &str = "👋 Thanks for adding Modcord!";
const WELCOME_DESCRIPTION: &str = "Modcord is an AI moderator. It reviews messages in batches, \
    enforces your server's rules, and logs every action it takes.";
const WELCOME_NEXT_STEPS: &str = "1. Run `/setup` to check permissions and role order. \
    Drag Modcord's role above the roles it should moderate.\n\
    2. Make sure your rules are posted in the rules channel above.\n\
    3. Tune actions and channels with `/preferences`.\n\
    4. Use `/exclude` to skip trusted users, roles or channels.\n\
    5. Run `/help` to see every command.";
const WELCOME_GOOD_TO_KNOW: &str = "• Users can appeal actions with `/appeal submit`.\n\
    • Staff can undo any action with `/rollback action`.";

/// How an appeal was resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppealVerdict {
    Accepted,
    Rejected,
}

/// The notification for a moderation action, sent to the target by DM and to the audit log.
pub fn action_notification(action: &Action, target_avatar: &str) -> CreateMessage {
    CreateMessage::new().embed(action_embed(action, target_avatar))
}

/// The same notice as an embed, for replies that show several actions in turn.
pub fn action_embed(action: &Action, target_avatar: &str) -> CreateEmbed {
    let embed = CreateEmbed::new()
        .title(title(format!(
            "{} {} Issued",
            action_emoji(action.kind),
            action.kind.db_name()
        )))
        .colour(action_colour(action.kind))
        .timestamp(action.created_at)
        .field("User", mention(action.user_id), true)
        .field("Moderator", mention(action.moderator_id), true)
        .field("Reason", reason_value(&action.reason, NO_REASON), false)
        .thumbnail(target_avatar)
        .footer(footer(format!("Action ID: {}", action.id)));
    duration_field(embed, action, "Duration", EXPIRES)
}

/// The appeal notification for moderators, with Accept and Reject buttons.
pub fn appeal_for_admins(appeal: &Appeal, appellant_avatar: &str) -> CreateMessage {
    let buttons = vec![
        CreateButton::new(format!("appeal:accept:{}", appeal.id))
            .label("✅ Accept")
            .style(ButtonStyle::Success),
        CreateButton::new(format!("appeal:reject:{}", appeal.id))
            .label("❌ Reject")
            .style(ButtonStyle::Danger),
    ];
    CreateMessage::new()
        .embed(appeal_embed(appeal, appellant_avatar))
        .components(vec![CreateActionRow::Buttons(buttons)])
}

/// The appeal confirmation sent to the appellant by DM, without buttons.
pub fn appeal_for_appellant(appeal: &Appeal, appellant_avatar: &str) -> CreateMessage {
    CreateMessage::new().embed(appeal_embed(appeal, appellant_avatar))
}

/// The DM telling the appellant how their appeal was decided.
pub fn appeal_decision_dm(
    appeal: &Appeal,
    verdict: AppealVerdict,
    resolved_by: UserId,
    resolver_avatar: &str,
    now: DateTime<Utc>,
) -> CreateMessage {
    let (heading, colour) = match verdict {
        AppealVerdict::Accepted => ("✅ Appeal Approved", GREEN),
        AppealVerdict::Rejected => ("❌ Appeal Rejected", RED),
    };
    let action = &appeal.action;
    let embed = CreateEmbed::new()
        .title(title(heading.to_owned()))
        .colour(colour)
        .timestamp(now)
        .field(
            "Action Type",
            format!("{} {}", action_emoji(action.kind), action.kind.db_name()),
            true,
        )
        .field(
            "Original Reason",
            reason_value(&action.reason, NO_REASON),
            false,
        )
        .field(
            "Appeal Reason",
            reason_value(&appeal.reason, NO_APPEAL_REASON),
            false,
        )
        .field("Resolved By", mention(resolved_by), true)
        .thumbnail(resolver_avatar)
        .footer(footer(format!("Appeal ID: {}", appeal.id)));
    CreateMessage::new().embed(duration_field(embed, action, "Duration", EXPIRES))
}

/// The embed that replaces the moderators' appeal notification once the appeal is resolved.
pub fn appeal_resolved(
    appeal: &Appeal,
    verdict: AppealVerdict,
    resolved_by: UserId,
) -> CreateEmbed {
    let (heading, colour) = match verdict {
        AppealVerdict::Accepted => ("✅ Appeal Accepted", GREEN),
        AppealVerdict::Rejected => ("❌ Appeal Rejected", RED),
    };
    let action = &appeal.action;
    CreateEmbed::new()
        .title(title(heading.to_owned()))
        .colour(colour)
        .timestamp(appeal.submitted_at)
        .field("Appellant", mention(appeal.user_id), true)
        .field("Moderator", mention(action.moderator_id), true)
        .field("Action Type", action.kind.db_name(), true)
        .field(
            "Original Reason",
            reason_value(&action.reason, NO_REASON),
            false,
        )
        .field(
            "Appeal Reason",
            reason_value(&appeal.reason, NO_APPEAL_REASON),
            false,
        )
        .field("Resolved by", mention(resolved_by), true)
        .footer(footer(format!("Appeal ID: {}", appeal.id)))
}

/// The notice that an action was reversed, sent to the target by DM and to the audit log.
pub fn rollback(
    action: &Action,
    target_avatar: &str,
    moderator: UserId,
    reason: &str,
    now: DateTime<Utc>,
) -> CreateMessage {
    let embed = CreateEmbed::new()
        .title(title(format!(
            "↩️ Action Reversed — {}",
            action.kind.db_name()
        )))
        .colour(GREEN)
        .timestamp(now)
        .field("User", mention(action.user_id), true)
        .field("Moderator", mention(action.moderator_id), true)
        .field(
            "Original Reason",
            reason_value(&action.reason, NO_REASON),
            false,
        )
        .field("Rollback Reason", reason_value(reason, NO_REASON), false)
        .field("Reversed By", mention(moderator), true)
        .thumbnail(target_avatar)
        .footer(footer(format!("Action ID: {}", action.id)));
    CreateMessage::new().embed(duration_field(
        embed,
        action,
        "Original Duration",
        WOULD_HAVE_EXPIRED,
    ))
}

/// The welcome message posted when Modcord joins a server, and shown by `/faq`.
pub fn welcome(rules_channel: Option<ChannelId>, audit_channel: Option<ChannelId>) -> CreateEmbed {
    let rules = match rules_channel {
        Some(id) => format!("<#{id}>"),
        None => "not found yet. Set one with `/preferences rules_channel`".to_owned(),
    };
    let audit = match audit_channel {
        Some(id) => format!("<#{id}>"),
        None => "not set. Pick one with `/preferences audit_channel`".to_owned(),
    };
    let already_set_up = format!(
        "• Rules channel: {rules}\n\
         • Audit log channel: {audit}\n\
         • AI moderation is on with sensible defaults"
    );

    CreateEmbed::new()
        .title(title(WELCOME_TITLE.to_owned()))
        .colour(CYAN)
        .description(clip(WELCOME_DESCRIPTION, DESCRIPTION_MAX_CHARS).into_owned())
        .field("Already set up for you", already_set_up, false)
        .field("What to do next", WELCOME_NEXT_STEPS, false)
        .field("Good to know", WELCOME_GOOD_TO_KNOW, false)
}

fn appeal_embed(appeal: &Appeal, appellant_avatar: &str) -> CreateEmbed {
    let action = &appeal.action;
    let embed = CreateEmbed::new()
        .title(title(format!(
            "{} Appeal — {}",
            action_emoji(action.kind),
            action.kind.db_name()
        )))
        .colour(CYAN)
        .timestamp(appeal.submitted_at)
        .field("Appellant", mention(appeal.user_id), true)
        .field("Moderator", mention(action.moderator_id), true)
        .field("Action Type", action.kind.db_name(), true)
        .field(
            "Original Reason",
            reason_value(&action.reason, NO_REASON),
            false,
        )
        .field(
            "Appeal Reason",
            reason_value(&appeal.reason, NO_APPEAL_REASON),
            false,
        )
        .thumbnail(appellant_avatar)
        .footer(footer(format!("Appeal ID: {}", appeal.id)));
    duration_field(embed, action, "Duration", EXPIRES)
}

/// Adds the duration of a timed punishment, if it has one. Permanent bans say so; a ban or
/// timeout without a duration adds nothing.
fn duration_field(
    embed: CreateEmbed,
    action: &Action,
    label: &str,
    expiry_verb: &str,
) -> CreateEmbed {
    let value = match action.kind {
        ActionType::Timeout if action.timeout_secs > 0 => {
            timed_value(action, action.timeout_secs, expiry_verb)
        }
        ActionType::Ban if action.ban_secs == Action::PERMANENT_BAN => "Permanent".to_owned(),
        ActionType::Ban if action.ban_secs > 0 => timed_value(action, action.ban_secs, expiry_verb),
        _ => return embed,
    };
    embed.field(label, value, false)
}

fn timed_value(action: &Action, secs: i64, expiry_verb: &str) -> String {
    let expires_at = action.created_at.timestamp().saturating_add(secs);
    format!(
        "{} — {expiry_verb} <t:{expires_at}:R>",
        format_duration(secs)
    )
}

/// Renders seconds as `1d 2h 30m 5s`, leaving out zero units.
fn format_duration(secs: i64) -> String {
    let units = [
        (secs / 86_400, 'd'),
        (secs % 86_400 / 3_600, 'h'),
        (secs % 3_600 / 60, 'm'),
        (secs % 60, 's'),
    ];
    let parts: Vec<String> = units
        .into_iter()
        .filter(|(amount, _)| *amount > 0)
        .map(|(amount, unit)| format!("{amount}{unit}"))
        .collect();
    if parts.is_empty() {
        "0s".to_owned()
    } else {
        parts.join(" ")
    }
}

fn action_emoji(kind: ActionType) -> &'static str {
    match kind {
        ActionType::Warn => "⚠️",
        ActionType::Delete => "🗑️",
        ActionType::Timeout => "⏱️",
        ActionType::Kick => "👢",
        ActionType::Ban => "🔨",
        ActionType::Unban => "✅",
        ActionType::Null => "⚙️",
    }
}

fn action_colour(kind: ActionType) -> Colour {
    match kind {
        ActionType::Warn => YELLOW,
        ActionType::Delete | ActionType::Timeout => ORANGE,
        ActionType::Kick => RED,
        ActionType::Ban => DARK_RED,
        ActionType::Unban => GREEN,
        ActionType::Null => WHITE,
    }
}

fn mention(user: UserId) -> String {
    format!("<@{user}>")
}

fn title(text: String) -> String {
    clip(&text, TITLE_MAX_CHARS).into_owned()
}

fn footer(text: String) -> CreateEmbedFooter {
    CreateEmbedFooter::new(clip(&text, FOOTER_MAX_CHARS).into_owned())
}

/// A field value for free text that may be blank (reasons are optional, and appeal reasons are
/// erased once their retention period ends).
fn reason_value(text: &str, blank_fallback: &str) -> String {
    let text = if text.trim().is_empty() {
        blank_fallback
    } else {
        text
    };
    clip(text, FIELD_VALUE_MAX_CHARS).into_owned()
}

/// Shortens `text` to at most `max_chars` characters, ending with an ellipsis when it was cut.
fn clip(text: &str, max_chars: usize) -> Cow<'_, str> {
    if text.chars().count() <= max_chars {
        return Cow::Borrowed(text);
    }
    let kept = text
        .char_indices()
        .nth(max_chars.saturating_sub(1))
        .map_or(text.len(), |(index, _)| index);
    Cow::Owned(format!("{}…", &text[..kept]))
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, TimeZone};
    use serde_json::Value;
    use uuid::Uuid;

    use super::*;

    const AVATAR: &str = "https://cdn.example/avatar.png";

    fn at(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(secs, 0)
            .single()
            .expect("valid test timestamp")
    }

    fn action(kind: ActionType, timeout_secs: i64, ban_secs: i64) -> Action {
        Action {
            id: Uuid::from_u128(0xA1),
            created_at: at(1_700_000_000),
            guild_id: serenity::model::id::GuildId::new(10),
            user_id: UserId::new(20),
            moderator_id: UserId::new(30),
            kind,
            reason: "Posting spam links".to_owned(),
            timeout_secs,
            ban_secs,
            deletions: Vec::new(),
        }
    }

    fn appeal(action: Action) -> Appeal {
        Appeal {
            id: Uuid::from_u128(0xB2),
            submitted_at: at(1_700_000_500),
            guild_id: action.guild_id,
            user_id: action.user_id,
            reason: "I was not spamming, the links were to my own docs.".to_owned(),
            action,
        }
    }

    fn json_of(message: CreateMessage) -> Value {
        serde_json::to_value(message).expect("builders serialize")
    }

    fn embed_of(message: CreateMessage) -> Value {
        json_of(message)["embeds"][0].clone()
    }

    fn field<'a>(embed: &'a Value, name: &str) -> Option<&'a str> {
        embed["fields"]
            .as_array()?
            .iter()
            .find(|field| field["name"] == name)
            .and_then(|field| field["value"].as_str())
    }

    fn assert_no_empty_fields(embed: &Value) {
        for field in embed["fields"].as_array().expect("fields") {
            let value = field["value"].as_str().expect("value");
            assert!(!value.trim().is_empty(), "empty value in {field}");
            assert!(value.chars().count() <= FIELD_VALUE_MAX_CHARS);
        }
    }

    #[test]
    fn durations_read_like_the_java_bot() {
        assert_eq!(format_duration(95_405), "1d 2h 30m 5s");
        assert_eq!(format_duration(3_600), "1h");
        assert_eq!(format_duration(61), "1m 1s");
        assert_eq!(format_duration(0), "0s");
    }

    #[test]
    fn action_notification_lists_user_moderator_reason_and_expiry() {
        let embed = embed_of(action_notification(
            &action(ActionType::Ban, 0, 3_600),
            AVATAR,
        ));

        assert_eq!(embed["title"], "🔨 BAN Issued");
        assert_eq!(embed["color"], 0x90_0000);
        assert_eq!(embed["timestamp"], "2023-11-14T22:13:20Z");
        assert_eq!(embed["thumbnail"]["url"], AVATAR);
        assert_eq!(
            embed["footer"]["text"],
            format!("Action ID: {}", Uuid::from_u128(0xA1))
        );
        assert_eq!(field(&embed, "User"), Some("<@20>"));
        assert_eq!(field(&embed, "Moderator"), Some("<@30>"));
        assert_eq!(field(&embed, "Reason"), Some("Posting spam links"));
        assert_eq!(
            field(&embed, "Duration"),
            Some("1h — expires <t:1700003600:R>")
        );
        assert_no_empty_fields(&embed);
    }

    #[test]
    fn timeouts_show_their_duration_and_other_kinds_do_not() {
        let timeout = embed_of(action_notification(
            &action(ActionType::Timeout, 95_405, 0),
            AVATAR,
        ));
        assert_eq!(timeout["color"], 0xFF_C800);
        assert_eq!(
            field(&timeout, "Duration"),
            Some("1d 2h 30m 5s — expires <t:1700095405:R>")
        );

        let warning = embed_of(action_notification(&action(ActionType::Warn, 0, 0), AVATAR));
        assert_eq!(warning["title"], "⚠️ WARN Issued");
        assert_eq!(field(&warning, "Duration"), None);

        let untimed_ban = embed_of(action_notification(&action(ActionType::Ban, 0, 0), AVATAR));
        assert_eq!(field(&untimed_ban, "Duration"), None);
    }

    #[test]
    fn permanent_bans_are_labelled_permanent() {
        let embed = embed_of(action_notification(
            &action(ActionType::Ban, 0, Action::PERMANENT_BAN),
            AVATAR,
        ));
        assert_eq!(field(&embed, "Duration"), Some("Permanent"));
    }

    #[test]
    fn blank_reasons_get_a_fallback_instead_of_an_empty_field() {
        let mut blank = action(ActionType::Kick, 0, 0);
        blank.reason = "   ".to_owned();
        let embed = embed_of(action_notification(&blank, AVATAR));
        assert_eq!(field(&embed, "Reason"), Some(NO_REASON));
        assert_no_empty_fields(&embed);
    }

    #[test]
    fn long_reasons_are_cut_to_the_field_limit_on_a_character_boundary() {
        let mut long = action(ActionType::Kick, 0, 0);
        long.reason = "é".repeat(5_000);
        let embed = embed_of(action_notification(&long, AVATAR));

        let value = field(&embed, "Reason").expect("reason field");
        assert_eq!(value.chars().count(), FIELD_VALUE_MAX_CHARS);
        assert!(value.ends_with('…'));
        assert!(value.starts_with("ééé"));
    }

    #[test]
    fn clip_keeps_short_text_and_never_exceeds_the_limit() {
        assert_eq!(clip("short", 10), "short");
        assert_eq!(clip("exactly ten", 11), "exactly ten");
        assert_eq!(clip("abcdefghijk", 10), "abcdefghi…");
        assert_eq!(clip("ééééé", 3), "éé…");
        assert_eq!(clip("", 0), "");
    }

    #[test]
    fn appeal_for_admins_carries_accept_and_reject_buttons() {
        let message = json_of(appeal_for_admins(
            &appeal(action(ActionType::Ban, 0, 3_600)),
            AVATAR,
        ));
        let embed = &message["embeds"][0];

        assert_eq!(embed["title"], "🔨 Appeal — BAN");
        assert_eq!(embed["color"], 0x00_FFFF);
        assert_eq!(embed["timestamp"], "2023-11-14T22:21:40Z");
        assert_eq!(
            embed["footer"]["text"],
            format!("Appeal ID: {}", Uuid::from_u128(0xB2))
        );
        assert_eq!(field(embed, "Appellant"), Some("<@20>"));
        assert_eq!(field(embed, "Moderator"), Some("<@30>"));
        assert_eq!(field(embed, "Action Type"), Some("BAN"));
        assert_eq!(
            field(embed, "Appeal Reason"),
            Some(appeal(action(ActionType::Ban, 0, 3_600)).reason.as_str())
        );
        assert_eq!(
            field(embed, "Duration"),
            Some("1h — expires <t:1700003600:R>")
        );

        let buttons = &message["components"][0]["components"];
        let id = Uuid::from_u128(0xB2);
        assert_eq!(buttons[0]["custom_id"], format!("appeal:accept:{id}"));
        assert_eq!(buttons[0]["label"], "✅ Accept");
        assert_eq!(buttons[0]["style"], 3);
        assert_eq!(buttons[1]["custom_id"], format!("appeal:reject:{id}"));
        assert_eq!(buttons[1]["label"], "❌ Reject");
        assert_eq!(buttons[1]["style"], 4);
    }

    #[test]
    fn appellant_copy_has_the_same_embed_and_no_buttons() {
        let message = json_of(appeal_for_appellant(
            &appeal(action(ActionType::Kick, 0, 0)),
            AVATAR,
        ));
        assert_eq!(message["embeds"][0]["title"], "👢 Appeal — KICK");
        assert!(
            message
                .get("components")
                .is_none_or(|c| c.as_array().is_some_and(Vec::is_empty))
        );
    }

    #[test]
    fn approved_appeal_dm_names_the_resolver_and_uses_the_decision_time() {
        let message = json_of(appeal_decision_dm(
            &appeal(action(ActionType::Timeout, 600, 0)),
            AppealVerdict::Accepted,
            UserId::new(40),
            AVATAR,
            at(1_700_001_000),
        ));
        let embed = &message["embeds"][0];
        assert_eq!(embed["title"], "✅ Appeal Approved");
        assert_eq!(embed["color"], 0x00_FF00);
        assert_eq!(embed["timestamp"], "2023-11-14T22:30:00Z");
        assert_eq!(field(embed, "Action Type"), Some("⏱️ TIMEOUT"));
        assert_eq!(field(embed, "Resolved By"), Some("<@40>"));
        assert_eq!(
            field(embed, "Duration"),
            Some("10m — expires <t:1700000600:R>")
        );
        assert_eq!(embed["thumbnail"]["url"], AVATAR);
        assert_no_empty_fields(embed);
    }

    #[test]
    fn rejected_appeal_dm_is_red() {
        let message = json_of(appeal_decision_dm(
            &appeal(action(ActionType::Ban, 0, 0)),
            AppealVerdict::Rejected,
            UserId::new(40),
            AVATAR,
            at(1_700_001_000),
        ));
        assert_eq!(message["embeds"][0]["title"], "❌ Appeal Rejected");
        assert_eq!(message["embeds"][0]["color"], 0xFF_0000);
    }

    #[test]
    fn resolved_appeal_replaces_buttons_with_a_resolver_field() {
        let embed = json_of(CreateMessage::new().embed(appeal_resolved(
            &appeal(action(ActionType::Ban, 0, Action::PERMANENT_BAN)),
            AppealVerdict::Rejected,
            UserId::new(40),
        )))["embeds"][0]
            .clone();

        assert_eq!(embed["title"], "❌ Appeal Rejected");
        assert_eq!(embed["color"], 0xFF_0000);
        assert_eq!(embed["timestamp"], "2023-11-14T22:21:40Z");
        assert_eq!(field(&embed, "Resolved by"), Some("<@40>"));
        assert_eq!(field(&embed, "Appellant"), Some("<@20>"));
        assert!(embed.get("thumbnail").is_none());
        assert_eq!(field(&embed, "Duration"), None);
    }

    #[test]
    fn appeal_reason_erased_by_retention_is_explained() {
        let mut erased = appeal(action(ActionType::Kick, 0, 0));
        erased.reason.clear();
        let embed = embed_of(appeal_for_appellant(&erased, AVATAR));
        assert_eq!(field(&embed, "Appeal Reason"), Some(NO_APPEAL_REASON));
        assert_no_empty_fields(&embed);
    }

    #[test]
    fn rollback_notice_uses_the_reversal_wording_for_durations() {
        let message = json_of(rollback(
            &action(ActionType::Timeout, 600, 0),
            AVATAR,
            UserId::new(40),
            "Mistaken match",
            at(1_700_002_000),
        ));
        let embed = &message["embeds"][0];
        assert_eq!(embed["title"], "↩️ Action Reversed — TIMEOUT");
        assert_eq!(embed["color"], 0x00_FF00);
        assert_eq!(embed["timestamp"], "2023-11-14T22:46:40Z");
        assert_eq!(field(embed, "User"), Some("<@20>"));
        assert_eq!(field(embed, "Rollback Reason"), Some("Mistaken match"));
        assert_eq!(field(embed, "Reversed By"), Some("<@40>"));
        assert_eq!(
            field(embed, "Original Duration"),
            Some("10m — would have expired <t:1700000600:R>")
        );
        assert_eq!(field(embed, "Duration"), None);
        assert_eq!(
            embed["footer"]["text"],
            format!("Action ID: {}", Uuid::from_u128(0xA1))
        );
    }

    #[test]
    fn rollback_without_a_reason_still_has_a_value() {
        let embed = embed_of(rollback(
            &action(ActionType::Warn, 0, 0),
            AVATAR,
            UserId::new(40),
            "",
            at(1_700_002_000),
        ));
        assert_eq!(field(&embed, "Rollback Reason"), Some(NO_REASON));
        assert_no_empty_fields(&embed);
    }

    #[test]
    fn welcome_reports_unset_channels_with_next_steps() {
        let embed = serde_json::to_value(welcome(None, None)).expect("serializes");

        assert_eq!(embed["title"], "👋 Thanks for adding Modcord!");
        assert_eq!(embed["color"], 0x00_FFFF);
        assert!(
            embed["description"]
                .as_str()
                .is_some_and(|d| d.contains("AI moderator"))
        );
        assert_eq!(
            field(&embed, "Already set up for you"),
            Some(
                "• Rules channel: not found yet. Set one with `/preferences rules_channel`\n\
                 • Audit log channel: not set. Pick one with `/preferences audit_channel`\n\
                 • AI moderation is on with sensible defaults"
            )
        );
        assert_eq!(
            field(&embed, "What to do next"),
            Some(
                "1. Run `/setup` to check permissions and role order. Drag Modcord's role above the roles it should moderate.\n\
                 2. Make sure your rules are posted in the rules channel above.\n\
                 3. Tune actions and channels with `/preferences`.\n\
                 4. Use `/exclude` to skip trusted users, roles or channels.\n\
                 5. Run `/help` to see every command."
            )
        );
        assert_eq!(
            field(&embed, "Good to know"),
            Some(
                "• Users can appeal actions with `/appeal submit`.\n\
                 • Staff can undo any action with `/rollback action`."
            )
        );
        assert_no_empty_fields(&embed);
    }

    #[test]
    fn welcome_links_resolved_channels() {
        let embed = serde_json::to_value(welcome(
            Some(ChannelId::new(111)),
            Some(ChannelId::new(222)),
        ))
        .expect("serializes");
        let set_up = field(&embed, "Already set up for you").expect("field");
        assert!(set_up.contains("• Rules channel: <#111>\n"));
        assert!(set_up.contains("• Audit log channel: <#222>\n"));
    }
}
