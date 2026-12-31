//! Port of `datatypes/action/{ActionType,ActionData,ActionDataBuilder,MessageDeletion}.java`.
//! `ActionDataBuilder` disappears: it only existed to accumulate a `List` before constructing an
//! immutable record, which in Rust is just building a `Vec` first. Null checks disappear too —
//! non-`Option` fields cannot be null.
use crate::ids::{ChannelId, GuildId, MessageId, UserId};
use chrono::{DateTime, Utc};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActionType { Ban, Unban, Kick, Warn, Delete, Timeout, Null }

impl ActionType {
    pub const fn value(self) -> &'static str {
        match self {
            Self::Ban => "ban", Self::Unban => "unban", Self::Kick => "kick", Self::Warn => "warn",
            Self::Delete => "delete", Self::Timeout => "timeout", Self::Null => "null",
        }
    }
    /// Java `ActionType.parseActionType`: lowercase+strip, `null`/unknown -> None (NULL is *not* parseable here).
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_lowercase().as_str() {
            "warn" => Self::Warn, "timeout" => Self::Timeout, "delete" => Self::Delete,
            "kick" => Self::Kick, "ban" => Self::Ban, "unban" => Self::Unban,
            _ => return None,
        })
    }
    pub const fn moderation_actions() -> [Self; 5] {
        [Self::Warn, Self::Timeout, Self::Delete, Self::Kick, Self::Ban]
    }
}
impl std::fmt::Display for ActionType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.value()) }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageDeletion { pub channel_id: ChannelId, pub message_id: MessageId }

#[derive(Clone, Debug, PartialEq)]
pub struct ActionData {
    pub id: Uuid,
    pub timestamp: DateTime<Utc>,
    pub guild_id: GuildId,
    pub user_id: UserId,
    pub moderator_id: UserId,
    pub action: ActionType,
    pub reason: String,
    pub timeout_duration: i64,
    pub ban_duration: i64,
    pub deletions: Vec<MessageDeletion>,
}
