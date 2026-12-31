//! Port of `datatypes/discord/{GuildID,UserID,ChannelID,MessageID,RoleID}.java`.
//!
//! Java: five hand-written `record XID(long value)` classes (~65 lines each, mostly null checks and
//! JDA lookups). Rust: one macro. Parsing from a string fails with a typed error instead of
//! `NumberFormatException`. The JDA-coupled `toGuild()/toUser()/...` helpers are intentionally
//! *not* ported: in a Rust port those become methods on the Discord client wrapper (serenity/twilight).
use std::{fmt, str::FromStr};

#[derive(Debug, thiserror::Error)]
#[error("invalid snowflake {0:?}")]
pub struct ParseIdError(pub String);

macro_rules! snowflake {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub u64);

        impl $name {
            /// Discord ids fit in a positive i64 until 2084; Postgres columns are BIGINT.
            pub fn as_db(self) -> i64 { self.0 as i64 }
            pub fn from_db(v: i64) -> Self { Self(v as u64) }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{}", self.0) }
        }
        impl FromStr for $name {
            type Err = ParseIdError;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                s.trim().parse::<u64>().map(Self).map_err(|_| ParseIdError(s.to_owned()))
            }
        }
    };
}

snowflake!(GuildId);
snowflake!(UserId);
snowflake!(ChannelId);
snowflake!(MessageId);
snowflake!(RoleId);
