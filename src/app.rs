//! The state every part of the bot shares, handed out as an `Arc<App>`.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};
use moka::future::Cache;
use serenity::model::id::GuildId;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::ai::Llm;
use crate::config::Config;
use crate::db::Db;
use crate::model::{Exempt, Exemptions, GuildPreferences};
use crate::moderation::queue::Queues;

const MAX_CACHED_GUILDS: u64 = 10_000;

pub struct App {
    pub config: Config,
    pub db: Db,
    pub llm: Llm,
    pub queues: Queues,
    pub shutdown: CancellationToken,
    pub runs: TaskTracker,
    /// Held while a server is being set up, so two events cannot create its channels twice.
    pub onboarding: Mutex<()>,
    pub started_at: DateTime<Utc>,
    preferences: Settings<GuildPreferences>,
    exemptions: Settings<Arc<Exemptions>>,
    /// Bumped by every write to a cached setting, before the affected entries are invalidated.
    write_epoch: AtomicU64,
}

impl App {
    pub fn new(config: Config, db: Db, llm: Llm) -> Self {
        let ttl = config.cache.rules_refresh;
        let queues = Queues::new(config.moderation.max_queue_size_per_guild);
        Self {
            config,
            db,
            llm,
            queues,
            shutdown: CancellationToken::new(),
            runs: TaskTracker::new(),
            onboarding: Mutex::new(()),
            started_at: Utc::now(),
            preferences: Settings::new(ttl),
            exemptions: Settings::new(ttl),
            write_epoch: AtomicU64::new(0),
        }
    }

    /// A server that has never been set up has the default preferences.
    pub async fn preferences(&self, guild: GuildId) -> Result<GuildPreferences> {
        self.preferences
            .get(&self.write_epoch, guild, || async move {
                Ok(self
                    .db
                    .preferences(guild)
                    .await?
                    .unwrap_or_else(|| GuildPreferences::new(guild)))
            })
            .await
    }

    pub async fn save_preferences(&self, preferences: &GuildPreferences) -> Result<()> {
        let result = self.db.save_preferences(preferences).await;
        self.forget_guild(preferences.guild_id).await;
        result
    }

    pub async fn exemptions(&self, guild: GuildId) -> Result<Arc<Exemptions>> {
        self.exemptions
            .get(&self.write_epoch, guild, || async move {
                Ok(Arc::new(self.db.exemptions(guild).await?))
            })
            .await
    }

    pub async fn add_exemption(&self, guild: GuildId, target: Exempt) -> Result<()> {
        let result = self.db.add_exemption(guild, target).await;
        self.forget_guild(guild).await;
        result
    }

    pub async fn remove_exemption(&self, guild: GuildId, target: Exempt) -> Result<()> {
        let result = self.db.remove_exemption(guild, target).await;
        self.forget_guild(guild).await;
        result
    }

    /// Drops the cached settings of `guild`. Every write to those settings calls this, and so does
    /// a server's removal once its data is purged.
    pub async fn forget_guild(&self, guild: GuildId) {
        // Bumped first, so a read still running from before this point is refused when it ends.
        self.write_epoch.fetch_add(1, Ordering::SeqCst);
        self.preferences.invalidate(guild).await;
        self.exemptions.invalidate(guild).await;
    }
}

/// One kind of per-server setting, read from the database and kept for a short time.
struct Settings<T> {
    entries: Cache<GuildId, Stamped<T>>,
}

/// A value together with the write epoch that was current when its read began.
#[derive(Clone)]
struct Stamped<T> {
    epoch: u64,
    value: T,
}

impl<T: Clone + Send + Sync + 'static> Settings<T> {
    fn new(ttl: Duration) -> Self {
        Self {
            entries: Cache::builder()
                .max_capacity(MAX_CACHED_GUILDS)
                .time_to_live(ttl)
                .build(),
        }
    }

    /// Returns the cached value for `guild`, or loads it. A failed load is not stored, because
    /// `try_get_with` only stores successes.
    ///
    /// Invalidating an entry cannot stop a load that began before the write from being stored
    /// after the invalidation, so an entry counts only if no write finished since it was read.
    /// Anything else is read again and the stale entry is dropped.
    ///
    /// `load` is a plain closure rather than an async closure because the future it returns must be
    /// `Send`, and async closures do not let the compiler prove that for every caller.
    async fn get<F>(
        &self,
        write_epoch: &AtomicU64,
        guild: GuildId,
        load: impl Fn() -> F,
    ) -> Result<T>
    where
        F: Future<Output = Result<T>> + Send,
    {
        loop {
            let epoch = write_epoch.load(Ordering::SeqCst);
            let stamped = self
                .entries
                .try_get_with(guild, async {
                    let value = load().await?;
                    Ok::<_, anyhow::Error>(Stamped { epoch, value })
                })
                .await
                .map_err(|error| anyhow!("{error:#}"))?;
            if stamped.epoch == write_epoch.load(Ordering::SeqCst) {
                return Ok(stamped.value);
            }
            // Only a write that raced this read gets here, so normally the loop runs once.
            self.invalidate(guild).await;
        }
    }

    async fn invalidate(&self, guild: GuildId) {
        self.entries.invalidate(&guild).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use tokio::sync::Notify;

    use super::*;

    const GUILD: GuildId = GuildId::new(1);
    const TTL: Duration = Duration::from_secs(60);

    #[tokio::test]
    async fn a_loaded_value_is_reused_until_a_write_happens() {
        let settings = Settings::new(TTL);
        let epoch = AtomicU64::new(0);
        let loads = AtomicUsize::new(0);
        let loads_ref = &loads;
        let load = || async move {
            loads_ref.fetch_add(1, Ordering::SeqCst);
            Ok::<_, anyhow::Error>(7)
        };

        assert_eq!(settings.get(&epoch, GUILD, load).await.unwrap(), 7);
        assert_eq!(settings.get(&epoch, GUILD, load).await.unwrap(), 7);
        assert_eq!(loads.load(Ordering::SeqCst), 1);

        epoch.fetch_add(1, Ordering::SeqCst);
        settings.invalidate(GUILD).await;
        assert_eq!(settings.get(&epoch, GUILD, load).await.unwrap(), 7);
        assert_eq!(loads.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_failed_load_is_not_remembered() {
        let settings = Settings::new(TTL);
        let epoch = AtomicU64::new(0);
        let attempts = AtomicUsize::new(0);
        let attempts_ref = &attempts;
        let load = || async move {
            if attempts_ref.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(anyhow!("database is down"))
            } else {
                Ok(3)
            }
        };

        let error = settings.get(&epoch, GUILD, load).await.unwrap_err();
        assert!(format!("{error:#}").contains("database is down"));
        assert_eq!(settings.get(&epoch, GUILD, load).await.unwrap(), 3);
        assert_eq!(settings.get(&epoch, GUILD, load).await.unwrap(), 3);
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    /// The first load is held open while a write completes (epoch bumped, entry invalidated) and
    /// only then is allowed to finish, so it stores a value from before the write after the
    /// invalidation has already happened.
    #[tokio::test]
    async fn a_load_overtaken_by_a_write_is_not_served_even_if_it_is_stored_afterwards() {
        let settings = Settings::new(TTL);
        let epoch = AtomicU64::new(0);
        let loads = AtomicUsize::new(0);
        let started = Notify::new();
        let release = Notify::new();
        let (loads_ref, started_ref, release_ref) = (&loads, &started, &release);
        let load = || async move {
            if loads_ref.fetch_add(1, Ordering::SeqCst) == 0 {
                started_ref.notify_one();
                release_ref.notified().await;
                Ok("before the write")
            } else {
                Ok("after the write")
            }
        };

        let reading = settings.get(&epoch, GUILD, load);
        let writing = async {
            started.notified().await;
            epoch.fetch_add(1, Ordering::SeqCst);
            settings.invalidate(GUILD).await;
            release.notify_one();
        };
        let (value, ()) = tokio::join!(reading, writing);

        assert_eq!(value.unwrap(), "after the write");
        assert_eq!(loads.load(Ordering::SeqCst), 2);
        assert_eq!(
            settings.get(&epoch, GUILD, load).await.unwrap(),
            "after the write"
        );
        assert_eq!(loads.load(Ordering::SeqCst), 2);
    }
}
