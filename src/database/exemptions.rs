//! Users, roles and channels a server has excluded from moderation.

use anyhow::Result;
use serenity::model::id::{ChannelId, GuildId, RoleId, UserId};

use super::{Database, optional_id};
use crate::model::{Exempt, Exemptions};

impl Database {
    pub async fn exemptions(&self, guild: GuildId) -> Result<Exemptions> {
        self.run("load exemptions", async |connection| {
            let rows = sqlx::query(
                "SELECT user_id, role_id, channel_id FROM guild_moderation_exemptions \
                 WHERE guild_id = $1 ORDER BY created_at",
            )
            .bind(i64::from(guild))
            .fetch_all(connection)
            .await?;

            let mut exemptions = Exemptions::default();
            for row in &rows {
                exemptions
                    .users
                    .extend(optional_id::<UserId>(row, "user_id")?);
                exemptions
                    .roles
                    .extend(optional_id::<RoleId>(row, "role_id")?);
                exemptions
                    .channels
                    .extend(optional_id::<ChannelId>(row, "channel_id")?);
            }
            Ok(exemptions)
        })
        .await
    }

    /// Excluding something that is already excluded changes nothing. An administrator asked for
    /// this, so unlike other writes it sets the server up if need be.
    pub async fn add_exemption(&self, guild: GuildId, target: Exempt) -> Result<()> {
        let (sql, target_id) = match target {
            Exempt::User(user) => (
                "INSERT INTO guild_moderation_exemptions (guild_id, user_id) VALUES ($1, $2) \
                 ON CONFLICT (guild_id, user_id) WHERE user_id IS NOT NULL DO NOTHING",
                i64::from(user),
            ),
            Exempt::Role(role) => (
                "INSERT INTO guild_moderation_exemptions (guild_id, role_id) VALUES ($1, $2) \
                 ON CONFLICT (guild_id, role_id) WHERE role_id IS NOT NULL DO NOTHING",
                i64::from(role),
            ),
            Exempt::Channel(channel) => (
                "INSERT INTO guild_moderation_exemptions (guild_id, channel_id) VALUES ($1, $2) \
                 ON CONFLICT (guild_id, channel_id) WHERE channel_id IS NOT NULL DO NOTHING",
                i64::from(channel),
            ),
        };
        self.transaction("add an exemption", async |connection| {
            sqlx::query(
                "INSERT INTO guild_preferences (guild_id) VALUES ($1) ON CONFLICT DO NOTHING",
            )
            .bind(i64::from(guild))
            .execute(&mut *connection)
            .await?;
            sqlx::query(sql)
                .bind(i64::from(guild))
                .bind(target_id)
                .execute(connection)
                .await?;
            Ok(())
        })
        .await
    }

    pub async fn remove_exemption(&self, guild: GuildId, target: Exempt) -> Result<()> {
        let (sql, target_id) = match target {
            Exempt::User(user) => (
                "DELETE FROM guild_moderation_exemptions WHERE guild_id = $1 AND user_id = $2",
                i64::from(user),
            ),
            Exempt::Role(role) => (
                "DELETE FROM guild_moderation_exemptions WHERE guild_id = $1 AND role_id = $2",
                i64::from(role),
            ),
            Exempt::Channel(channel) => (
                "DELETE FROM guild_moderation_exemptions WHERE guild_id = $1 AND channel_id = $2",
                i64::from(channel),
            ),
        };
        self.run("remove an exemption", async |connection| {
            sqlx::query(sql)
                .bind(i64::from(guild))
                .bind(target_id)
                .execute(connection)
                .await?;
            Ok(())
        })
        .await
    }
}
