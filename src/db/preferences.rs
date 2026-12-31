use anyhow::Result;
use serenity::model::id::{ChannelId, GuildId};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};

use super::{Db, id, optional_id};
use crate::model::GuildPreferences;

impl Db {
    /// `None` means the server has never been set up.
    pub async fn preferences(&self, guild: GuildId) -> Result<Option<GuildPreferences>> {
        self.run("load guild preferences", async |connection| {
            sqlx::query(
                "SELECT guild_id, ai_enabled, rules_channel_id, audit_log_channel_id, \
                        auto_warn_enabled, auto_delete_enabled, auto_timeout_enabled, \
                        auto_kick_enabled, auto_ban_enabled, remove_on_delete, appeals_enabled \
                 FROM guild_preferences WHERE guild_id = $1",
            )
            .bind(i64::from(guild))
            .fetch_optional(connection)
            .await?
            .map(|row| from_row(&row))
            .transpose()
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

/// Most tables reference `guild_preferences`, so writes to them create the row first.
pub(super) async fn ensure_guild(
    connection: &mut PgConnection,
    guild: GuildId,
) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO guild_preferences (guild_id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(i64::from(guild))
        .execute(connection)
        .await?;
    Ok(())
}

fn from_row(row: &PgRow) -> sqlx::Result<GuildPreferences> {
    Ok(GuildPreferences {
        guild_id: id(row, "guild_id")?,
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
