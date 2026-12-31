//! Schema migrations, including the one-off takeover of a database managed by Liquibase.
//!
//! The takeover records the changelogs Liquibase already ran as applied in sqlx's table, runs the
//! rest and leaves Liquibase's own tables untouched. The Java bot can be rolled back to afterwards
//! only if the database was already at v23, its last schema: Liquibase does not learn of the
//! migrations the takeover runs itself, and would try to run them again.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use sqlx::migrate::Migrator;
use sqlx::{Connection, PgConnection};

/// Stops two instances that start together from both taking over the database.
const TAKEOVER_LOCK: i64 = 0x006d_6f64_636f_7264;

/// A development version of the Java bot had this changelog, which was never released.
const ABANDONED_CHANGELOG: i64 = 19;

fn migrator() -> Migrator {
    let mut migrator = sqlx::migrate!();
    // An older release must still start after a newer one has migrated the database. The checksums
    // of the migrations it does have are still verified.
    migrator.set_ignore_missing(true);
    migrator
}

pub(super) async fn run(connection: &mut PgConnection) -> Result<()> {
    let migrator = migrator();
    take_over_liquibase(&migrator, connection)
        .await
        .context("cannot take over the existing database; nothing in it has been changed")?;
    // `run` would do the same, but its future is not `Send`.
    migrator
        .run_direct(None, connection, false)
        .await
        .context("failed to apply database migrations")
}

/// Does nothing for a new database or one sqlx already manages. Adopting a Liquibase database,
/// including running the migrations it lacks, happens in one transaction: if that is interrupted or
/// fails, the database stays exactly as the Java bot left it.
async fn take_over_liquibase(migrator: &Migrator, connection: &mut PgConnection) -> Result<()> {
    let mut transaction = connection.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TAKEOVER_LOCK)
        .execute(&mut *transaction)
        .await?;

    // The tables are looked for before the history: sqlx commits a migration together with its
    // history row, so another instance filling a new database cannot make one appear without it.
    let (has_tables, liquibase, sqlx_table): (bool, bool, bool) = sqlx::query_as(
        "SELECT to_regclass('guild_preferences') IS NOT NULL, \
                to_regclass('databasechangelog') IS NOT NULL, \
                to_regclass('_sqlx_migrations') IS NOT NULL",
    )
    .fetch_one(&mut *transaction)
    .await?;
    if sqlx_table {
        let tracked: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM _sqlx_migrations)")
            .fetch_one(&mut *transaction)
            .await?;
        if tracked {
            return Ok(());
        }
    }

    let applied = if liquibase {
        let changesets: Vec<(String, String, String)> =
            sqlx::query_as("SELECT id, author, filename FROM databasechangelog")
                .fetch_all(&mut *transaction)
                .await?;
        let known: Vec<i64> = migrator.iter().map(|migration| migration.version).collect();
        applied_versions(&changesets, &known)?
    } else {
        Vec::new()
    };
    // Running the migrations over tables of unknown age, or marking them applied when there is
    // nothing there, would both wreck the database.
    ensure!(
        has_tables != applied.is_empty(),
        if has_tables {
            "the bot's tables exist but no migration history describes them"
        } else {
            "the Liquibase history lists changelogs but the bot's tables are missing"
        }
    );
    let Some(&latest) = applied.last() else {
        return Ok(());
    };

    tracing::info!(
        "Taking over the database from Liquibase: changelogs up to v{latest} are already applied"
    );
    migrator
        .run_direct(Some(latest), &mut *transaction, true)
        .await?;
    migrator
        .run_direct(None, &mut *transaction, false)
        .await
        .context("failed to apply database migrations")?;
    transaction.commit().await?;
    Ok(())
}

/// Works out which migrations Liquibase has applied from its `(id, author, filename)` rows. Anything
/// that does not look exactly like a history produced by the Java bot is an error.
fn applied_versions(changesets: &[(String, String, String)], known: &[i64]) -> Result<Vec<i64>> {
    let mut files: BTreeMap<i64, Vec<(&str, &str)>> = BTreeMap::new();
    for (id, author, filename) in changesets {
        if changelog_version(filename) == Some(ABANDONED_CHANGELOG) {
            tracing::warn!("Ignoring {filename}, which was never part of a release");
            continue;
        }
        let version = changelog_version(filename)
            .filter(|version| known.contains(version))
            .with_context(|| format!("unknown Liquibase changelog {filename:?}"))?;
        files.entry(version).or_default().push((id, author));
    }

    for (version, rows) in &mut files {
        rows.sort_unstable();
        let complete = match *version {
            1 => rows.iter().map(|(id, _)| *id).eq(["1", "2", "3"]),
            3 => rows.iter().map(|(id, _)| *id).eq(["5", "6"]),
            // These files lack the Liquibase header, so each was run and recorded as a whole.
            4..=16 => rows[..] == [("raw", "includeAll")],
            _ => rows.len() == 1,
        };
        ensure!(
            complete,
            "the Liquibase history of changelog v{version} is incomplete or unexpected: {rows:?}"
        );
    }

    let applied: Vec<i64> = files.into_keys().collect();
    if let Some((missing, found)) = known.iter().zip(&applied).find(|(a, b)| a != b) {
        bail!("the Liquibase history has a gap: v{found} is recorded but v{missing} is not");
    }
    Ok(applied)
}

fn changelog_version(filename: &str) -> Option<i64> {
    if filename == "db/changelog/changelog-initial.sql" {
        return Some(1);
    }
    let number = filename
        .strip_prefix("db/changelog/changelog-v")?
        .strip_suffix(".sql")?;
    let version: i64 = number.parse().ok()?;
    // Rejects spellings Liquibase never records here, including a "v1" posing as the initial file.
    (version >= 2 && version.to_string() == number).then_some(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known() -> Vec<i64> {
        migrator()
            .iter()
            .map(|migration| migration.version)
            .collect()
    }

    /// The rows Liquibase writes when it applies every changelog up to `latest`.
    fn history(latest: i64) -> Vec<(String, String, String)> {
        let row = |id: &str, author: &str, filename: &str| {
            (id.to_owned(), author.to_owned(), filename.to_owned())
        };
        let mut rows = Vec::new();
        for version in known().into_iter().filter(|version| *version <= latest) {
            let file = match version {
                1 => "db/changelog/changelog-initial.sql".to_owned(),
                _ => format!("db/changelog/changelog-v{version}.sql"),
            };
            match version {
                1 => rows.extend(["1", "2", "3"].map(|id| row(id, "modcord", &file))),
                3 => rows.extend(["5", "6"].map(|id| row(id, "modcord", &file))),
                4..=16 => rows.push(row("raw", "includeAll", &file)),
                _ => rows.push(row(&version.to_string(), "modcord", &file)),
            }
        }
        rows
    }

    #[test]
    fn every_prefix_of_the_history_is_recognised() {
        for latest in known() {
            let applied = applied_versions(&history(latest), &known()).unwrap();
            assert_eq!(applied.last(), Some(&latest));
            assert!(known().starts_with(&applied));
        }
        assert_eq!(applied_versions(&[], &known()).unwrap(), [] as [i64; 0]);
    }

    #[test]
    fn row_order_does_not_matter() {
        let mut rows = history(23);
        rows.reverse();
        assert_eq!(applied_versions(&rows, &known()).unwrap(), known());
    }

    #[test]
    fn gaps_are_refused() {
        for missing in ["changelog-initial", "changelog-v2.", "changelog-v18."] {
            let mut rows = history(23);
            rows.retain(|row| !row.2.contains(missing));
            let error = applied_versions(&rows, &known()).unwrap_err();
            assert!(error.to_string().contains("gap"), "{missing}: {error}");
        }
    }

    #[test]
    fn partly_applied_files_are_refused() {
        for (latest, file) in [(1, "changelog-initial"), (3, "changelog-v3.")] {
            let mut rows = history(latest);
            let last = rows.iter().rposition(|row| row.2.contains(file)).unwrap();
            rows.remove(last);
            assert!(applied_versions(&rows, &known()).is_err(), "{file}");
        }

        let mut duplicated = history(5);
        duplicated.push(duplicated.last().unwrap().clone());
        assert!(applied_versions(&duplicated, &known()).is_err());

        let mut foreign = history(5);
        foreign.last_mut().unwrap().0 = "99".into();
        assert!(applied_versions(&foreign, &known()).is_err());
    }

    #[test]
    fn the_unreleased_changelog_is_ignored() {
        let mut rows = history(23);
        rows.push((
            "19".into(),
            "modcord".into(),
            "db/changelog/changelog-v19.sql".into(),
        ));
        assert_eq!(applied_versions(&rows, &known()).unwrap(), known());
    }

    #[test]
    fn unknown_files_are_refused() {
        for filename in [
            "db/changelog/changelog-v24.sql",
            "db/changelog/changelog-v1.sql",
            "db/changelog/changelog-v05.sql",
            "changelog-v2.sql",
        ] {
            let mut rows = history(23);
            rows.push(("x".into(), "modcord".into(), filename.into()));
            let error = applied_versions(&rows, &known()).unwrap_err();
            assert!(error.to_string().contains("unknown"), "{filename}: {error}");
        }
    }
}
