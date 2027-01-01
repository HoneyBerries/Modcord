//! The JSON Discord sends, built from a few ids. Only the fields the bot reads are meaningful, but each
//! object is complete enough for serenity to deserialise it.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

pub const GUILD: u64 = 1_001;
pub const GENERAL: u64 = 1_002;
pub const AUDIT: u64 = 1_003;
pub const DM: u64 = 1_005;
pub const BOT: u64 = 1_010;
pub const APPLICATION: u64 = 1_011;
pub const OWNER: u64 = 1_012;
pub const MODERATOR: u64 = 1_013;
pub const MODERATOR_ROLE: u64 = 1_020;
pub const ALICE: u64 = 2_001;
pub const BOB: u64 = 2_002;
pub const CHARLIE: u64 = 2_003;
pub const COMMAND: u64 = 1_050;

/// The Manage Server permission, which the `/preferences` panel requires.
pub const MANAGE_GUILD: u64 = 0x20;

pub fn timestamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Micros, false)
}

pub fn user(id: u64, name: &str, bot: bool) -> Value {
    json!({
        "id": id.to_string(),
        "username": name,
        "discriminator": "0",
        "global_name": name,
        "avatar": null,
        "bot": bot,
    })
}

pub fn member(user_id: u64, name: &str, roles: &[u64], permissions: u64) -> Value {
    json!({
        "user": user(user_id, name, false),
        "nick": null,
        "roles": roles.iter().map(u64::to_string).collect::<Vec<_>>(),
        "joined_at": timestamp(Utc::now() - chrono::TimeDelta::days(30)),
        "deaf": false,
        "mute": false,
        "flags": 0,
        "permissions": permissions.to_string(),
    })
}

/// A chat message written by `author` in `channel` of the test server.
pub fn message(id: u64, channel: u64, author: &Value, content: &str, sent: DateTime<Utc>) -> Value {
    json!({
        "id": id.to_string(),
        "channel_id": channel.to_string(),
        "guild_id": GUILD.to_string(),
        "author": author,
        "content": content,
        "timestamp": timestamp(sent),
        "edited_timestamp": null,
        "tts": false,
        "mention_everyone": false,
        "mentions": [],
        "mention_roles": [],
        "attachments": [],
        "embeds": [],
        "pinned": false,
        "type": 0,
        "flags": 0,
    })
}

pub fn guild(roles: &[(u64, &str)], channels: &[(u64, &str)], members: Vec<Value>) -> Value {
    let roles: Vec<Value> = std::iter::once((GUILD, "@everyone"))
        .chain(roles.iter().copied())
        .map(|(id, name)| {
            json!({
                "id": id.to_string(),
                "name": name,
                "color": 0,
                "colors": {"primary_color": 0, "secondary_color": null, "tertiary_color": null},
                "hoist": false,
                "position": 0,
                "permissions": "0",
                "managed": false,
                "mentionable": false,
                "flags": 0,
            })
        })
        .collect();
    let channels: Vec<Value> = channels
        .iter()
        .map(|(id, name)| {
            json!({
                "id": id.to_string(),
                "type": 0,
                "guild_id": GUILD.to_string(),
                "name": name,
                "position": 0,
                "permission_overwrites": [],
                "nsfw": false,
                "parent_id": null,
                "topic": null,
                "rate_limit_per_user": 0,
            })
        })
        .collect();
    json!({
        "id": GUILD.to_string(),
        "name": "Test Server",
        "owner_id": OWNER.to_string(),
        "icon": null,
        "banner": null,
        "splash": null,
        "discovery_splash": null,
        "afk_timeout": 300,
        "verification_level": 0,
        "default_message_notifications": 0,
        "explicit_content_filter": 0,
        "mfa_level": 0,
        "premium_tier": 0,
        "premium_subscription_count": 0,
        "preferred_locale": "en-US",
        "system_channel_flags": 0,
        "features": [],
        "emojis": [],
        "stickers": [],
        "roles": roles,
        "channels": channels,
        "threads": [],
        "members": members,
        "stage_instances": [],
        "guild_scheduled_events": [],
        "voice_states": [],
        "presences": [],
        "joined_at": timestamp(Utc::now() - chrono::TimeDelta::days(60)),
        "large": false,
        "member_count": 3,
        "unavailable": false,
        "nsfw_level": 0,
        "premium_progress_bar_enabled": false,
        "safety_alerts_channel_id": null,
        "incidents_data": null,
        "max_video_channel_users": 25,
        "max_stage_video_channel_users": 50,
        "hub_type": null,
        "latest_onboarding_question_id": null,
        "embedded_activities": [],
        "application_command_counts": {},
        "application_command_count": 0,
        "version": 0,
    })
}

pub fn ready(guilds: &[u64]) -> Value {
    json!({
        "v": 10,
        "user": {
            "id": BOT.to_string(),
            "username": "modcord-test",
            "discriminator": "0",
            "global_name": null,
            "avatar": null,
            "bot": true,
        },
        "guilds": guilds
            .iter()
            .map(|id| json!({"id": id.to_string(), "unavailable": true}))
            .collect::<Vec<_>>(),
        "session_id": "test-session",
        "resume_gateway_url": "ws://127.0.0.1:1",
        "application": {"id": APPLICATION.to_string(), "flags": 0},
    })
}

/// A slash command interaction for `/status ping`.
pub fn status_ping(interaction_id: u64, invoker: &Value) -> Value {
    json!({
        "id": interaction_id.to_string(),
        "application_id": APPLICATION.to_string(),
        "type": 2,
        "data": {
            "id": COMMAND.to_string(),
            "name": "status",
            "type": 1,
            "options": [{"name": "ping", "type": 1, "options": []}],
        },
        "guild_id": GUILD.to_string(),
        "channel_id": GENERAL.to_string(),
        "member": invoker,
        "token": format!("token-{interaction_id}"),
        "version": 1,
        "app_permissions": "0",
        "locale": "en-US",
        "guild_locale": "en-US",
        "entitlements": [],
        "authorizing_integration_owners": {},
        "attachment_size_limit": 10_485_760,
    })
}

/// A slash command `/debug purge channel:<channel>`.
pub fn debug_purge(interaction_id: u64, invoker: &Value, channel: u64) -> Value {
    json!({
        "id": interaction_id.to_string(),
        "application_id": APPLICATION.to_string(),
        "type": 2,
        "data": {
            "id": COMMAND.to_string(),
            "name": "debug",
            "type": 1,
            "options": [{
                "name": "purge",
                "type": 1,
                "options": [{"name": "channel", "type": 7, "value": channel.to_string()}],
            }],
            "resolved": {"channels": {
                channel.to_string(): {"id": channel.to_string(), "name": "general", "type": 0, "permissions": "0"},
            }},
        },
        "guild_id": GUILD.to_string(),
        "channel_id": GENERAL.to_string(),
        "member": invoker,
        "token": format!("token-{interaction_id}"),
        "version": 1,
        "app_permissions": "0",
        "locale": "en-US",
        "guild_locale": "en-US",
        "entitlements": [],
        "authorizing_integration_owners": {},
        "attachment_size_limit": 10_485_760,
    })
}

/// The reason form of an appeal, submitted with `reason` as its only answer.
pub fn appeal_form(interaction_id: u64, invoker: &Value, custom_id: &str, reason: &str) -> Value {
    json!({
        "id": interaction_id.to_string(),
        "application_id": APPLICATION.to_string(),
        "type": 5,
        "data": {
            "custom_id": custom_id,
            "components": [{
                "type": 1,
                "components": [{"type": 4, "custom_id": "reason", "value": reason}],
            }],
        },
        "guild_id": GUILD.to_string(),
        "channel_id": GENERAL.to_string(),
        "member": invoker,
        "token": format!("token-{interaction_id}"),
        "version": 1,
        "app_permissions": "0",
        "locale": "en-US",
        "guild_locale": "en-US",
        "entitlements": [],
        "authorizing_integration_owners": {},
        "attachment_size_limit": 10_485_760,
    })
}

/// A button press on a message the bot posted.
pub fn button_press(interaction_id: u64, invoker: &Value, custom_id: &str, on: &Value) -> Value {
    json!({
        "id": interaction_id.to_string(),
        "application_id": APPLICATION.to_string(),
        "type": 3,
        "data": {"custom_id": custom_id, "component_type": 2},
        "guild_id": GUILD.to_string(),
        "channel_id": GENERAL.to_string(),
        "member": invoker,
        "message": on,
        "token": format!("token-{interaction_id}"),
        "version": 1,
        "app_permissions": "0",
        "locale": "en-US",
        "guild_locale": "en-US",
        "entitlements": [],
        "authorizing_integration_owners": {},
        "attachment_size_limit": 10_485_760,
    })
}
