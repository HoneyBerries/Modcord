//! The state every part of the bot shares, handed out as an `Arc<App>`.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};
use moka::future::Cache;
use serenity::model::id::{ChannelId, GuildId};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::ai::Llm;
use crate::config::Config;
use crate::database::Database;
use crate::model::{Exempt, Exemptions, GuildPreferences};
use crate::moderation::queue::Queues;

const MAX_CACHED_GUILDS: u64 = 10_000;

pub struct App {
    pub config: Config,
    pub database: Database,
    pub llm: Llm,
    /// Set by `--runtest`, which registers the commands and then stops. It changes nothing else on
    /// Discord: no background jobs, no events handled, no commands run.
    pub run_test: bool,
    pub queues: Queues,
    pub shutdown: CancellationToken,
    pub runs: TaskTracker,
    /// Held while a server is being set up, and while a server's data is purged, so the two cannot
    /// interleave: a setup must not store settings for a server whose data is being removed.
    pub onboarding: Mutex<()>,
    pub started_at: DateTime<Utc>,
    preferences: Settings<GuildPreferences>,
    exemptions: Settings<Arc<Exemptions>>,
    /// Bumped by every write to a server's cached settings, before the affected entries are dropped.
    epochs: Epochs,
}

impl App {
    pub fn new(config: Config, database: Database, llm: Llm, run_test: bool) -> Self {
        let ttl = config.cache.rules_refresh;
        let queues = Queues::new(config.moderation.max_queue_size_per_guild);
        Self {
            config,
            database,
            llm,
            run_test,
            queues,
            shutdown: CancellationToken::new(),
            runs: TaskTracker::new(),
            onboarding: Mutex::new(()),
            started_at: Utc::now(),
            preferences: Settings::new(ttl),
            exemptions: Settings::new(ttl),
            epochs: Epochs::new(),
        }
    }

    /// A server that has never been set up has the default preferences.
    pub async fn preferences(&self, guild: GuildId) -> Result<GuildPreferences> {
        self.preferences
            .get(&self.epochs, guild, || async move {
                Ok(self
                    .database
                    .preferences(guild)
                    .await?
                    .unwrap_or_else(|| GuildPreferences::new(guild)))
            })
            .await
    }

    pub async fn save_preferences(&self, preferences: &GuildPreferences) -> Result<()> {
        let result = self.database.save_preferences(preferences).await;
        self.forget_guild(preferences.guild_id).await;
        result
    }

    /// Stores the audit log and rules channels a setup chose, leaving every other setting as it is.
    pub async fn save_setup_channels(
        &self,
        guild: GuildId,
        rules_channel: Option<ChannelId>,
        audit_log_channel: Option<ChannelId>,
    ) -> Result<()> {
        let result = self
            .database
            .save_setup_channels(guild, rules_channel, audit_log_channel)
            .await;
        self.forget_guild(guild).await;
        result
    }

    pub async fn exemptions(&self, guild: GuildId) -> Result<Arc<Exemptions>> {
        self.exemptions
            .get(&self.epochs, guild, || async move {
                Ok(Arc::new(self.database.exemptions(guild).await?))
            })
            .await
    }

    pub async fn add_exemption(&self, guild: GuildId, target: Exempt) -> Result<()> {
        let result = self.database.add_exemption(guild, target).await;
        self.forget_guild(guild).await;
        result
    }

    pub async fn remove_exemption(&self, guild: GuildId, target: Exempt) -> Result<()> {
        let result = self.database.remove_exemption(guild, target).await;
        self.forget_guild(guild).await;
        result
    }

    /// Drops the cached settings of `guild`. Every write to those settings calls this, and so does
    /// a server's removal once its data is purged. Other servers' cached settings are not touched.
    pub async fn forget_guild(&self, guild: GuildId) {
        // Bumped first, so a read still running from before this point is refused when it ends.
        self.epochs.bump(guild).await;
        self.preferences.invalidate(guild).await;
        self.exemptions.invalidate(guild).await;
    }
}

/// Each server's write counter. Every write gives the server a value taken from one clock that never
/// repeats, so a value a reader saw earlier cannot come back: not even when the server's counter has been
/// evicted from the cache and is started again.
struct Epochs {
    clock: AtomicU64,
    values: Cache<GuildId, u64>,
}

impl Epochs {
    fn new() -> Self {
        Self {
            clock: AtomicU64::new(1),
            values: Cache::builder().max_capacity(MAX_CACHED_GUILDS).build(),
        }
    }

    fn next(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::SeqCst)
    }

    /// The server's current value. A server with none gets a fresh one, which no reader has seen.
    async fn current(&self, guild: GuildId) -> u64 {
        self.values.get_with(guild, async { self.next() }).await
    }

    async fn bump(&self, guild: GuildId) {
        let value = self.next();
        self.values.insert(guild, value).await;
    }
}

/// One kind of per-server setting, read from the database and kept for a short time.
struct Settings<T> {
    entries: Cache<GuildId, Stamped<T>>,
}

/// A value together with the server's write epoch that was current when its read began.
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
    /// after the invalidation, so an entry counts only if no write to the same server finished since it
    /// was read. Anything else is read again and the stale entry is dropped. Writes to other servers
    /// do not count.
    ///
    /// `load` is a plain closure rather than an async closure because the future it returns must be
    /// `Send`, and async closures do not let the compiler prove that for every caller.
    async fn get<F>(&self, epochs: &Epochs, guild: GuildId, load: impl Fn() -> F) -> Result<T>
    where
        F: Future<Output = Result<T>> + Send,
    {
        loop {
            let epoch = epochs.current(guild).await;
            let stamped = self
                .entries
                .try_get_with(guild, async {
                    let value = load().await?;
                    Ok::<_, anyhow::Error>(Stamped { epoch, value })
                })
                .await
                .map_err(|error| anyhow!("{error:#}"))?;
            if stamped.epoch == epochs.current(guild).await {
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
    const OTHER: GuildId = GuildId::new(2);
    const TTL: Duration = Duration::from_secs(60);

    async fn write<T: Clone + Send + Sync + 'static>(
        epochs: &Epochs,
        settings: &Settings<T>,
        guild: GuildId,
    ) {
        epochs.bump(guild).await;
        settings.invalidate(guild).await;
    }

    #[tokio::test]
    async fn a_loaded_value_is_reused_until_a_write_happens() {
        let settings = Settings::new(TTL);
        let epochs = Epochs::new();
        let loads = AtomicUsize::new(0);
        let loads_ref = &loads;
        let load = || async move {
            loads_ref.fetch_add(1, Ordering::SeqCst);
            Ok::<_, anyhow::Error>(7)
        };

        assert_eq!(settings.get(&epochs, GUILD, load).await.unwrap(), 7);
        assert_eq!(settings.get(&epochs, GUILD, load).await.unwrap(), 7);
        assert_eq!(loads.load(Ordering::SeqCst), 1);

        write(&epochs, &settings, GUILD).await;
        assert_eq!(settings.get(&epochs, GUILD, load).await.unwrap(), 7);
        assert_eq!(loads.load(Ordering::SeqCst), 2);
    }

    /// With one counter for the whole bot, every leave in any server would reload every other server's
    /// settings as well.
    #[tokio::test]
    async fn a_write_to_one_server_leaves_the_settings_of_another_alone() {
        let settings = Settings::new(TTL);
        let epochs = Epochs::new();
        let loads = AtomicUsize::new(0);
        let loads_ref = &loads;
        let load = || async move {
            loads_ref.fetch_add(1, Ordering::SeqCst);
            Ok::<_, anyhow::Error>(7)
        };

        settings.get(&epochs, GUILD, load).await.unwrap();
        for _ in 0..100 {
            write(&epochs, &settings, OTHER).await;
        }
        assert_eq!(settings.get(&epochs, GUILD, load).await.unwrap(), 7);
        assert_eq!(loads.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_failed_load_is_not_remembered() {
        let settings = Settings::new(TTL);
        let epochs = Epochs::new();
        let attempts = AtomicUsize::new(0);
        let attempts_ref = &attempts;
        let load = || async move {
            if attempts_ref.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(anyhow!("database is down"))
            } else {
                Ok(3)
            }
        };

        let error = settings.get(&epochs, GUILD, load).await.unwrap_err();
        assert!(format!("{error:#}").contains("database is down"));
        assert_eq!(settings.get(&epochs, GUILD, load).await.unwrap(), 3);
        assert_eq!(settings.get(&epochs, GUILD, load).await.unwrap(), 3);
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    /// A server whose counter was evicted starts again with a value no reader has seen, so a load that
    /// began before the eviction is not served.
    #[tokio::test]
    async fn a_counter_that_was_evicted_and_started_again_does_not_match_an_older_read() {
        let epochs = Epochs::new();
        let before = epochs.current(GUILD).await;
        epochs.values.invalidate(&GUILD).await;
        epochs.values.run_pending_tasks().await;
        assert_ne!(epochs.current(GUILD).await, before);
    }

    /// The first load is held open while a write completes (epoch bumped, entry invalidated) and
    /// only then is allowed to finish, so it stores a value from before the write after the
    /// invalidation has already happened.
    #[tokio::test]
    async fn a_load_overtaken_by_a_write_is_not_served_even_if_it_is_stored_afterwards() {
        let settings = Settings::new(TTL);
        let epochs = Epochs::new();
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

        let reading = settings.get(&epochs, GUILD, load);
        let writing = async {
            started.notified().await;
            epochs.bump(GUILD).await;
            settings.invalidate(GUILD).await;
            release.notify_one();
        };
        let (value, ()) = tokio::join!(reading, writing);

        assert_eq!(value.unwrap(), "after the write");
        assert_eq!(loads.load(Ordering::SeqCst), 2);
        assert_eq!(
            settings.get(&epochs, GUILD, load).await.unwrap(),
            "after the write"
        );
        assert_eq!(loads.load(Ordering::SeqCst), 2);
    }
}
