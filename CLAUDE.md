# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Commands

```bash
cargo run                                  # run the bot from the project directory (needs .env)
cargo run -- --runtest                     # start, wait for Ready, shut down cleanly; exit 0 on success
cargo build --release --locked             # optimised binary in target/release/modcord
cargo test                                 # unit tests: offline, no Docker
cargo test --locked <name_substring>       # tests whose path contains the substring
cargo test --locked --test e2e -- --include-ignored          # one test file (e2e, database); needs Docker
cargo test --locked --test database <name> -- --include-ignored    # one Docker-backed test
cargo test --locked -- --include-ignored   # also the Docker-backed database tests (CI's checks job)
cargo test --test live_llm -- --include-ignored --nocapture   # real model; needs MODCORD_LIVE_LLM=1 and OPENAI_API_KEY
cargo fmt                                  # format; CI runs `cargo fmt --check`
cargo clippy --all-targets -- -D warnings  # lint; warnings fail the build
docker compose up -d --build               # bot + PostgreSQL 18 from the Dockerfile
```

Use `--locked` for any build or test so the versions in `Cargo.lock` are the ones tested. Do not run
`cargo update` unless the task is to change dependencies.

## Environment

Copy `.env.example` to `.env` and fill in:

```
DISCORD_BOT_TOKEN=<your Discord bot token>
OPENAI_API_KEY=<your OpenAI/LLM provider API key>
POSTGRES_DB_PASSWORD=<database password>
```

Optional: `DB_URL`, `DB_USERNAME` (override the database settings), `LOG_LEVEL` (ERROR, WARN, INFO
default, DEBUG, TRACE) and `RUST_LOG` (a full tracing filter, which replaces `LOG_LEVEL`).

On first start the bot writes `config/app_config.yml`, `config/system_prompt.md`,
`config/server_rules.md` and `.env.example` from the copies compiled into the binary (`resources/` and `.env.example`), if they are missing.
The bundled `app_config.yml` leaves the database address, username, model endpoint and model name blank.
Existing files are never overwritten, so when a setting is added, change both `resources/app_config.yml`
and the copy a running install already has. `config/` and `logs/` are git-ignored.

The system prompt must keep the `<|ALLOWED_ACTIONS_INJECT|>` and `<|SERVER_RULES_INJECT|>` placeholders,
which `ai::prompt` fills in per server.

## Architecture

Modcord is an AI-powered Discord moderation bot. It is written in Rust (edition 2024) with serenity and
poise for Discord, sqlx for PostgreSQL, and async-openai for the model. The Java bot it replaced is
released as v3.12.5; its Liquibase changelogs are now `migrations/`.

### Startup (`src/main.rs`)

1. `Env::load` reads `.env`; `logging::init` sets up the console and `logs/latest.log`.
2. `config::create_missing_files`, then `Config::load` and `Secrets::from_env` (fails fast, naming the key).
3. `Llm::new` (model client), then `Database::connect`, which opens the pool and runs the migrations, taking over
   a Liquibase-managed database first (`src/database/migrate.rs`).
4. `App::new` wraps everything in an `Arc<App>`. `client::run` connects to the gateway. `tasks::spawn` starts
   the background jobs once the bot is ready.

SIGINT and SIGTERM cancel `app.shutdown`. The client then shuts its shards down, queued messages are
dropped, and in-progress runs get up to 10 seconds to finish.

### Message pipeline

1. `discord/events.rs` handles gateway events. A new message from a moderatable author in a server goes to
   `moderation::pipeline::enqueue`, unless the author, channel or a role is excluded. Edits and deletions
   update the queue only under the rules in `events.rs`.
2. `moderation/queue.rs` is pure state with no Discord or async code. It keeps, per server, messages
   de-duplicated by ID, capped at `max_queue_size_per_guild` (the oldest is evicted). The first message
   starts a `queue_duration` timer that later arrivals do not reset.
3. `moderation/pipeline.rs`: one worker task per server with queued messages. It waits out the window,
   takes the batch, then `collect::build_batch` fetches history and member details (each Discord call has
   a timeout), and `ai::decide` asks the model. Messages that arrive during a run wait for the next one.
   Images, videos and GIFs go with the request up to `ai_settings.max_images` / `max_videos` (new
   messages first, authors taking turns; history fills the spare places), and each message says how many it is not showing
   (`media_not_shown`). One bad file fails a whole request, so a failed one is asked again with less:
   media of new messages only, then their images only, then none, skipping a step that would send the
   same. A timeout (ours, 408 or 504) goes straight to none; 401 and 429 are not asked again.
4. Every decided action is written to the database with `database.record_action` before Discord is touched. An
   action that cannot be recorded is not carried out, so a temporary ban is never applied without a record
   that will lift it.
5. `moderation/execute.rs` carries out the recorded actions: DM the user, delete messages, apply the
   timeout/kick/ban/unban, then post to the audit log.

`ai/validate.rs` checks the model's answer before any action is taken: users outside the batch, deletions
of messages that are not that user's, actions the server disabled and out-of-range timeouts are all
dropped or turned into something safe. A malformed single decision is skipped; the rest still apply.

### State and caching

- `App::preferences` and `App::exemptions` cache per-server settings for the rules refresh interval. Every
  write invalidates the cache. A failed read is never cached.
- Servers with no stored preferences use `GuildPreferences::new` (the defaults).
- Only onboarding and user-initiated writes (`/preferences`, `/exclude`) may create a `guild_preferences` row.
  Other writes rely on the foreign key: a foreign-key violation means the bot was removed from the server, so it
  does nothing and does not recreate the data.

### Database

`src/database/` holds the repositories as `Database` methods. Every query has a client-side time limit. Connections
expire after 10 minutes, and one idle for more than 3 minutes is pinged before it is reused. Schema changes are sqlx migrations in
`migrations/`, generated from the Liquibase changelogs; migration 0019 was never released and does not exist.
Do not edit an applied migration. Add a new numbered file for every schema change.

The takeover (`src/database/migrate.rs`) records the Liquibase changelogs already applied in sqlx's table, then
runs the rest. It never changes Liquibase's own tables. It works only on a database whose history is a
complete prefix of the migration list; anything else stops startup with nothing changed. It is the reason a
Java rollback still works: the schema is at v23 and Rust adds no schema changes after it.

The migrator ignores versions it does not know, so the previous binary starts on a newer schema (a failed
deploy rolls back to it). Keep each new migration compatible with the previous release. A migration after v23
also has to stay compatible with the Java bot, or rolling back to Java stops working.

### Background jobs (`src/tasks.rs`)

- Server rules from the rules channel, every `cache.rules_cache_refresh` seconds.
- Channel guidelines from channel topics, every `cache.channel_guidelines_cache_refresh` seconds. A channel
  without a topic gets the constant `ai::prompt::NO_CHANNEL_GUIDELINES` in the model request. (The
  Java bot wired these two intervals the other way round; the Rust bot uses each for its own job.)
- Unban watcher, every 60 seconds: lifts expired temporary bans, only for servers the bot is in.
- Retention purge: first run after a minute, then daily, using `retention.actions_days` and
  `retention.appeal_text_days`.

Each job skips its run with a warning if the database does not answer a ping.

### Modules

- `src/config.rs`: typed configuration, secrets, first-start files
- `src/logging.rs`: console and `logs/latest.log` (rotated daily, compressed)
- `src/model.rs`: domain types (actions, appeals, preferences, exemptions)
- `src/app.rs`: `App`, the shared state, and the per-server settings cache. Settings writes go through `App`
  (which calls `forget_guild`), not straight to `Database`, or stale values are served.
- `src/database/`: PostgreSQL access, migrations, the Liquibase takeover
- `src/ai/`: the model call (`inference`), the batch sent to it and which media go with it (`input`), the JSON schema (`schema`),
  reply parsing (`parser`), the system prompt (`prompt`), and checks on the reply (`validate`)
- `src/moderation/`: queues, pipeline, batch collection, execution, rollback
- `src/discord/`: client setup, events, content rendering, embeds, onboarding, permissions
- `src/commands/`: slash commands, buttons, menus and modals, one module per group. Special users pass every
  permission check, except that `/mod` still applies the role hierarchy check to them (`check_hierarchy`).
- `src/tasks.rs`: background jobs

## Conventions

- Idiomatic Rust 2024. Dependencies are passed explicitly as `Arc<App>`; there are no global singletons.
- `anyhow` for errors in application code; `thiserror` only where a caller matches on variants.
- No `unwrap` or `expect` on anything that depends on runtime data. Invariants and compile-time constants are fine.
- Never hold a `std::sync::Mutex` guard across an `.await`. Every network or database call that could hang has a timeout.
- Pure logic is kept apart from I/O so it can be unit-tested. Tests sit next to the code (`#[cfg(test)]`).
- Comments explain why, briefly. Do not add narration or references to the Java code.
- When a Discord entity may not be cached, fetch it from the API. Do not rely on cache-only lookups.
- Add `[lints]` entries rather than `#[allow]` attributes scattered through the code.

## Tests

- Unit tests: inline, run by `cargo test`.
- `tests/database.rs`: the database layer against a PostgreSQL container (`testcontainers`). Marked
  `#[ignore = "needs Docker"]`, so they run with `--include-ignored`.
- `tests/e2e.rs`: the real `client::run` against a fake Discord REST API, gateway and model
  (`tests/support/`) and a real PostgreSQL container. Asserts on REST calls and stored rows. Needs Docker.
- `tests/live_llm.rs`: asks the real model with the bundled settings and system prompt. It skips unless
  `MODCORD_LIVE_LLM=1` and `OPENAI_API_KEY` are set. It ignores `config/app_config.yml`: the endpoint defaults
  to W&B Inference, so override with `MODCORD_LIVE_LLM_BASE_URL` and `MODCORD_LIVE_LLM_MODEL` for another key.
  The GIF test also needs `MODCORD_LIVE_LLM_VIDEO=1` and a model that takes video.
- `tests/fixtures/liquibase_v21.sql`: a real dump of a Liquibase-migrated database at v21, used to test the takeover.

## CI and releases

- `.github/workflows/rust.yml`: `checks` (fmt, clippy, tests with `--include-ignored`) on every push and pull
  request; `live-llm` and `discord-smoke` on pushes and manual runs only. `workflow_call` with
  `checks_only` lets `release.yml` run just the checks. `other-systems` also runs the unit tests on macOS and Windows on pushes, pull requests and manual runs.
- `.github/workflows/release.yml`: runs on pushes to `main`. The version is `version` in `Cargo.toml`. A new
  version gets a release with the static musl Linux binaries and their checksums, then a Docker image and a deploy
  to the VM. The macOS and Windows binaries are built after the release and uploaded to it, so they cannot block the
  Linux release or deploy. A manual run with a `version` input deploys that existing release and publishes nothing.
  The `release` and `deploy` jobs share one `concurrency` group (not cancelled). GitHub keeps only one waiting job per
  group, so a job that queues while another waits cancels it: a waiting manual deploy can be cancelled by a newer push.
  The deploy job runs on `!cancelled()`, not `always()`.
- The release workflow cannot redeploy a Java version (3.x): those releases have only the Java jar. Roll back to
  Java by hand (see README, "Rolling back to the Java release").
- `.github/workflows/docker.yml`: builds the multi-architecture image; it publishes only when `release.yml`
  calls it with `publish: true`. It does not run on pushes, because the build is slow: otherwise only on pull
  requests that change `Dockerfile`, `.dockerignore`, `build.rs` or the workflow, and on manual runs.

Bump `version` in `Cargo.toml` to ship. Pushes without a bump publish and deploy nothing.

## Production VM

- `ssh ModcordVPS` (host modcordgay.tailfb2424.ts.net, user modcorduser, Alpine Linux + OpenRC, passwordless
  sudo). The service is `modcord`: `sudo rc-service modcord start|stop|status`. OpenRC starts `~/Modcord/run.sh`,
  which changes to the bot's directory and runs `./modcord` in a restart loop (see the deploy notes below). OpenRC uses
  start-stop-daemon. The service script is `/etc/init.d/modcord` on the VM and is not in this repository.
- Files in `~/Modcord`: `modcord` (the current Rust binary), `modcord.previous` and `run.sh.previous` (the binary
  and launcher before the last deploy, used by a rollback), `run.sh` (the launcher), `deploy.sh` (the last deploy
  script), `config/app_config.yml`, `.env`, `logs/latest.log`. It is not a git checkout.
- stderr goes to `/var/log/modcord.err`.
- Deploys come only from `release.yml`. The deploy job copies `deploy/deploy.sh` to `~/Modcord/deploy.sh.new`,
  `deploy/run.sh` to `run.sh.new`, and the binary to `modcord-VERSION`, then runs `sh Modcord/deploy.sh VERSION` over
  SSH. The script runs from disk, so a dropped connection cannot cut it off. It ignores HUP and PIPE, and takes
  `~/Modcord/deploy.lock` (flock -n), exiting without changing anything while another run holds it. It copies the
  current `modcord` and `run.sh` to `.previous` while the old bot runs. Then it stops the bot (`rc-service stop`, then
  TERM, then KILL; with the VM's `retry` setting OpenRC kills a stuck bot after about 30 s, the script after 90 s), zaps the service, renames the new files into place, and starts the service. It waits up
  to 90 s for `logs/ready` and checks the bot is still alive 5 s later. Modcord's bot is the process `./modcord` whose
  working directory is `~/Modcord`. It is POSIX sh, because the VM runs busybox sh.
- On failure the script stops the new bot, moves the `.previous` files back, starts the previous version and exits 1.
  With no previous version it leaves the bot stopped. Rolling back to Java is manual (see README).
- `deploy/deploy.sh` was tested in Alpine 3.20 to 3.24 containers with real OpenRC and a fake bot, which are not in
  the repository.
- `deploy/run.sh` is a POSIX sh launcher: it runs `./modcord`, forwards TERM and INT, and restarts the bot
  after an error exit (10 s, doubling to 600 s; back to 10 s after a run over 10 minutes). If the bot exits with
  status 0 (`/shutdown`), the launcher exits too.
- The service script does not restart anything itself: `run.sh` restarts the Rust bot after a crash, and `/shutdown`
  keeps it down until the next `restart` or reboot (`status` then says `crashed`, and `start` does nothing). The
  Java launcher (see README) has no restart loop. A manual stop needs `retry="TERM/30/KILL/5"` in `/etc/conf.d/modcord` (README).
  The deploy does not install or change the service script.
- The VM's `config/` is separate from the repository. Apply a config change there by hand, after a backup.
- The production database is Azure PostgreSQL. Its password is only in the VM's `.env`. `psql` is installed
  on the VM. Query it read-only.
- The database holds moderation actions, their reasons, appeals, server rules and channel guidelines, and the
  IDs of deleted messages. It holds no message text and no AI conversations (`ai_log` was dropped in v23).
- The daily health check is the "Modcord VPS Health" claude.ai routine, not a workflow in this repository.
