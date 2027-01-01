//! Turns the configured database URL, which may still be the Java bot's JDBC URL, into sqlx options.

use anyhow::{Context, Result, ensure};
use sqlx::postgres::PgConnectOptions;
use url::Url;

/// Connection options for `url`, with `username` and `password` taking precedence over anything in it.
pub fn connect_options(url: &str, username: &str, password: &str) -> Result<PgConnectOptions> {
    let options: PgConnectOptions = translate(url)?
        .as_str()
        .parse()
        .context("invalid database URL")?;
    Ok(options.username(username).password(password))
}

pub(crate) fn validate_url(url: &str) -> Result<()> {
    translate(url).map(drop)
}

/// Settings of the Java driver that the bot's own time limits replace.
const JDBC_ONLY: [&str; 3] = ["connectTimeout", "socketTimeout", "tcpKeepAlive"];

/// Returns the URL in the form sqlx reads. JDBC spellings that would otherwise change what the URL
/// means are rewritten, and those in [`JDBC_ONLY`] dropped: sqlx warns about parameters it does not
/// know, and these are in the configuration every existing server has.
fn translate(configured: &str) -> Result<Url> {
    let configured = configured.trim();
    let url = configured.strip_prefix("jdbc:").unwrap_or(configured);
    // The URL is deliberately left out of the errors: it can carry a password.
    ensure!(
        url.starts_with("postgresql://") || url.starts_with("postgres://"),
        "database URL must start with postgresql:// or jdbc:postgresql://"
    );
    let mut url = Url::parse(url).context("database URL is not a valid URL")?;

    let parameters: Vec<(String, String)> = url
        .query_pairs()
        .into_owned()
        .filter(|(key, _)| !JDBC_ONLY.contains(&key.as_str()))
        .collect();
    url.set_query(None);
    if parameters.is_empty() {
        return Ok(url);
    }
    let has_ssl_mode = parameters
        .iter()
        .any(|(key, _)| key == "sslmode" || key == "ssl-mode");
    url.query_pairs_mut()
        .extend_pairs(parameters.into_iter().map(|(key, value)| match &*key {
            "currentSchema" => ("options[search_path]".to_owned(), value),
            // The JDBC driver reads `ssl=true` as full verification; don't quietly weaken it.
            "ssl" if value != "false" && !has_ssl_mode => {
                ("sslmode".to_owned(), "verify-full".to_owned())
            }
            _ => (key, value),
        }));
    Ok(url)
}

#[cfg(test)]
mod tests {
    use sqlx::postgres::PgSslMode;

    use super::*;

    #[test]
    fn jdbc_url_from_the_java_config_is_accepted() {
        let options = connect_options(
            "jdbc:postgresql://db.example.com:6543/postgres\
             ?connectTimeout=5&socketTimeout=30&tcpKeepAlive=true",
            "admin@server",
            "p@ss/word?#",
        )
        .unwrap();
        assert_eq!(options.get_host(), "db.example.com");
        assert_eq!(options.get_port(), 6543);
        assert_eq!(options.get_database(), Some("postgres"));
        assert_eq!(options.get_username(), "admin@server");
    }

    #[test]
    fn parameters_only_the_java_driver_knows_are_dropped() {
        let url =
            translate("jdbc:postgresql://h/d?connectTimeout=5&socketTimeout=30&tcpKeepAlive=true")
                .unwrap();
        assert_eq!(url.as_str(), "postgresql://h/d");

        let url =
            translate("jdbc:postgresql://h/d?socketTimeout=30&sslmode=require&connectTimeout=5")
                .unwrap();
        assert_eq!(url.query(), Some("sslmode=require"));
    }

    #[test]
    fn plain_urls_pass_through() {
        for configured in [
            "postgresql://localhost/modcord",
            "postgres://localhost/modcord",
            "  postgresql://localhost/modcord  ",
        ] {
            let url = translate(configured).unwrap();
            assert_eq!(url.path(), "/modcord");
            assert_eq!(url.query(), None);
        }
    }

    #[test]
    fn jdbc_spellings_are_translated() {
        let url =
            translate("jdbc:postgresql://h/d?ssl=true&currentSchema=mod&loggerLevel=OFF").unwrap();
        let parameters: Vec<_> = url.query_pairs().into_owned().collect();
        assert_eq!(
            parameters,
            [
                ("sslmode".into(), "verify-full".into()),
                ("options[search_path]".into(), "mod".into()),
                ("loggerLevel".into(), "OFF".into()),
            ]
        );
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
