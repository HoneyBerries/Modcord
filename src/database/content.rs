//! The server rules and channel guidelines shown to the model.

use anyhow::Result;
use serenity::model::id::{ChannelId, GuildId};
use sqlx::Row;

use super::{Database, optional_id};
use crate::model::{ChannelGuidelines, GuildRules};

impl Database {
    pub async fn guild_rules(&self, guild: GuildId) -> Result<Option<GuildRules>> {
        self.run("load guild rules", async |connection| {
            sqlx::query("SELECT rules_channel_id, rules_text FROM guild_rules WHERE guild_id = $1")
                .bind(i64::from(guild))
                .fetch_optional(connection)
                .await?
                .map(|row| {
                    Ok(GuildRules {
                        guild_id: guild,
                        rules_channel_id: optional_id(&row, "rules_channel_id")?,
                        rules_text: row.try_get("rules_text")?,
                    })
                })
                .transpose()
        })
        .await
    }

    /// Fails with [`Gone`](super::Gone) if the server has no stored data.
    pub async fn save_guild_rules(&self, rules: &GuildRules) -> Result<()> {
        self.run("save guild rules", async |connection| {
            sqlx::query(
                "INSERT INTO guild_rules (guild_id, rules_channel_id, rules_text) \
                 VALUES ($1, $2, $3) \
                 ON CONFLICT (guild_id) DO UPDATE SET \
                    rules_channel_id = EXCLUDED.rules_channel_id, \
                    rules_text = EXCLUDED.rules_text",
            )
            .bind(i64::from(rules.guild_id))
            .bind(rules.rules_channel_id.map(i64::from))
            .bind(rules.rules_text.as_deref())
            .execute(connection)
            .await?;
            Ok(())
        })
        .await
    }

    pub async fn channel_guidelines(
        &self,
        guild: GuildId,
        channel: ChannelId,
    ) -> Result<Option<ChannelGuidelines>> {
        self.run("load channel guidelines", async |connection| {
            sqlx::query(
                "SELECT guidelines FROM guild_channel_guidelines \
                 WHERE guild_id = $1 AND channel_id = $2",
            )
            .bind(i64::from(guild))
            .bind(i64::from(channel))
            .fetch_optional(connection)
            .await?
            .map(|row| {
                Ok(ChannelGuidelines {
                    guild_id: guild,
                    channel_id: channel,
                    text: row.try_get("guidelines")?,
                })
            })
            .transpose()
        })
        .await
    }

    /// Every channel's stored guidelines in the server.
    pub async fn guild_channel_guidelines(&self, guild: GuildId) -> Result<Vec<ChannelGuidelines>> {
        self.run("load channel guidelines", async |connection| {
            let rows = sqlx::query(
                "SELECT channel_id, guidelines FROM guild_channel_guidelines WHERE guild_id = $1",
            )
            .bind(i64::from(guild))
            .fetch_all(connection)
            .await?;
            let mut stored = Vec::with_capacity(rows.len());
            for row in &rows {
                if let Some(channel_id) = optional_id::<ChannelId>(row, "channel_id")? {
                    stored.push(ChannelGuidelines {
                        guild_id: guild,
                        channel_id,
                        text: row.try_get("guidelines")?,
                    });
                }
            }
            Ok(stored)
        })
        .await
    }

    /// Fails with [`Gone`](super::Gone) if the server has no stored data.
    pub async fn save_channel_guidelines(&self, guidelines: &ChannelGuidelines) -> Result<()> {
        self.run("save channel guidelines", async |connection| {
            sqlx::query(
                "INSERT INTO guild_channel_guidelines (guild_id, channel_id, guidelines) \
                 VALUES ($1, $2, $3) \
                 ON CONFLICT (guild_id, channel_id) DO UPDATE SET \
                    guidelines = EXCLUDED.guidelines",
            )
            .bind(i64::from(guidelines.guild_id))
            .bind(i64::from(guidelines.channel_id))
            .bind(guidelines.text.as_deref())
            .execute(connection)
            .await?;
            Ok(())
        })
        .await
    }
}
