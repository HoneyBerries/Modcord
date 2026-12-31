//! Turns the configured database URL, which may still be the Java bot's JDBC URL, into sqlx options.

use anyhow::{Context, Result, ensure};
use sqlx::postgres::PgConnectOptions;
use url::Url;

/// The query parameters sqlx understands.
const SUPPORTED: [&str; 18] = [
    "application_name",
    "dbname",
    "host",
    "hostaddr",
    "options",
    "password",
    "port",
    "ssl-ca",
    "ssl-cert",
    "ssl-key",
    "ssl-mode",
    "ssl-root-cert",
    "sslcert",
    "sslkey",
    "sslmode",
    "sslrootcert",
    "statement-cache-capacity",
    "user",
];

/// Connection options for `url`, with `username` and `password` taking precedence over anything in it.
pub fn connect_options(url: &str, username: &str, password: &str) -> Result<PgConnectOptions> {
    let (url, ignored) = translate(url)?;
    if !ignored.is_empty() {
        tracing::info!(
            "Ignoring database URL parameters meant for the Java driver: {}",
            ignored.join(", ")
        );
    }
    let options: PgConnectOptions = url.as_str().parse().context("invalid database URL")?;
    Ok(options.username(username).password(password))
}

pub(crate) fn validate_url(url: &str) -> Result<()> {
    translate(url).map(drop)
}

/// Returns the URL in the form sqlx reads and the names of the parameters that had to be dropped.
fn translate(configured: &str) -> Result<(Url, Vec<String>)> {
    let configured = configured.trim();
    let url = configured.strip_prefix("jdbc:").unwrap_or(configured);
    // The URL is deliberately left out of the errors: it can carry a password.
    ensure!(
        url.starts_with("postgresql://") || url.starts_with("postgres://"),
        "database URL must start with postgresql:// or jdbc:postgresql://"
    );
    let mut url = Url::parse(url).context("database URL is not a valid URL")?;

    let has_ssl_mode = url
        .query_pairs()
        .any(|(key, _)| key == "sslmode" || key == "ssl-mode");
    let mut kept = Vec::new();
    let mut ignored = Vec::new();
    for (key, value) in url.query_pairs() {
        let (key, value) = (key.into_owned(), value.into_owned());
        match key.as_str() {
            "ApplicationName" => kept.push(("application_name".to_owned(), value)),
            "currentSchema" => kept.push(("options[search_path]".to_owned(), value)),
            // The JDBC driver reads `ssl=true` as full verification; don't quietly weaken it.
            "ssl" if value != "false" && !has_ssl_mode => {
                kept.push(("sslmode".to_owned(), "verify-full".to_owned()));
            }
            name if SUPPORTED.contains(&name) || name.starts_with("options[") => {
                kept.push((key, value));
            }
            _ => ignored.push(key),
        }
    }

    url.set_query(None);
    if !kept.is_empty() {
        url.query_pairs_mut().extend_pairs(kept);
    }
    Ok((url, ignored))
}

#[cfg(test)]
mod tests {
    use sqlx::postgres::PgSslMode;

    use super::*;

    const SHIPPED: &str = "jdbc:postgresql://db.example.com:6543/postgres\
                           ?connectTimeout=5&socketTimeout=30&tcpKeepAlive=true";

    #[test]
    fn jdbc_url_from_the_java_config_is_accepted() {
        let (url, ignored) = translate(SHIPPED).unwrap();
        assert_eq!(url.as_str(), "postgresql://db.example.com:6543/postgres");
        assert_eq!(ignored, ["connectTimeout", "socketTimeout", "tcpKeepAlive"]);

        let options = connect_options(SHIPPED, "admin@server", "p@ss/word?#").unwrap();
        assert_eq!(options.get_host(), "db.example.com");
        assert_eq!(options.get_port(), 6543);
        assert_eq!(options.get_database(), Some("postgres"));
        assert_eq!(options.get_username(), "admin@server");
    }

    #[test]
    fn plain_urls_pass_through() {
        for configured in [
            "postgresql://localhost/modcord",
            "postgres://localhost/modcord",
            "  postgresql://localhost/modcord  ",
        ] {
            let (url, ignored) = translate(configured).unwrap();
            assert_eq!(url.path(), "/modcord");
            assert_eq!(url.query(), None);
            assert!(ignored.is_empty());
        }
    }

    #[test]
    fn jdbc_spellings_are_translated() {
        let (url, ignored) = translate(
            "jdbc:postgresql://h/d?ssl=true&ApplicationName=bot&currentSchema=mod&loggerLevel=OFF",
        )
        .unwrap();
        let pairs: Vec<_> = url.query_pairs().into_owned().collect();
        assert_eq!(
            pairs,
            [
                ("sslmode".into(), "verify-full".into()),
                ("application_name".into(), "bot".into()),
                ("options[search_path]".into(), "mod".into()),
            ]
        );
        assert_eq!(ignored, ["loggerLevel"]);
    }

    #[test]
    fn explicit_ssl_mode_beats_the_ssl_flag() {
        let options = connect_options("jdbc:postgresql://h/d?ssl=true&sslmode=require", "u", "p");
        assert!(matches!(
            options.unwrap().get_ssl_mode(),
            PgSslMode::Require
        ));
    }

    #[test]
    fn other_databases_and_junk_are_rejected_without_echoing_the_url() {
        for configured in [
            "",
            "localhost:5432/db",
            "jdbc:mysql://user:hunter2@h/d",
            "postgresql://user:hunter2@[bad/d",
        ] {
            let error = format!("{:#}", translate(configured).unwrap_err());
            assert!(!error.contains("hunter2"), "{error}");
        }
    }
}
