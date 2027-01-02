//! The database layer against a real PostgreSQL server, started per test in a container.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, SubsecRound, TimeDelta, Utc};
use modcord::config::DatabaseConfig;
use modcord::database::{Database, Gone};
use modcord::model::{
    Action, ActionType, ChannelGuidelines, Exempt, Exemptions, GuildPreferences, GuildRules,
    MessageDeletion,
};
use serenity::model::id::{ChannelId, GuildId, MessageId, RoleId, UserId};
use sqlx::migrate::Migrate;
use sqlx::{Connection, PgConnection};
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerAsync, ImageExt};
use testcontainers_modules::postgres::Postgres;
use uuid::Uuid;

/// Dumped from a database that Liquibase had migrated up to changelog v21.
const LIQUIBASE_V21: &str = include_str!("fixtures/liquibase_v21.sql");
const V22: &str = include_str!("../migrations/0022_rename_remove_on_delete.sql");
const V23: &str = include_str!("../migrations/0023_drop_ai_log.sql");

const VERSIONS: [i64; 22] = [
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 20, 21, 22, 23,
];
const FIXTURE_ACTION: Uuid = Uuid::from_u128(0x6f3c1d1e_0000_4000_8000_000000000001);
const MODERATOR: u64 = 900;

struct Server {
    _container: ContainerAsync<Postgres>,
    config: DatabaseConfig,
}

impl Server {
    async fn start() -> Result<Self> {
        let container = Postgres::default().with_tag("18-alpine").start().await?;
        let url = format!(
            "postgresql://{}:{}/postgres",
            container.get_host().await?,
            container.get_host_port_ipv4(5432).await?
        );
        Ok(Self {
            _container: container,
            config: DatabaseConfig {
                url,
                username: "postgres".into(),
            },
        })
    }

    async fn database(&self) -> Result<Database> {
        Database::connect(&self.config, "postgres").await
    }

    /// A connection outside the pool, to set up and inspect what the public API can't.
    async fn raw(&self) -> Result<PgConnection> {
        let url = self.config.url.replace("//", "//postgres:postgres@");
        Ok(PgConnection::connect(&url).await?)
    }

    async fn with_sql(sql: &'static str) -> Result<Self> {
        let server = Self::start().await?;
        sqlx::raw_sql(sql).execute(&mut server.raw().await?).await?;
        Ok(server)
    }
}

async fn count(connection: &mut PgConnection, table: &str) -> Result<i64> {
    let sql = format!("SELECT count(*) FROM {table}");
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .fetch_one(connection)
        .await?)
}

async fn exists(connection: &mut PgConnection, relation: &str) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
        .bind(relation)
        .fetch_one(connection)
        .await?)
}

/// `(version, execution_time)`; sqlx records -1 for a migration it marked without running.
async fn migrations(connection: &mut PgConnection) -> Result<Vec<(i64, i64)>> {
    Ok(
        sqlx::query_as("SELECT version, execution_time FROM _sqlx_migrations ORDER BY version")
            .fetch_all(connection)
            .await?,
    )
}

async fn liquibase_bookkeeping(connection: &mut PgConnection) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT row_to_json(c)::text FROM databasechangelog c \
         UNION ALL SELECT row_to_json(l)::text FROM databasechangeloglock l ORDER BY 1",
    )
    .fetch_all(connection)
    .await?)
}

fn now() -> DateTime<Utc> {
    // PostgreSQL keeps microseconds, so anything finer would not survive a round trip.
    Utc::now().trunc_subsecs(6)
}

fn days_ago(days: i64) -> DateTime<Utc> {
    now() - TimeDelta::days(days)
}

fn hours_ago(hours: i64) -> DateTime<Utc> {
    now() - TimeDelta::hours(hours)
}

fn action(guild: u64, user: u64, kind: ActionType) -> Action {
    Action {
        id: Uuid::new_v4(),
        created_at: now(),
        guild_id: GuildId::new(guild),
        user_id: UserId::new(user),
        moderator_id: UserId::new(MODERATOR),
        kind,
        reason: format!("{kind} reason"),
        timeout_secs: 0,
        ban_secs: 0,
        deletions: Vec::new(),
    }
}

fn deletion(channel: u64, message: u64) -> MessageDeletion {
    MessageDeletion {
        channel_id: ChannelId::new(channel),
        message_id: MessageId::new(message),
    }
}

fn ids(actions: &[Action]) -> Vec<Uuid> {
    actions.iter().map(|action| action.id).collect()
}

/// Each column of the bot's tables, to tell whether anything about the schema changed.
async fn columns(connection: &mut PgConnection) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT (table_name || '.' || column_name || ' ' || data_type || ' ' || is_nullable)::text \
         FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name NOT LIKE 'databasechangelog%' ORDER BY 1",
    )
    .fetch_all(connection)
    .await?)
}

async fn empty_schema(connection: &mut PgConnection) -> Result<()> {
    sqlx::raw_sql("DROP SCHEMA public CASCADE; CREATE SCHEMA public")
        .execute(connection)
        .await?;
    Ok(())
}

/// What onboarding does: nothing else can be written for a server before it.
async fn set_up(database: &Database, guilds: &[u64]) -> Result<()> {
    for &guild in guilds {
        database
            .save_preferences(&GuildPreferences::new(GuildId::new(guild)))
            .await?;
    }
    Ok(())
}

async fn record(database: &Database, actions: &[&Action]) -> Result<()> {
    for action in actions {
        database.record_action(action).await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn fresh_database_is_migrated_and_reconnecting_changes_nothing() -> Result<()> {
    let server = Server::start().await?;
    let guild = GuildId::new(1);

    let database = server.database().await?;
    assert_eq!(database.preferences(guild).await?, None);
    database
        .save_preferences(&GuildPreferences::new(guild))
        .await?;
    database.close().await;

    let mut raw = server.raw().await?;
    let first = migrations(&mut raw).await?;
    assert_eq!(first.iter().map(|m| m.0).collect::<Vec<_>>(), VERSIONS);
    assert!(first.iter().all(|m| m.1 >= 0));
    assert!(!exists(&mut raw, "databasechangelog").await?);
    assert!(!exists(&mut raw, "ai_log").await?);

    let database = server.database().await?;
    assert_eq!(
        database.preferences(guild).await?,
        Some(GuildPreferences::new(guild))
    );
    assert_eq!(migrations(&mut raw).await?, first);
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn takes_over_a_database_liquibase_left_at_v21() -> Result<()> {
    let server = Server::with_sql(LIQUIBASE_V21).await?;
    let mut raw = server.raw().await?;
    let bookkeeping = liquibase_bookkeeping(&mut raw).await?;

    let database = server.database().await?;

    let guild = GuildId::new(111);
    assert_eq!(
        database.preferences(guild).await?,
        Some(GuildPreferences {
            ai_enabled: false,
            audit_log_channel_id: Some(ChannelId::new(222)),
            remove_on_delete: true,
            ..GuildPreferences::new(guild)
        })
    );
    let ban = database
        .action(FIXTURE_ACTION)
        .await?
        .expect("the ban survives the takeover");
    assert_eq!(ban.kind, ActionType::Ban);
    assert_eq!(
        (ban.guild_id, ban.user_id, ban.moderator_id),
        (guild, UserId::new(333), UserId::new(444))
    );
    assert_eq!(ban.reason, "kept across the move to Rust");
    assert_eq!(ban.ban_secs, 3600);

    let applied = migrations(&mut raw).await?;
    assert_eq!(applied.iter().map(|m| m.0).collect::<Vec<_>>(), VERSIONS);
    for (version, execution_time) in &applied {
        assert_eq!(*execution_time == -1, *version <= 21, "v{version}");
    }
    assert!(!exists(&mut raw, "ai_log").await?);
    assert_eq!(liquibase_bookkeeping(&mut raw).await?, bookkeeping);

    database.close().await;
    let database = server.database().await?;
    assert_eq!(migrations(&mut raw).await?, applied);
    assert_eq!(database.action(FIXTURE_ACTION).await?, Some(ban));
    assert_eq!(liquibase_bookkeeping(&mut raw).await?, bookkeeping);
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn takes_over_a_fully_migrated_database_without_running_anything() -> Result<()> {
    let server = Server::with_sql(LIQUIBASE_V21).await?;
    let mut raw = server.raw().await?;
    // What the last Java release did to that database.
    sqlx::raw_sql(V22).execute(&mut raw).await?;
    sqlx::raw_sql(V23).execute(&mut raw).await?;
    sqlx::raw_sql(
        "INSERT INTO databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype) \
         VALUES ('22', 'modcord', 'db/changelog/changelog-v22.sql', now(), 24, 'EXECUTED'), \
                ('23', 'modcord', 'db/changelog/changelog-v23.sql', now(), 25, 'EXECUTED')",
    )
    .execute(&mut raw)
    .await?;
    let bookkeeping = liquibase_bookkeeping(&mut raw).await?;

    let database = server.database().await?;

    let applied = migrations(&mut raw).await?;
    assert_eq!(applied.iter().map(|m| m.0).collect::<Vec<_>>(), VERSIONS);
    assert!(applied.iter().all(|m| m.1 == -1), "{applied:?}");
    assert_eq!(liquibase_bookkeeping(&mut raw).await?, bookkeeping);
    assert!(database.action(FIXTURE_ACTION).await?.is_some());
    assert!(
        database
            .preferences(GuildId::new(111))
            .await?
            .is_some_and(|preferences| preferences.remove_on_delete)
    );
    // The adopted schema is usable for writes, not only reads.
    record(&database, &[&action(111, 5, ActionType::Warn)]).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_takeover_whose_pending_migration_fails_changes_nothing() -> Result<()> {
    let server = Server::with_sql(LIQUIBASE_V21).await?;
    let mut raw = server.raw().await?;
    // v22 succeeds, then v23 cannot drop the table that this depends on.
    sqlx::raw_sql("CREATE VIEW ai_log_readers AS SELECT * FROM ai_log")
        .execute(&mut raw)
        .await?;
    let before = columns(&mut raw).await?;
    let bookkeeping = liquibase_bookkeeping(&mut raw).await?;

    let Err(error) = server.database().await else {
        panic!("v23 should have failed");
    };
    assert!(
        format!("{error:#}").contains("nothing in it has been changed"),
        "{error:#}"
    );
    assert!(!exists(&mut raw, "_sqlx_migrations").await?);
    assert_eq!(columns(&mut raw).await?, before);
    assert_eq!(liquibase_bookkeeping(&mut raw).await?, bookkeeping);

    sqlx::raw_sql("DROP VIEW ai_log_readers")
        .execute(&mut raw)
        .await?;
    let database = server.database().await?;
    assert_eq!(migrations(&mut raw).await?.len(), VERSIONS.len());
    assert!(database.action(FIXTURE_ACTION).await?.is_some());
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn takes_over_from_any_liquibase_version_keeping_the_data() -> Result<()> {
    let server = Server::start().await?;
    let database = server.database().await?;
    let fresh = columns(&mut server.raw().await?).await?;
    database.close().await;
    let migrator = sqlx::migrate!();

    for latest in VERSIONS {
        let mut raw = server.raw().await?;
        empty_schema(&mut raw).await?;
        sqlx::raw_sql("CREATE TABLE databasechangelog (id TEXT, author TEXT, filename TEXT)")
            .execute(&mut raw)
            .await?;
        for migration in migrator.iter().filter(|m| m.version <= latest) {
            sqlx::raw_sql(migration.sql.clone())
                .execute(&mut raw)
                .await?;
            // Rows from the first version, for the later ones to carry along.
            if migration.version == 1 {
                sqlx::raw_sql(
                    "INSERT INTO guild_preferences (guild_id) VALUES (111); \
                     INSERT INTO guild_moderation_actions (id, guild_id, user_id, action) \
                     VALUES ('6f3c1d1e-0000-4000-8000-000000000001', 111, 333, 'BAN'); \
                     INSERT INTO guild_moderation_action_deletions \
                     VALUES ('6f3c1d1e-0000-4000-8000-000000000001', 5, 6)",
                )
                .execute(&mut raw)
                .await?;
            }
            record_changelog(&mut raw, migration.version).await?;
        }

        let database = server
            .database()
            .await
            .with_context(|| format!("taking over from v{latest}"))?;

        let applied = migrations(&mut raw).await?;
        assert_eq!(applied.iter().map(|m| m.0).collect::<Vec<_>>(), VERSIONS);
        for (version, execution_time) in applied {
            assert_eq!(
                execution_time == -1,
                version <= latest,
                "v{version} from v{latest}"
            );
        }
        assert_eq!(columns(&mut raw).await?, fresh, "from v{latest}");
        let ban = database
            .action(FIXTURE_ACTION)
            .await?
            .expect("the ban is kept");
        assert_eq!(ban.moderator_id, UserId::new(333), "from v{latest}");
        assert_eq!(ban.deletions, [deletion(5, 6)]);
        database.close().await;
    }
    Ok(())
}

/// Adds the rows Liquibase writes after running the changelog for `version`.
async fn record_changelog(connection: &mut PgConnection, version: i64) -> Result<()> {
    let filename = match version {
        1 => "db/changelog/changelog-initial.sql".to_owned(),
        _ => format!("db/changelog/changelog-v{version}.sql"),
    };
    let rows: &[(&str, &str)] = match version {
        1 => &[("1", "modcord"), ("2", "modcord"), ("3", "modcord")],
        3 => &[("5", "modcord"), ("6", "modcord")],
        4..=16 => &[("raw", "includeAll")],
        _ => &[("one", "modcord")],
    };
    for (id, author) in rows {
        sqlx::query("INSERT INTO databasechangelog VALUES ($1, $2, $3)")
            .bind(id)
            .bind(author)
            .bind(&filename)
            .execute(&mut *connection)
            .await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn an_empty_sqlx_table_does_not_block_the_takeover() -> Result<()> {
    let server = Server::with_sql(LIQUIBASE_V21).await?;
    let mut raw = server.raw().await?;
    raw.ensure_migrations_table("_sqlx_migrations").await?;

    let database = server.database().await?;
    assert_eq!(migrations(&mut raw).await?.len(), VERSIONS.len());
    assert!(database.action(FIXTURE_ACTION).await?.is_some());
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn two_instances_can_take_over_at_the_same_time() -> Result<()> {
    let server = Server::with_sql(LIQUIBASE_V21).await?;
    let (first, second) = tokio::join!(server.database(), server.database());
    first?;
    second?;
    assert_eq!(
        migrations(&mut server.raw().await?).await?.len(),
        VERSIONS.len()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn refuses_histories_it_does_not_understand_and_changes_nothing() -> Result<()> {
    let server = Server::start().await?;
    for (name, damage, expected) in [
        (
            "partly applied initial changelog",
            "DELETE FROM databasechangelog WHERE id = '3'",
            "incomplete",
        ),
        (
            "missing changelog in the middle",
            "DELETE FROM databasechangelog WHERE filename LIKE '%changelog-v7.sql'",
            "gap",
        ),
        (
            "changelog from a newer version",
            "UPDATE databasechangelog SET filename = 'db/changelog/changelog-v24.sql' \
             WHERE filename LIKE '%changelog-v21.sql'",
            "unknown",
        ),
        (
            "empty history over existing tables",
            "DELETE FROM databasechangelog",
            "no migration history",
        ),
        (
            "tables without any history table",
            "DROP TABLE databasechangelog, databasechangeloglock",
            "no migration history",
        ),
        (
            "history without the tables",
            "DO $$ DECLARE name text; BEGIN \
                 FOR name IN SELECT tablename FROM pg_tables WHERE schemaname = 'public' \
                     AND tablename NOT LIKE 'databasechangelog%' \
                 LOOP EXECUTE format('DROP TABLE IF EXISTS %I CASCADE', name); END LOOP; \
             END $$",
            "tables are missing",
        ),
    ] {
        let mut raw = server.raw().await?;
        empty_schema(&mut raw).await?;
        sqlx::raw_sql(LIQUIBASE_V21).execute(&mut raw).await?;
        // The dump empties the search path of the session that loads it.
        let mut raw = server.raw().await?;
        sqlx::raw_sql(damage).execute(&mut raw).await?;
        let before = columns(&mut raw).await?;
        let bookkeeping = if exists(&mut raw, "databasechangelog").await? {
            Some(liquibase_bookkeeping(&mut raw).await?)
        } else {
            None
        };

        let Err(error) = server.database().await else {
            panic!("{name}: the takeover should have been refused");
        };
        let error = format!("{error:#}");
        assert!(error.contains(expected), "{name}: {error}");
        assert!(error.contains("nothing in it has been changed"), "{error}");

        assert!(!exists(&mut raw, "_sqlx_migrations").await?, "{name}");
        assert_eq!(columns(&mut raw).await?, before, "{name}");
        if let Some(bookkeeping) = bookkeeping {
            assert_eq!(
                liquibase_bookkeeping(&mut raw).await?,
                bookkeeping,
                "{name}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn tolerates_migrations_from_a_newer_release_but_not_edited_ones() -> Result<()> {
    let server = Server::start().await?;
    server.database().await?.close().await;
    let mut raw = server.raw().await?;

    sqlx::raw_sql(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (99, 'from a newer release', TRUE, '\\x00', 1)",
    )
    .execute(&mut raw)
    .await?;
    server.database().await?.close().await;

    sqlx::raw_sql("UPDATE _sqlx_migrations SET checksum = '\\x00' WHERE version = 1")
        .execute(&mut raw)
        .await?;
    let Err(error) = server.database().await else {
        panic!("an edited migration should be refused");
    };
    assert!(format!("{error:#}").contains("modified"), "{error:#}");
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_failed_connection_names_the_database_but_not_the_password() -> Result<()> {
    let server = Server::start().await?;
    let Err(error) = Database::connect(&server.config, "not-the-password").await else {
        panic!("the password is wrong");
    };
    let error = format!("{error:#}");
    let target = server.config.url.trim_start_matches("postgresql://");
    assert!(
        error.contains(&format!("could not connect to the database at {target}")),
        "{error}"
    );
    assert!(!error.contains("not-the-password"), "{error}");
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn preferences_round_trip_and_default_rows_match_the_model() -> Result<()> {
    let server = Server::start().await?;
    let database = server.database().await?;
    // Ids use all 64 bits, while the columns are signed.
    let guild = GuildId::new(u64::MAX - 1);

    database
        .add_exemption(guild, Exempt::User(UserId::new(1)))
        .await?;
    // The row created on demand must agree with what the code calls the defaults.
    assert_eq!(
        database.preferences(guild).await?,
        Some(GuildPreferences::new(guild))
    );

    let changed = GuildPreferences {
        guild_id: guild,
        ai_enabled: false,
        rules_channel_id: Some(ChannelId::new(u64::MAX - 2)),
        audit_log_channel_id: Some(ChannelId::new(7)),
        auto_warn: false,
        auto_delete: true,
        auto_timeout: false,
        auto_kick: true,
        auto_ban: false,
        remove_on_delete: true,
        appeals_enabled: false,
    };
    database.save_preferences(&changed).await?;
    assert_eq!(database.preferences(guild).await?, Some(changed));

    database
        .save_preferences(&GuildPreferences::new(guild))
        .await?;
    assert_eq!(
        database.preferences(guild).await?,
        Some(GuildPreferences::new(guild))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn rules_and_guidelines_are_replaced_per_server_and_channel() -> Result<()> {
    let server = Server::start().await?;
    let database = server.database().await?;
    let (guild, channel) = (GuildId::new(1), ChannelId::new(2));
    set_up(&database, &[1]).await?;

    assert_eq!(database.guild_rules(guild).await?, None);
    assert_eq!(database.channel_guidelines(guild, channel).await?, None);

    let mut rules = GuildRules {
        guild_id: guild,
        rules_channel_id: Some(ChannelId::new(3)),
        rules_text: Some("Be kind.".into()),
    };
    database.save_guild_rules(&rules).await?;
    assert_eq!(database.guild_rules(guild).await?.as_ref(), Some(&rules));
    rules.rules_channel_id = None;
    rules.rules_text = None;
    database.save_guild_rules(&rules).await?;
    assert_eq!(database.guild_rules(guild).await?, Some(rules));

    let mut guidelines = ChannelGuidelines {
        guild_id: guild,
        channel_id: channel,
        text: Some("Art only; 'quotes' and \u{1f3a8} survive".into()),
    };
    database.save_channel_guidelines(&guidelines).await?;
    assert_eq!(
        database.channel_guidelines(guild, channel).await?.as_ref(),
        Some(&guidelines)
    );
    assert_eq!(
        database
            .channel_guidelines(guild, ChannelId::new(4))
            .await?,
        None
    );
    guidelines.text = None;
    database.save_channel_guidelines(&guidelines).await?;
    assert_eq!(
        database.channel_guidelines(guild, channel).await?,
        Some(guidelines)
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn exemptions_are_kept_per_server_without_duplicates() -> Result<()> {
    let server = Server::start().await?;
    let database = server.database().await?;
    let (guild, other) = (GuildId::new(1), GuildId::new(2));
    let targets = [
        Exempt::User(UserId::new(10)),
        Exempt::Role(RoleId::new(10)),
        Exempt::Channel(ChannelId::new(10)),
    ];

    for target in targets.into_iter().chain(targets) {
        database.add_exemption(guild, target).await?;
    }
    database
        .add_exemption(guild, Exempt::User(UserId::new(11)))
        .await?;
    database
        .add_exemption(other, Exempt::User(UserId::new(12)))
        .await?;
    assert_eq!(
        database.exemptions(guild).await?,
        Exemptions {
            users: vec![UserId::new(10), UserId::new(11)],
            roles: vec![RoleId::new(10)],
            channels: vec![ChannelId::new(10)],
        }
    );

    // The same number as a role or channel must not be removed along with the user.
    database.remove_exemption(guild, targets[0]).await?;
    database.remove_exemption(guild, targets[0]).await?;
    database.remove_exemption(other, targets[1]).await?;
    let left = database.exemptions(guild).await?;
    assert_eq!(left.users, [UserId::new(11)]);
    assert_eq!(left.roles, [RoleId::new(10)]);
    assert_eq!(left.channels, [ChannelId::new(10)]);
    assert_eq!(database.exemptions(other).await?.users, [UserId::new(12)]);
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn actions_are_recorded_with_their_deletions_and_filtered() -> Result<()> {
    let server = Server::start().await?;
    let database = server.database().await?;
    let (guild, member) = (GuildId::new(1), UserId::new(2));
    set_up(&database, &[1, 8]).await?;

    let mut old_warn = action(1, 2, ActionType::Warn);
    old_warn.created_at = days_ago(40);
    let mut timeout = action(1, 2, ActionType::Timeout);
    timeout.created_at = days_ago(2);
    timeout.timeout_secs = 600;
    timeout.deletions = vec![deletion(5, 100), deletion(6, 101)];
    let mut nothing = action(1, 2, ActionType::Null);
    nothing.created_at = days_ago(1);
    let mut reversed = action(1, 2, ActionType::Kick);
    reversed.created_at = hours_ago(3);
    let mut neighbour = action(1, 3, ActionType::Ban);
    neighbour.created_at = hours_ago(2);
    neighbour.ban_secs = Action::PERMANENT_BAN;
    let mut elsewhere = action(8, 2, ActionType::Delete);
    elsewhere.created_at = hours_ago(1);
    // A model may name the same message twice.
    elsewhere.deletions = vec![deletion(7, 200), deletion(7, 200)];
    record(
        &database,
        &[
            &old_warn, &timeout, &nothing, &reversed, &neighbour, &elsewhere,
        ],
    )
    .await?;
    database.record_reversal(reversed.id, "mistake").await?;
    database
        .record_reversal(reversed.id, "still a mistake")
        .await?;

    assert_eq!(database.action(timeout.id).await?, Some(timeout.clone()));
    assert_eq!(
        database.action(neighbour.id).await?,
        Some(neighbour.clone())
    );
    assert_eq!(database.action(Uuid::new_v4()).await?, None);
    assert_eq!(
        database.action(elsewhere.id).await?.map(|a| a.deletions),
        Some(vec![deletion(7, 200)])
    );

    assert_eq!(
        ids(&database.actions_for_member(guild, member).await?),
        [reversed.id, nothing.id, timeout.id, old_warn.id]
    );
    assert_eq!(
        ids(&database.actions_for_user(member).await?),
        [
            elsewhere.id,
            reversed.id,
            nothing.id,
            timeout.id,
            old_warn.id
        ]
    );
    let recent = database.recent_actions(guild, 10).await?;
    assert_eq!(ids(&recent), [neighbour.id, timeout.id, old_warn.id]);
    assert_eq!(recent[1].deletions, timeout.deletions);
    assert_eq!(
        ids(&database.recent_actions(guild, 1).await?),
        [neighbour.id]
    );
    assert_eq!(
        ids(&database
            .recent_actions_for_member(guild, member, days_ago(30))
            .await?),
        [timeout.id]
    );
    assert_eq!(
        ids(&database
            .recent_actions_for_member(guild, member, old_warn.created_at)
            .await?),
        [timeout.id, old_warn.id]
    );

    // A failed write leaves no half-recorded action behind.
    let mut duplicate = old_warn.clone();
    duplicate.deletions = vec![deletion(5, 999)];
    let error = database.record_action(&duplicate).await.unwrap_err();
    assert!(!error.is::<Gone>(), "{error:#}");
    assert_eq!(database.action(old_warn.id).await?, Some(old_warn));
    assert!(
        database
            .record_reversal(Uuid::new_v4(), "no such action")
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn expired_bans_leave_alone_users_who_are_still_banned() -> Result<()> {
    let server = Server::start().await?;
    let database = server.database().await?;
    set_up(&database, &[1, 2]).await?;
    let ban = |user: u64, age_hours: i64, seconds: i64| {
        let mut ban = action(1, user, ActionType::Ban);
        ban.created_at = hours_ago(age_hours);
        ban.ban_secs = seconds;
        ban
    };
    const HOUR: i64 = 3600;

    let due = ban(10, 5, HOUR);
    let permanent = ban(11, 5, Action::PERMANENT_BAN);
    let unlimited = ban(12, 5, 0);
    let running = ban(13, 5, 24 * HOUR);
    let absurd = ban(14, 5, i64::MAX);
    let lifted = ban(15, 5, HOUR);
    // Banned again, temporarily or permanently: the old ban must not lift the new one.
    let superseded = ban(16, 10, HOUR);
    let superseding = ban(16, 1, 24 * HOUR);
    let outranked = ban(17, 10, HOUR);
    let outranking = ban(17, 1, Action::PERMANENT_BAN);
    // A later ban that was rolled back or has itself run out protects nothing.
    let retried = ban(18, 10, HOUR);
    let retracted = ban(18, 1, Action::PERMANENT_BAN);
    let first = ban(19, 9, HOUR);
    let second = ban(19, 8, HOUR);
    // Another server's ban is irrelevant.
    let local = ban(20, 7, HOUR);
    let mut foreign = ban(20, 1, Action::PERMANENT_BAN);
    foreign.guild_id = GuildId::new(2);
    let mut kick = ban(21, 5, HOUR);
    kick.kind = ActionType::Kick;

    record(
        &database,
        &[
            &due,
            &permanent,
            &unlimited,
            &running,
            &absurd,
            &lifted,
            &superseded,
            &superseding,
            &outranked,
            &outranking,
            &retried,
            &retracted,
            &first,
            &second,
            &local,
            &foreign,
            &kick,
        ],
    )
    .await?;
    database.record_reversal(lifted.id, "expired").await?;
    database
        .record_reversal(retracted.id, "rolled back")
        .await?;

    assert_eq!(
        ids(&database.expired_bans().await?),
        [retried.id, first.id, second.id, local.id, due.id]
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn appeals_are_listed_until_closed_or_reversed() -> Result<()> {
    let server = Server::start().await?;
    let database = server.database().await?;
    let (guild, other) = (GuildId::new(1), GuildId::new(2));
    let (alice, bob) = (UserId::new(10), UserId::new(11));
    set_up(&database, &[1, 2]).await?;

    let mut first = action(1, 10, ActionType::Timeout);
    first.deletions = vec![deletion(3, 4)];
    let second = action(1, 11, ActionType::Kick);
    let undone = action(1, 10, ActionType::Ban);
    let elsewhere = action(2, 10, ActionType::Ban);
    record(&database, &[&first, &second, &undone, &elsewhere]).await?;

    let by_alice = stored(
        database
            .create_appeal(guild, alice, first.id, "it was a joke")
            .await?,
    );
    let by_bob = stored(
        database
            .create_appeal(guild, bob, second.id, "sorry")
            .await?,
    );
    let moot = stored(
        database
            .create_appeal(guild, alice, undone.id, "please")
            .await?,
    );
    let abroad = stored(
        database
            .create_appeal(other, alice, elsewhere.id, "hm")
            .await?,
    );
    // Reversing the action closes the appeal about it, so it is no longer listed.
    database.record_reversal(undone.id, "rolled back").await?;

    let open = database.open_appeals(guild).await?;
    assert_eq!(
        open.iter().map(|a| a.id).collect::<Vec<_>>(),
        [by_alice, by_bob]
    );
    assert_eq!(open[0].user_id, alice);
    assert_eq!(open[0].guild_id, guild);
    assert_eq!(open[0].reason, "it was a joke");
    assert_eq!(open[0].action, first);
    let bobs = database.open_appeals_for_member(guild, bob).await?;
    assert_eq!(bobs.iter().map(|a| a.id).collect::<Vec<_>>(), [by_bob]);

    assert_eq!(
        database.appealed_action_ids(alice, Some(guild)).await?,
        [first.id].into()
    );
    assert_eq!(
        database.appealed_action_ids(alice, None).await?,
        [first.id, elsewhere.id].into()
    );

    // Appeals are only visible to, and closable by, their own server.
    assert_eq!(database.appeal(guild, abroad).await?, None);
    assert!(!database.close_appeal(guild, abroad, "no").await?);
    assert!(database.close_appeal(guild, by_alice, "denied").await?);
    assert!(
        !database
            .close_appeal(guild, by_alice, "denied again")
            .await?
    );
    assert!(!database.close_appeal(guild, Uuid::new_v4(), "?").await?);

    assert_eq!(database.open_appeals(guild).await?.len(), 1);
    // A closed or moot appeal can still be looked up.
    assert!(database.appeal(guild, by_alice).await?.is_some());
    assert!(database.appeal(guild, moot).await?.is_some());
    assert!(
        database
            .appealed_action_ids(alice, Some(guild))
            .await?
            .is_empty()
    );
    Ok(())
}

/// Returns the id of an appeal that was stored.
fn stored(appeal: Option<Uuid>) -> Uuid {
    appeal.expect("the appeal was stored")
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_reversed_action_takes_no_new_appeals_and_closes_the_open_ones() -> Result<()> {
    let server = Server::start().await?;
    let database = server.database().await?;
    let (guild, alice) = (GuildId::new(1), UserId::new(10));
    set_up(&database, &[1]).await?;
    let ban = action(1, 10, ActionType::Ban);
    record(&database, &[&ban]).await?;
    let open = stored(
        database
            .create_appeal(guild, alice, ban.id, "first")
            .await?,
    );

    database.record_reversal(ban.id, "rolled back").await?;

    assert!(database.action_reversed(ban.id).await?);
    assert!(database.open_appeals(guild).await?.is_empty());
    assert_eq!(
        database
            .create_appeal(guild, alice, ban.id, "again")
            .await?,
        None
    );
    // Nothing was stored for the refused appeal.
    assert!(database.appeal(guild, open).await?.is_some());
    // The appeal was closed by the reversal, so there is nothing left for an admin to close.
    assert!(!database.close_appeal(guild, open, "late").await?);
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_closed_appeal_can_be_opened_again_once() -> Result<()> {
    let server = Server::start().await?;
    let database = server.database().await?;
    let (guild, alice) = (GuildId::new(1), UserId::new(10));
    set_up(&database, &[1]).await?;
    let ban = action(1, 10, ActionType::Kick);
    record(&database, &[&ban]).await?;
    let appeal = stored(
        database
            .create_appeal(guild, alice, ban.id, "sorry")
            .await?,
    );

    assert!(database.close_appeal(guild, appeal, "accepted").await?);
    assert!(!database.reopen_appeal(guild, Uuid::new_v4()).await?);
    assert!(database.reopen_appeal(guild, appeal).await?);
    assert!(!database.reopen_appeal(guild, appeal).await?);
    assert_eq!(database.open_appeals(guild).await?.len(), 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn retention_purges_only_what_is_old_and_finished() -> Result<()> {
    let server = Server::start().await?;
    let database = server.database().await?;
    let (guild, user) = (GuildId::new(1), UserId::new(2));
    set_up(&database, &[1]).await?;
    let aged = |kind: ActionType, age_days: i64, ban_secs: i64| {
        let mut aged = action(1, 2, kind);
        aged.created_at = days_ago(age_days);
        aged.ban_secs = ban_secs;
        aged
    };
    const DAY: i64 = 86_400;

    let mut old_warn = aged(ActionType::Warn, 400, 0);
    old_warn.deletions = vec![deletion(3, 4)];
    let old_permanent = aged(ActionType::Ban, 400, Action::PERMANENT_BAN);
    let old_served = aged(ActionType::Ban, 400, DAY);
    let old_running = aged(ActionType::Ban, 400, 500 * DAY);
    let old_absurd = aged(ActionType::Ban, 400, i64::MAX);
    let old_appealed = aged(ActionType::Kick, 400, 0);
    let old_settled = aged(ActionType::Kick, 400, 0);
    let young = aged(ActionType::Warn, 300, 0);
    record(
        &database,
        &[
            &old_warn,
            &old_permanent,
            &old_served,
            &old_running,
            &old_absurd,
            &old_appealed,
            &old_settled,
            &young,
        ],
    )
    .await?;
    database.record_reversal(old_warn.id, "undone").await?;
    database
        .create_appeal(guild, user, old_appealed.id, "pending")
        .await?;
    let settled = stored(
        database
            .create_appeal(guild, user, old_settled.id, "resolved")
            .await?,
    );
    database.close_appeal(guild, settled, "done").await?;

    assert!(database.purge_old_actions(0).await.is_err());
    assert_eq!(database.purge_old_actions(365).await?, 4);
    assert_eq!(database.purge_old_actions(365).await?, 0);

    let mut kept = ids(&database.actions_for_member(guild, user).await?);
    kept.sort();
    let mut expected = vec![old_running.id, old_absurd.id, old_appealed.id, young.id];
    expected.sort();
    assert_eq!(kept, expected);

    let mut raw = server.raw().await?;
    assert_eq!(
        count(&mut raw, "guild_moderation_action_deletions").await?,
        0
    );
    assert_eq!(
        count(&mut raw, "guild_moderation_action_reversals").await?,
        0
    );
    assert_eq!(count(&mut raw, "moderation_appeals").await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn old_resolved_appeals_lose_their_text_only() -> Result<()> {
    let server = Server::start().await?;
    let database = server.database().await?;
    let (guild, user) = (GuildId::new(1), UserId::new(2));
    set_up(&database, &[1]).await?;

    let mut appeals = Vec::new();
    for _ in 0..3 {
        let kick = action(1, 2, ActionType::Kick);
        record(&database, &[&kick]).await?;
        appeals.push(stored(
            database
                .create_appeal(guild, user, kick.id, "my story")
                .await?,
        ));
    }
    let [long_resolved, just_resolved, open] = appeals[..] else {
        panic!("three appeals were created");
    };
    database
        .close_appeal(guild, long_resolved, "moderator note")
        .await?;
    database
        .close_appeal(guild, just_resolved, "moderator note")
        .await?;
    let mut raw = server.raw().await?;
    sqlx::query(
        "UPDATE moderation_appeals SET resolved_at = now() - INTERVAL '100 days', \
                                       submitted_at = now() - INTERVAL '200 days' \
         WHERE appeal_id = $1",
    )
    .bind(long_resolved)
    .execute(&mut raw)
    .await?;
    sqlx::query("UPDATE moderation_appeals SET submitted_at = now() - INTERVAL '200 days' WHERE appeal_id = $1")
        .bind(open)
        .execute(&mut raw)
        .await?;

    assert!(database.redact_old_appeals(0).await.is_err());
    assert_eq!(database.redact_old_appeals(90).await?, 1);
    assert_eq!(database.redact_old_appeals(90).await?, 0);

    for (appeal, reason, note) in [
        (long_resolved, "", None),
        (just_resolved, "my story", Some("moderator note")),
        (open, "my story", None),
    ] {
        let stored: (String, Option<String>) = sqlx::query_as(
            "SELECT reason, resolution_note FROM moderation_appeals WHERE appeal_id = $1",
        )
        .bind(appeal)
        .fetch_one(&mut raw)
        .await?;
        assert_eq!(stored, (reason.to_owned(), note.map(str::to_owned)));
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn purging_a_server_removes_everything_of_it_and_nothing_else() -> Result<()> {
    let server = Server::start().await?;
    let database = server.database().await?;
    set_up(&database, &[1, 2]).await?;

    for guild in [GuildId::new(1), GuildId::new(2)] {
        let mut kick = action(guild.get(), 3, ActionType::Kick);
        kick.deletions = vec![deletion(4, 5)];
        record(&database, &[&kick]).await?;
        // The appeal comes first: a reversed action takes no new appeals.
        database
            .create_appeal(guild, kick.user_id, kick.id, "why")
            .await?;
        database.record_reversal(kick.id, "undone").await?;
        database
            .add_exemption(guild, Exempt::Role(RoleId::new(6)))
            .await?;
        database
            .save_guild_rules(&GuildRules {
                guild_id: guild,
                rules_channel_id: None,
                rules_text: Some("rules".into()),
            })
            .await?;
        database
            .save_channel_guidelines(&ChannelGuidelines {
                guild_id: guild,
                channel_id: ChannelId::new(7),
                text: None,
            })
            .await?;
    }

    database.purge_guild(GuildId::new(1)).await?;
    database.purge_guild(GuildId::new(99)).await?;

    let mut raw = server.raw().await?;
    for table in [
        "guild_preferences",
        "guild_rules",
        "guild_channel_guidelines",
        "guild_moderation_actions",
        "guild_moderation_action_deletions",
        "guild_moderation_action_reversals",
        "moderation_appeals",
        "guild_moderation_exemptions",
    ] {
        assert_eq!(count(&mut raw, table).await?, 1, "{table}");
    }
    assert!(database.preferences(GuildId::new(2)).await?.is_some());
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn special_users_and_health() -> Result<()> {
    let server = Server::start().await?;
    let database = server.database().await?;
    let user = UserId::new(5);

    assert!(!database.is_special_user(user).await?);
    database.add_special_user(user, "owner").await?;
    database.add_special_user(user, "renamed").await?;
    assert!(database.is_special_user(user).await?);
    database.remove_special_user(user).await?;
    assert!(!database.is_special_user(user).await?);

    database.ping().await?;
    let stats = database.pool_stats();
    assert_eq!(stats.max, 10);
    assert_eq!(stats.waiting, 0);
    assert_eq!(stats.total, stats.active + stats.idle);

    database.close().await;
    assert!(database.ping().await.is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn writes_for_a_removed_server_are_refused_and_recreate_nothing() -> Result<()> {
    let server = Server::start().await?;
    let database = server.database().await?;
    let guild = GuildId::new(1);
    set_up(&database, &[1]).await?;
    let kick = action(1, 2, ActionType::Kick);
    record(&database, &[&kick]).await?;

    database.purge_guild(guild).await?;

    // What a model reply or a form that arrives afterwards would try to store.
    let mut late = action(1, 2, ActionType::Delete);
    late.deletions = vec![deletion(3, 4)];
    let rules = GuildRules {
        guild_id: guild,
        rules_channel_id: None,
        rules_text: Some("rules".into()),
    };
    let guidelines = ChannelGuidelines {
        guild_id: guild,
        channel_id: ChannelId::new(5),
        text: None,
    };
    for error in [
        database.record_action(&late).await.unwrap_err(),
        database.save_guild_rules(&rules).await.unwrap_err(),
        database
            .save_channel_guidelines(&guidelines)
            .await
            .unwrap_err(),
        database
            .create_appeal(guild, kick.user_id, kick.id, "why")
            .await
            .unwrap_err(),
        database
            .record_reversal(kick.id, "undone")
            .await
            .unwrap_err(),
    ] {
        assert!(error.is::<Gone>(), "{error:#}");
    }

    let mut raw = server.raw().await?;
    for table in [
        "guild_preferences",
        "guild_rules",
        "guild_channel_guidelines",
        "guild_moderation_actions",
        "guild_moderation_action_deletions",
        "guild_moderation_action_reversals",
        "moderation_appeals",
    ] {
        assert_eq!(count(&mut raw, table).await?, 0, "{table}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn rows_with_a_zero_id_are_left_out_of_reads() -> Result<()> {
    let server = Server::start().await?;
    let database = server.database().await?;
    let (guild, user) = (GuildId::new(1), UserId::new(2));
    set_up(&database, &[1]).await?;
    let mut due = action(1, 2, ActionType::Ban);
    due.created_at = hours_ago(1);
    due.ban_secs = 60;
    due.deletions = vec![deletion(3, 4)];
    record(&database, &[&due]).await?;
    let appeal = stored(database.create_appeal(guild, user, due.id, "why").await?);

    let mut raw = server.raw().await?;
    sqlx::raw_sql(
        "INSERT INTO guild_preferences (guild_id) VALUES (0); \
         INSERT INTO guild_moderation_actions \
             (action_id, guild_id, user_id, moderator_id, action, ban_duration, created_at) \
         SELECT gen_random_uuid(), g, u, m, 'BAN', 60, now() - INTERVAL '2 hours' \
         FROM (VALUES (0, 2, 900), (1, 0, 900), (1, 2, 0)) AS zero(g, u, m); \
         INSERT INTO guild_moderation_action_deletions \
         SELECT action_id, 3, 0 FROM guild_moderation_actions; \
         INSERT INTO moderation_appeals (appeal_id, guild_id, user_id, action_id, reason) \
         SELECT gen_random_uuid(), 1, 0, action_id, 'x' FROM guild_moderation_actions",
    )
    .execute(&mut raw)
    .await?;

    assert_eq!(database.expired_bans().await?, std::slice::from_ref(&due));
    assert_eq!(
        ids(&database.actions_for_member(guild, user).await?),
        [due.id]
    );
    assert_eq!(ids(&database.recent_actions(guild, 10).await?), [due.id]);
    let open = database.open_appeals(guild).await?;
    assert_eq!(open.iter().map(|a| a.id).collect::<Vec<_>>(), [appeal]);
    assert_eq!(open[0].action, due);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker"]
async fn closing_does_not_wait_for_ever_for_a_connection_in_use() -> Result<()> {
    let server = Server::start().await?;
    let database = Arc::new(server.database().await?);

    let mut blocker = server.raw().await?;
    let mut lock = blocker.begin().await?;
    sqlx::raw_sql("LOCK TABLE guild_rules IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await?;
    let stuck = tokio::spawn({
        let database = Arc::clone(&database);
        async move { database.guild_rules(GuildId::new(1)).await }
    });
    wait_for(|| database.pool_stats().active == 1).await;

    tokio::time::timeout(Duration::from_secs(15), database.close()).await?;
    assert!(!stuck.is_finished());

    lock.rollback().await?;
    stuck.await??;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker"]
async fn pool_statistics_count_callers_waiting_for_a_connection() -> Result<()> {
    let server = Server::start().await?;
    let database = Arc::new(server.database().await?);

    let mut blocker = server.raw().await?;
    let mut lock = blocker.begin().await?;
    sqlx::raw_sql("LOCK TABLE guild_rules IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await?;

    let mut callers = tokio::task::JoinSet::new();
    for _ in 0..10 {
        let database = Arc::clone(&database);
        callers.spawn(async move { database.guild_rules(GuildId::new(1)).await });
    }
    wait_for(|| database.pool_stats().active == 10).await;
    for _ in 0..2 {
        let database = Arc::clone(&database);
        callers.spawn(async move { database.guild_rules(GuildId::new(1)).await });
    }
    wait_for(|| database.pool_stats().waiting == 2).await;

    lock.rollback().await?;
    while let Some(result) = callers.join_next().await {
        result??;
    }
    assert_eq!(database.pool_stats().waiting, 0);
    Ok(())
}

async fn wait_for(condition: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("condition was not reached in time");
}

/// A setup runs while `/preferences` may change the same row. The setup must write its two channels and
/// nothing else, and only fill in channels that are still unset.
#[tokio::test]
#[ignore = "needs Docker"]
async fn a_setup_stores_its_channels_without_reverting_other_settings() -> Result<()> {
    let server = Server::start().await?;
    let database = server.database().await?;
    let guild = GuildId::new(21);
    set_up(&database, &[21]).await?;

    let changed = GuildPreferences {
        ai_enabled: false,
        appeals_enabled: false,
        ..GuildPreferences::new(guild)
    };
    database.save_preferences(&changed).await?;

    database
        .save_setup_channels(guild, Some(ChannelId::new(3)), Some(ChannelId::new(4)))
        .await?;
    let stored = database.preferences(guild).await?.unwrap();
    assert_eq!(stored.rules_channel_id, Some(ChannelId::new(3)));
    assert_eq!(stored.audit_log_channel_id, Some(ChannelId::new(4)));
    assert!(!stored.ai_enabled);
    assert!(!stored.appeals_enabled);

    database
        .save_setup_channels(guild, Some(ChannelId::new(9)), Some(ChannelId::new(10)))
        .await?;
    let stored = database.preferences(guild).await?.unwrap();
    assert_eq!(stored.rules_channel_id, Some(ChannelId::new(3)));
    assert_eq!(stored.audit_log_channel_id, Some(ChannelId::new(4)));
    Ok(())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_server_guidelines_listing_covers_only_that_server() -> Result<()> {
    let server = Server::start().await?;
    let database = server.database().await?;
    set_up(&database, &[1, 2]).await?;
    for (guild, channel, text) in [(1, 5, Some("art")), (1, 6, None), (2, 7, Some("other"))] {
        database
            .save_channel_guidelines(&ChannelGuidelines {
                guild_id: GuildId::new(guild),
                channel_id: ChannelId::new(channel),
                text: text.map(str::to_owned),
            })
            .await?;
    }

    let mut listed = database.guild_channel_guidelines(GuildId::new(1)).await?;
    listed.sort_by_key(|guidelines| guidelines.channel_id);
    assert_eq!(
        listed,
        [
            ChannelGuidelines {
                guild_id: GuildId::new(1),
                channel_id: ChannelId::new(5),
                text: Some("art".into()),
            },
            ChannelGuidelines {
                guild_id: GuildId::new(1),
                channel_id: ChannelId::new(6),
                text: None,
            },
        ]
    );
    assert!(
        database
            .guild_channel_guidelines(GuildId::new(3))
            .await?
            .is_empty()
    );
    Ok(())
}
