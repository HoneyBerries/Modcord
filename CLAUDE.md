# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Commands

```bash
# Run the bot (with DEBUG logging)
./gradlew run

# Boot the real Main against a throwaway Testcontainers Postgres (needs Docker); auto-shuts down after 5 seconds
./gradlew runTest

# Build a fat/shadow JAR (creates build/libs/modcord-all.jar)
./gradlew assemble

# Run all unit tests (excludes the "integration" tag; no network or Docker)
./gradlew test

# Run integration tests only (hits a Testcontainers-backed Postgres; some also require a live Discord bot + test guild or a real LLM API key)
./gradlew integrationTest

# Format code with Spotless
./gradlew spotlessApply
```

There is no `spotlessCheck` task, only `spotlessApply`.

Set log level via JVM flag: `-DLOG_LEVEL=INFO|DEBUG|WARN|ERROR` (defaults to DEBUG in Gradle tasks, INFO in production).

## Environment Setup

Copy `.env.example` to `.env` and fill in:

```
DISCORD_BOT_TOKEN=<your Discord bot token>
OPENAI_API_KEY=<your OpenAI/LLM provider API key>
POSTGRES_DB_PASSWORD=<database password>
```

Runtime config lives in `config/app_config.yml`:
- **Database:** PostgreSQL connection (host, port, database, username; password from env var)
- **Cache:** Refresh intervals for guild rules and channel guidelines (default: 60s)
- **Moderation:** `queue_duration` (default 30s), history context (`num_history_context_messages` 50, `history_context_max_age` 24h), `past_actions_lookback` (30 days of a user's actions shown to the AI). Optional keys read by `AppConfig` but absent from the shipped file: `max_queue_size_per_guild` (1000) and `discord_request_timeout` (30s)
- **Retention:** `actions_days` (365) and `appeal_text_days` (90), enforced daily by `RetentionPurgeTask`
- **AI Inference:** Base URL (OpenAI-compatible endpoint), model name, request timeout (default: 300s), `reasoning_effort` (default `high`, blank = omit; sent as `reasoning.effort`)
- **Generic rules/guidelines:** Fallback text for servers with no custom configuration

`config/` is git-ignored; the tracked copy of the config is `src/main/resources/app_config.yml`. `ResourceInitializer` copies the bundled `app_config.yml`, `system_prompt.md` and `.env.example` into the working directory only if missing, so an existing `config/` is never updated: edit both copies when adding a setting. `AppConfig.validate()` fails fast on bad values. The `db.url`, `db.username` and `db.password` system properties override the DB config (used by `runTest` and Docker).

The system prompt is in `config/system_prompt.md` — customize to fit your community's values. It must keep the `<|ALLOWED_ACTIONS_INJECT|>` and `<|SERVER_RULES_INJECT|>` placeholders, which `DynamicSystemPrompt` fills per guild.

## Architecture

Modcord is an AI-powered Discord moderation bot. Java 25, Gradle, JDA, PostgreSQL (via HikariCP), Liquibase for schema migrations, OpenAI-compatible inference client.

### Startup flow (`Main.java`)

1. `Database.initializeFromConfig(AppConfig)` — opens HikariCP pool (max 10), runs Liquibase migrations
2. `JDAManager.getInstance()` — connects to Discord (all gateway intents except `GUILD_PRESENCES`), registers all slash commands (`/shutdown /status /debug /exclude /preferences /mod /action /rollback /appeal /setup /help /faq`) and the Guild/Message/User/Role listeners
3. Scheduled tasks start on an 8-thread scheduler in `Main`: `UnbanWatcherTask`, `GuildRulesTask`, `ChannelGuidelinesTask` (fixed 5 min) and `RetentionPurgeTask` (daily, first run after 1 min). The first two use the `cache.*_refresh` intervals, though `Main` currently wires them swapped (unban watcher uses `rules_cache_refresh`, rules task uses `channel_guidelines_cache_refresh`). Both default to 60s. `AbstractScheduledTask` skips a run if the DB is unhealthy. `GlobalOrchestrationService` owns its own 4-thread scheduler
4. `GlobalOrchestrationService` is implicitly initialized on first message — maintains per-guild queues and scheduling logic

Main also handles SIGTERM/SIGINT; the `--runtest` argument (passed by `RunTestHarness`) triggers the 5-second auto-shutdown.

**Shutdown flow:** gracefully stops tasks, drops pending moderation queues, shuts down the bot, closes database. Safe even if startup failed partway through.

### Message processing pipeline

The core flow is message → batch → AI → action.

1. **`MessageListener`** receives Discord message events (new, edited, deleted), drops bots/webhooks/system/voice messages and excluded users, roles and channels, then calls `GlobalOrchestrationService.addMessage()`
2. **`GlobalOrchestrationService`** (singleton) maintains per-guild queues and schedules a delayed processing run (default: 30s via config `queue_duration`). Coalesces rapid arrivals into a single batch: the timer starts at the first message and is not reset by later ones. Prevents concurrent processing via an in-flight set; if new messages arrive during processing, reschedules a new run after the current one completes.
3. **`GuildMessageProcessingService`** (one per guild, lazily created) manages the message queue with arrival timestamps. When `runPipeline()` is called:
   - Gets queued messages (skips if empty or the guild's AI is disabled)
   - Fetches historical context from Discord via `HistoryFetcher` (configurable window: `num_history_context_messages`, `history_context_max_age`; bounded by `discord_request_timeout`)
   - Builds `GuildModerationBatch` with `ModerationUser` objects (user details, roles, per-channel message lists), channel metadata/guidelines, and each user's recent non-reversed actions (`past_actions_lookback`)
   - Generates a dynamic JSON schema via `DynamicSchemaGenerator` (constrains AI output to actual users/channels in the batch)
   - Builds the dynamic system prompt via `DynamicSystemPrompt` (injects guild-specific rules and channel guidelines from DB)
   - Calls `InferenceEngine.generateResponse()` (async)
   - Parses the JSON response via `ActionDataJSONParser` into `ActionData` objects
   - Logs actions to DB (`GuildModerationActionsRepository`); AI conversations are no longer stored
   - Executes actions in parallel via `ActionHandler`, then removes the processed messages from the queue
   - The queue is capped per guild (`max_queue_size_per_guild`, oldest evicted) and de-duplicates by message ID
4. **`ActionHandler`** (singleton) executes each `ActionData`: sends user DM → deletes flagged messages → applies moderation action (timeout/kick/ban/unban) → posts to audit log channel

**Inference:** `InferenceEngine` (initialized lazily) calls the OpenAI Responses API (stateless, `store=false`) and makes a single attempt per call (no retries, no circuit breaker; SDK `maxRetries` is 0). Last success/failure times are exposed via `/status health`.

### Key singletons

All major services are singletons accessed via `getInstance()`: `Database`, `AppConfig`, `JDAManager`, `GlobalOrchestrationService`, `InferenceEngine`, `PreferencesManager`, `DynamicSchemaGenerator`, `DynamicSystemPrompt`, `ActionHandler`.

### Data model

- **`datatypes/discord/`** — typed ID wrappers (`GuildID`, `UserID`, `ChannelID`, `MessageID`, `RoleID`) that wrap `long` to prevent accidental ID mix-ups
- **`datatypes/action/`** — `ActionData` (immutable record: target user, action type, reason, durations, message deletions), `ActionType` enum (BAN, UNBAN, KICK, WARN, DELETE, TIMEOUT, NULL), plus `AppealData`, `MessageDeletion`, `ChannelDeleteSpec`
- **`datatypes/content/`** — `GuildModerationBatch`, `ModerationUser`, `ModerationUserChannel`, `ModerationMessage`, `ModerationReply`, `ModerationImage`, `ChannelMetadata` used to assemble the AI input; `GuildRules` and `ChannelGuidelines` hold the stored policy text
- **`datatypes/preferences/`** — `GuildPreferences` immutable record with wither methods and a `Builder`

### Database layer

`Database` is a thin singleton wrapping HikariCP. All repositories use its `query()`, `transaction()`, and `executeUpdate()` helpers. Schema is managed by Liquibase changesets under `src/main/resources/db/changelog/` (`changelog-initial.sql` and `-v2` to `-v23`, no v19; each must be listed in `db.changelog-master.xml`). Tables: `guild_preferences`, `guild_rules`, `guild_channel_guidelines`, `guild_moderation_actions` (+ `_deletions`, `_reversals`), `moderation_appeals`, `guild_moderation_exemptions`, `special_users`. `ai_log` and `pending_moderation_messages` were dropped.

### Guild preferences

`GuildPreferences` is stored per guild and controls: AI enabled/disabled, per-action enables (warn, delete, timeout, kick, ban), rules channel, audit log channel, `remove_on_delete` (default off, so deleted messages stay queued to catch ghost pings) and `appeals_enabled` (default on). `Onboarding` auto-detects the rules/audit channels (and creates a private `modcord-audit-log` if none) when the bot joins and on task cycles. `PreferencesManager` provides `getOrDefaultPreferences()` which falls back to all-enabled defaults. Slash commands in `PreferencesCommands` expose these settings. Permission model: `/preferences`, `/setup`, `/exclude`, `/debug` need Manage Server; `/action`, `/rollback`, `/appeal` admin subcommands need Administrator; `/mod` needs any of Moderate/Kick/Ban Members or Administrator; `/shutdown` is only for users in the `special_users` table. Special users also pass the admin checks everywhere. Leaving a guild deletes all its stored data (`GuildListener`).

### Tests

**Unit tests** run with `./gradlew test` (no external dependencies, no network access):
- `AppConfigTest` — validates `config/app_config.yml` parsing
- `SetupChecklistTest` — permission checklist logic

**Integration tests** (tagged `@Tag("integration")`) touch a real database and/or the real LLM/Discord APIs. Run with `./gradlew integrationTest`.
- Database-repository tests (`net.honeyberries.database.*`) extend `PostgresTestSupport`, which starts a throwaway Postgres Testcontainer (Liquibase migrations applied automatically) instead of touching the shared Azure-hosted database — no external DB access or secrets required.
- `InferenceEngineTest` (the nested AI tests) and `TestImageIDTagging` make real calls to the configured LLM endpoint and need `OPENAI_API_KEY`.
- `TestActionHandler` and `TestRollbackHandler` additionally require a live Discord bot + test guild; they use JUnit `Assumptions` to skip gracefully if the bot isn't connected (configurable via hardcoded guild IDs in test class).

Failures in integration tests don't block CI if bot is unavailable (graceful skip).

**CI:** `unit-tests.yml` runs `./gradlew test` on every push/PR and is also a reusable workflow (`workflow_call`). `release.yml` calls it and `needs:` it, so a main push only releases or deploys if unit tests pass. `test.yml` runs `runTest` (against a Postgres service container) and `integrationTest` separately and doesn't gate deploys, because it depends on live third-party APIs. `build.yml` compiles the fat JAR; `docker.yml` builds the multi-arch image.

## Production VM

- `ssh ModcordVPS` (host modcordgay.tailfb2424.ts.net, user modcorduser, Alpine Linux + OpenRC, passwordless sudo). The bot is the OpenRC service `modcord` (`sudo rc-service modcord start|stop|status`, launched via `~/Modcord/run.sh`; no systemd/journalctl, stderr in `/var/log/modcord.err`); files are in `~/Modcord` (`Modcord.jar`, `config/app_config.yml`, `.env`, `logs/latest.log`). It is not a git checkout.
- Deploys happen only when a new release is created. `release.yml` runs on every push to `main`, creates release `v<project_version>` (from `gradle.properties`) if it doesn't exist yet, and only then its `deploy` job downloads the release JAR, copies it to the VM and restarts the service. So bump `project_version` to ship; pushes without a bump deploy nothing. (A separate `on: release` workflow wouldn't work: releases made with `GITHUB_TOKEN` don't trigger other workflows.)
- A newly created release also publishes the Docker image `honeyberries/modcord` (version tag + `latest`, amd64/arm64) to Docker Hub via `docker.yml`. `docker-compose.yml` runs the bot with a bundled Postgres 18; config and logs live in named volumes, JVM flags in `JAVA_OPTS`.
- Manual deploy/rollback: `gh workflow run release.yml` redeploys the current version, or `gh workflow run release.yml -f version=1.2.3` deploys an existing older release. Unit tests still run first.
- The daily health check is the "Modcord VPS Health" claude.ai routine, not a workflow. Its environment's setup script installs Tailscale and a `vps-connect` helper (userspace networking, `TAILSCALE_AUTH_KEY` + `MODCORD_SSH_KEY_B64` env vars) so the agent can `ssh ModcordVPS`; nothing for it lives in this repo.
- The VM's `config/` is separate from the repo, so apply config changes there by hand (back up first).
- `InferenceEngine` initializes lazily, so its startup log line only appears after the first moderated batch.
- Prod DB is Azure Postgres; the password is only in the VM's `.env`, and `psql` is installed on the VM. Query read-only.
- The DB stores moderation actions and AI reasons but no message text, and the `ai_log` table no longer exists.

## Git Gotchas

`src/main/java/net/honeyberries/config/` matches the `config/` ignore rule. Its files are tracked, but `git add` warns and exits non-zero, so don't chain commit/push after it with `&&`.

## Java 25+ Features

The codebase uses Java 25-specific APIs:
- **Virtual threads** (`Thread.startVirtualThread()`) — used in `Main.java` for the `--runtest` shutdown delay to avoid blocking the main thread
- **Unnamed main** — `Main` and `RunTestHarness` use `static void main(...)` without `public`
- **Toolchain requirement** — enforced in `build.gradle.kts` via `JavaLanguageVersion.of(25)`

If adding new threads, prefer `Thread.startVirtualThread()` over traditional `new Thread()` for lightweight, scalable concurrency.

## JDA Best Practices

**Never use cache-only lookups** (e.g., `getUserById()`, `getMemberById()`, `getChannelById()`) — they only check local cache and return null if the entity isn't cached. Breaks when users leave, members go offline, or entities haven't been cached yet.

**Always use retrieval methods instead:**
- `jda.retrieveUserById(id).complete()` — fetches from Discord API if not cached
- `jda.retrieveMemberById(guildId, userId).complete()` — fetches member from API if not cached
- `guild.retrieveChannelById(id).complete()` — fetches channel from API if not cached

For async/non-blocking use (preferred in Discord event handlers):
- `.queue(success, failure)` — queue async fetch with success/failure callbacks
- `.complete()` — synchronous, blocks until response (use sparingly)

This ensures reliability even when entities aren't cached (e.g., resolving user info for actions targeting users who've left the server).
