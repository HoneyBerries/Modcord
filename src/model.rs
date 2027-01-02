//! The domain types shared by the database, the moderation pipeline and the commands.

use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serenity::model::id::{ChannelId, GuildId, MessageId, RoleId, UserId};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionType {
    Ban,
    Unban,
    Kick,
    Warn,
    Delete,
    Timeout,
    /// The model looked at a user and decided nothing should happen.
    Null,
}

impl ActionType {
    /// The actions a server can switch on and off, in the order they are presented to users.
    pub const TOGGLEABLE: [Self; 5] = [
        Self::Warn,
        Self::Timeout,
        Self::Delete,
        Self::Kick,
        Self::Ban,
    ];

    const ALL: [Self; 7] = [
        Self::Ban,
        Self::Unban,
        Self::Kick,
        Self::Warn,
        Self::Delete,
        Self::Timeout,
        Self::Null,
    ];

    /// The lowercase name used in prompts, model output and messages to users.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ban => "ban",
            Self::Unban => "unban",
            Self::Kick => "kick",
            Self::Warn => "warn",
            Self::Delete => "delete",
            Self::Timeout => "timeout",
            Self::Null => "null",
        }
    }

    /// The spelling stored in `guild_moderation_actions.action`.
    pub fn database_name(self) -> &'static str {
        match self {
            Self::Ban => "BAN",
            Self::Unban => "UNBAN",
            Self::Kick => "KICK",
            Self::Warn => "WARN",
            Self::Delete => "DELETE",
            Self::Timeout => "TIMEOUT",
            Self::Null => "NULL",
        }
    }

    pub fn is_appealable(self) -> bool {
        matches!(self, Self::Ban | Self::Kick | Self::Timeout)
    }
}

impl fmt::Display for ActionType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown action type {0:?}")]
pub struct UnknownActionType(pub String);

impl FromStr for ActionType {
    type Err = UnknownActionType;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let name = s.trim();
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str().eq_ignore_ascii_case(name))
            .ok_or_else(|| UnknownActionType(s.to_owned()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MessageDeletion {
    pub channel_id: ChannelId,
    pub message_id: MessageId,
}

/// A moderation action, whether decided by the model or taken by a human moderator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    pub id: Uuid,
    pub created_at: DateTime<Utc>,
    pub guild_id: GuildId,
    pub user_id: UserId,
    /// The bot's own id for automated actions.
    pub moderator_id: UserId,
    pub kind: ActionType,
    pub reason: String,
    /// Zero when the action is not a timeout.
    pub timeout_secs: i64,
    /// [`Action::PERMANENT_BAN`] or zero means the ban never expires on its own.
    pub ban_secs: i64,
    pub deletions: Vec<MessageDeletion>,
}

impl Action {
    pub const PERMANENT_BAN: i64 = -1;
}

/// A user's request to have an action reconsidered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Appeal {
    pub id: Uuid,
    pub submitted_at: DateTime<Utc>,
    pub guild_id: GuildId,
    pub user_id: UserId,
    /// Empty once the retention period for resolved appeals has passed.
    pub reason: String,
    pub action: Action,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuildPreferences {
    pub guild_id: GuildId,
    pub ai_enabled: bool,
    pub rules_channel_id: Option<ChannelId>,
    pub audit_log_channel_id: Option<ChannelId>,
    pub auto_warn: bool,
    pub auto_delete: bool,
    pub auto_timeout: bool,
    pub auto_kick: bool,
    pub auto_ban: bool,
    /// Whether a deleted message also leaves the moderation queue. Off by default to catch ghost pings.
    pub remove_on_delete: bool,
    pub appeals_enabled: bool,
}

impl GuildPreferences {
    /// What a server gets before anyone has changed a setting.
    pub fn new(guild_id: GuildId) -> Self {
        Self {
            guild_id,
            ai_enabled: true,
            rules_channel_id: None,
            audit_log_channel_id: None,
            auto_warn: true,
            auto_delete: true,
            auto_timeout: true,
            auto_kick: true,
            auto_ban: true,
            remove_on_delete: false,
            appeals_enabled: true,
        }
    }

    /// Whether the model may take this action here. Doing nothing is always allowed; unbanning never is.
    pub fn allows(&self, kind: ActionType) -> bool {
        match kind {
            ActionType::Warn => self.auto_warn,
            ActionType::Delete => self.auto_delete,
            ActionType::Timeout => self.auto_timeout,
            ActionType::Kick => self.auto_kick,
            ActionType::Ban => self.auto_ban,
            ActionType::Null => true,
            ActionType::Unban => false,
        }
    }

    /// Has no effect for actions that are not in [`ActionType::TOGGLEABLE`].
    pub fn set_allowed(&mut self, kind: ActionType, allowed: bool) {
        let flag = match kind {
            ActionType::Warn => &mut self.auto_warn,
            ActionType::Delete => &mut self.auto_delete,
            ActionType::Timeout => &mut self.auto_timeout,
            ActionType::Kick => &mut self.auto_kick,
            ActionType::Ban => &mut self.auto_ban,
            ActionType::Unban | ActionType::Null => return,
        };
        *flag = allowed;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildRules {
    pub guild_id: GuildId,
    pub rules_channel_id: Option<ChannelId>,
    pub rules_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelGuidelines {
    pub guild_id: GuildId,
    pub channel_id: ChannelId,
    pub text: Option<String>,
}

/// One thing a server has excluded from moderation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Exempt {
    User(UserId),
    Role(RoleId),
    Channel(ChannelId),
}

/// Everything a server has excluded from moderation, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Exemptions {
    pub users: Vec<UserId>,
    pub roles: Vec<RoleId>,
    pub channels: Vec<ChannelId>,
}

impl Exemptions {
    /// Whether this exclusion is one of the stored ones.
    pub fn lists(&self, target: Exempt) -> bool {
        match target {
            Exempt::User(user) => self.users.contains(&user),
            Exempt::Role(role) => self.roles.contains(&role),
            Exempt::Channel(channel) => self.channels.contains(&channel),
        }
    }

    /// Whether a message by `user`, who holds `roles`, in `channel` must be ignored.
    pub fn covers(&self, user: UserId, channel: ChannelId, roles: &[RoleId]) -> bool {
        self.users.contains(&user)
            || self.channels.contains(&channel)
            || roles.iter().any(|role| self.roles.contains(role))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_types_parse_loosely_and_reject_unknown_names() {
        assert_eq!(" BaN ".parse(), Ok(ActionType::Ban));
        assert_eq!("NULL".parse(), Ok(ActionType::Null));
        for kind in ActionType::ALL {
            assert_eq!(kind.database_name().parse(), Ok(kind));
            assert_eq!(kind.to_string().parse(), Ok(kind));
        }
        assert_eq!(
            "softban".parse::<ActionType>(),
            Err(UnknownActionType("softban".into()))
        );
        assert!("".parse::<ActionType>().is_err());
    }

    #[test]
    fn preferences_gate_exactly_the_toggled_action() {
        let fresh = GuildPreferences::new(GuildId::new(1));
        for disabled in ActionType::TOGGLEABLE {
            let mut preferences = fresh;
            preferences.set_allowed(disabled, false);
            for kind in ActionType::TOGGLEABLE {
                assert_eq!(preferences.allows(kind), kind != disabled, "{kind}");
            }
            assert!(preferences.allows(ActionType::Null));
        }
    }

    #[test]
    fn unban_can_never_be_enabled() {
        let mut preferences = GuildPreferences::new(GuildId::new(1));
        preferences.set_allowed(ActionType::Unban, true);
        preferences.set_allowed(ActionType::Null, false);
        assert!(!preferences.allows(ActionType::Unban));
        assert!(preferences.allows(ActionType::Null));
        assert_eq!(preferences, GuildPreferences::new(GuildId::new(1)));
    }

    #[test]
    fn exemptions_match_user_channel_or_any_held_role() {
        let exemptions = Exemptions {
            users: vec![UserId::new(1)],
            roles: vec![RoleId::new(2)],
            channels: vec![ChannelId::new(3)],
        };
        let (user, channel, role) = (UserId::new(9), ChannelId::new(9), RoleId::new(9));

        assert!(!exemptions.covers(user, channel, &[role]));
        assert!(exemptions.covers(UserId::new(1), channel, &[]));
        assert!(exemptions.covers(user, ChannelId::new(3), &[]));
        assert!(exemptions.covers(user, channel, &[role, RoleId::new(2)]));
        // Ids of different kinds share a number space and must not match each other.
        assert!(!exemptions.covers(UserId::new(2), ChannelId::new(1), &[RoleId::new(3)]));
    }
}
