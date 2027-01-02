use anyhow::Result;
use serenity::model::id::{ChannelId, GuildId};
use sqlx::Row;
use sqlx::postgres::PgRow;

use super::{Database, optional_id};
use crate::model::GuildPreferences;

impl Database {
    /// `None` means the server has never been set up.
    pub async fn preferences(&self, guild: GuildId) -> Result<Option<GuildPreferences>> {
        self.run("load guild preferences", async |connection| {
            sqlx::query(
                "SELECT ai_enabled, rules_channel_id, audit_log_channel_id, \
                        auto_warn_enabled, auto_delete_enabled, auto_timeout_enabled, \
                        auto_kick_enabled, auto_ban_enabled, remove_on_delete, appeals_enabled \
                 FROM guild_preferences WHERE guild_id = $1",
            )
            .bind(i64::from(guild))
            .fetch_optional(connection)
            .await?
            .map(|row| from_row(guild, &row))
            .transpose()
        })
        .await
    }

    /// Stores the channels a server setup chose. A channel that is already set keeps its value, so a setup
    /// fills in only what is still unset. Nothing else in the row is written, so a change made by
    /// `/preferences` while the setup was running survives it.
    pub async fn save_setup_channels(
        &self,
        guild: GuildId,
        rules_channel: Option<ChannelId>,
        audit_log_channel: Option<ChannelId>,
    ) -> Result<()> {
        self.run("save a server's setup channels", async |connection| {
            sqlx::query(
                "INSERT INTO guild_preferences (guild_id, rules_channel_id, audit_log_channel_id) \
                 VALUES ($1, $2, $3) \
                 ON CONFLICT (guild_id) DO UPDATE SET \
                    rules_channel_id = COALESCE(guild_preferences.rules_channel_id, EXCLUDED.rules_channel_id), \
                    audit_log_channel_id = COALESCE(guild_preferences.audit_log_channel_id, EXCLUDED.audit_log_channel_id)",
            )
            .bind(i64::from(guild))
            .bind(rules_channel.map(i64::from))
            .bind(audit_log_channel.map(i64::from))
            .execute(connection)
            .await?;
            Ok(())
        })
        .await
    }

    pub async fn save_preferences(&self, preferences: &GuildPreferences) -> Result<()> {
        self.run("save guild preferences", async |connection| {
            sqlx::query(
                "INSERT INTO guild_preferences \
                    (guild_id, ai_enabled, rules_channel_id, audit_log_channel_id, \
                     auto_warn_enabled, auto_delete_enabled, auto_timeout_enabled, \
                     auto_kick_enabled, auto_ban_enabled, remove_on_delete, appeals_enabled) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
                 ON CONFLICT (guild_id) DO UPDATE SET \
                    ai_enabled = EXCLUDED.ai_enabled, \
                    rules_channel_id = EXCLUDED.rules_channel_id, \
                    audit_log_channel_id = EXCLUDED.audit_log_channel_id, \
                    auto_warn_enabled = EXCLUDED.auto_warn_enabled, \
                    auto_delete_enabled = EXCLUDED.auto_delete_enabled, \
                    auto_timeout_enabled = EXCLUDED.auto_timeout_enabled, \
                    auto_kick_enabled = EXCLUDED.auto_kick_enabled, \
                    auto_ban_enabled = EXCLUDED.auto_ban_enabled, \
                    remove_on_delete = EXCLUDED.remove_on_delete, \
                    appeals_enabled = EXCLUDED.appeals_enabled",
            )
            .bind(i64::from(preferences.guild_id))
            .bind(preferences.ai_enabled)
            .bind(preferences.rules_channel_id.map(i64::from))
            .bind(preferences.audit_log_channel_id.map(i64::from))
            .bind(preferences.auto_warn)
            .bind(preferences.auto_delete)
            .bind(preferences.auto_timeout)
            .bind(preferences.auto_kick)
            .bind(preferences.auto_ban)
            .bind(preferences.remove_on_delete)
            .bind(preferences.appeals_enabled)
            .execute(connection)
            .await?;
            Ok(())
        })
        .await
    }
}

fn from_row(guild_id: GuildId, row: &PgRow) -> sqlx::Result<GuildPreferences> {
    Ok(GuildPreferences {
        guild_id,
        ai_enabled: row.try_get("ai_enabled")?,
        rules_channel_id: optional_id::<ChannelId>(row, "rules_channel_id")?,
        audit_log_channel_id: optional_id::<ChannelId>(row, "audit_log_channel_id")?,
        auto_warn: row.try_get("auto_warn_enabled")?,
        auto_delete: row.try_get("auto_delete_enabled")?,
        auto_timeout: row.try_get("auto_timeout_enabled")?,
        auto_kick: row.try_get("auto_kick_enabled")?,
        auto_ban: row.try_get("auto_ban_enabled")?,
        remove_on_delete: row.try_get("remove_on_delete")?,
        appeals_enabled: row.try_get("appeals_enabled")?,
    })
}
