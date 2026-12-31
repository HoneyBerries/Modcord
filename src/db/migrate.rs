//! Schema migrations, including the one-off takeover of a database managed by Liquibase.
//!
//! The takeover records the migrations Liquibase already ran as applied in sqlx's table and leaves
//! Liquibase's own tables untouched, so the Java bot can still be rolled back to.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use sqlx::migrate::Migrator;
use sqlx::{Connection, PgConnection};

static MIGRATOR: Migrator = sqlx::migrate!();

/// Stops two instances that start together from both taking over the database.
const TAKEOVER_LOCK: i64 = 0x006d_6f64_636f_7264;

pub(super) async fn run(connection: &mut PgConnection) -> Result<()> {
    take_over_liquibase(connection)
        .await
        .context("cannot take over the database from Liquibase; nothing in it has been changed")?;
    // `run` would do the same, but its future is not `Send`.
    MIGRATOR
        .run_direct(None, connection, false)
        .await
        .context("failed to apply database migrations")
}

/// Everything happens in one transaction: an interrupted takeover leaves no trace and simply runs
/// again at the next start.
async fn take_over_liquibase(connection: &mut PgConnection) -> Result<()> {
    let mut transaction = connection.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TAKEOVER_LOCK)
        .execute(&mut *transaction)
        .await?;

    let (liquibase, sqlx_table): (bool, bool) = sqlx::query_as(
        "SELECT to_regclass('databasechangelog') IS NOT NULL, \
                to_regclass('_sqlx_migrations') IS NOT NULL",
    )
    .fetch_one(&mut *transaction)
    .await?;
    if !liquibase {
        return Ok(());
    }
    if sqlx_table {
        let tracked: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM _sqlx_migrations)")
            .fetch_one(&mut *transaction)
            .await?;
        if tracked {
            return Ok(());
        }
    }

    let changesets: Vec<(String, String, String)> =
        sqlx::query_as("SELECT id, author, filename FROM databasechangelog")
            .fetch_all(&mut *transaction)
            .await?;
    let known: Vec<i64> = MIGRATOR.iter().map(|migration| migration.version).collect();
    let applied = applied_versions(&changesets, &known)?;

    match applied.last() {
        Some(&latest) => {
            MIGRATOR
                .run_direct(Some(latest), &mut *transaction, true)
                .await?;
            tracing::info!(
                "Taking over the database from Liquibase: changelogs up to v{latest} are already applied"
            );
        }
        None => {
            let populated: bool =
                sqlx::query_scalar("SELECT to_regclass('guild_preferences') IS NOT NULL")
                    .fetch_one(&mut *transaction)
                    .await?;
            ensure!(
                !populated,
                "databasechangelog is empty but the tables exist"
            );
        }
    }
    transaction.commit().await?;
    Ok(())
}

/// Works out which migrations Liquibase has applied from its `(id, author, filename)` rows. Anything
/// that does not look exactly like a history produced by the Java bot is an error.
fn applied_versions(changesets: &[(String, String, String)], known: &[i64]) -> Result<Vec<i64>> {
    let mut files: BTreeMap<i64, Vec<(&str, &str)>> = BTreeMap::new();
    for (id, author, filename) in changesets {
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
        MIGRATOR.iter().map(|migration| migration.version).collect()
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
    fn unknown_files_are_refused() {
        for filename in [
            "db/changelog/changelog-v19.sql",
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
