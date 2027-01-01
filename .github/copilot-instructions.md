# Copilot Instructions for Modcord

## Before You Code

**Surface assumptions. Ask for clarification before implementing.**

1. **State assumptions explicitly.** If the request is ambiguous, ask instead of guessing.
2. **Present tradeoffs.** If multiple approaches exist, lay them out and let the human choose.
3. **Push back on scope.** If the request seems overcomplicated or vague, say so.
4. **Stop if confused.** Name what is unclear. Do not code your way out of confusion.

## During Implementation

### Simplicity First

- **Minimum code that solves the problem.** No speculative features, no flexibility that was not asked for.
- **No abstractions for single-use code.** Avoid premature over-engineering.
- **No error handling for impossible scenarios.**
- If you write 200 lines and it could be 50, rewrite it.

### Surgical Changes

- **Touch only what you must.** Every changed line should trace back to the request.
- **Match the existing style**, even if you would do it differently.
- **Do not "improve" unrelated code**, comments or formatting.
- **Clean up your own mess.** Remove imports, variables and functions that your change made unused.

### Goal-Driven Execution

**Define success criteria before and after each change.**

- State a brief plan: `[Step] → verify: [check]`
- Loop until verified. A change is not done until it has been checked.
- After changing `Cargo.toml`, run `cargo build --locked` (or `cargo update` only if you mean to change versions).

## Build, Test, and Lint

### Prerequisites

- **Rust** (stable, with `rustfmt` and `clippy`; install with [rustup](https://rustup.rs))
- **Docker**, for the database tests and `docker compose`
- Secrets in `.env` (copy from `.env.example`): `DISCORD_BOT_TOKEN`, `OPENAI_API_KEY`, `POSTGRES_DB_PASSWORD`

### Key Commands

```bash
cargo build --locked                                 # compile the bot (target/debug/modcord)
cargo run                                            # run the bot from the project directory
cargo run -- --runtest                               # start, wait for Ready, shut down; exit 0 on success
cargo test                                           # unit tests: offline, no Docker
cargo test --locked -- --include-ignored             # everything local, including the Docker tests
cargo fmt                                            # format (CI runs `cargo fmt --check`)
cargo clippy --all-targets -- -D warnings            # lint; warnings fail the build

# A single test by name
cargo test --locked <test_name>
```

Use `--locked` so the versions in `Cargo.lock` are the ones tested.

## High-Level Architecture

Modcord is an AI-powered Discord moderation bot. It reads messages in batches per server and asks an
OpenAI-compatible model what to do. See `CLAUDE.md` for the full description; the short version:

1. **Gateway** (`src/discord/`): serenity with poise. `events.rs` turns gateway events into queued messages,
   edits and deletions.
2. **Queues** (`src/moderation/queue.rs`): pure per-server state. One worker per server waits `queue_duration`,
   then takes the batch (`pipeline.rs`).
3. **Run** (`src/moderation/pipeline.rs`): collect context (`collect.rs`), ask the model (`src/ai/`), validate the
   answer (`ai/validate.rs`), record every action in the database, then carry them out (`execute.rs`).
4. **Persistence** (`src/db/`): sqlx with PostgreSQL. Schema changes are numbered files in `migrations/`.
5. **Background jobs** (`src/tasks.rs`): rules and guidelines refresh, unban watcher, daily retention purge.

### Configuration

- `config/app_config.yml` and `config/system_prompt.md` are written on first start from the copies compiled
  into the binary (`resources/`). They are git-ignored. Update the `resources/` copy when you add a setting.
- Secrets come from `.env` or the process environment. The process environment wins.

## Key Conventions

### Errors

- `anyhow::Result` in application code; `thiserror` only where a caller matches on variants.
- Add context with `.context(...)` rather than a bare `?` when the failure is not obvious.
- No `unwrap()` or `expect()` on values that depend on runtime data.
- Never silently drop an error: propagate it, or log it with context.

### Concurrency

- Never hold a `std::sync::Mutex` guard across an `.await`.
- Every network or database call that can hang needs a timeout.
- Spawn long work as its own task on the shared `TaskTracker` rather than blocking an event handler.

### Discord

- Fetch entities from the API when they may not be cached; do not rely on cache-only lookups.
- Keep the component `custom_id`s unchanged: buttons and menus on messages already posted keep working.

### Tests

- Pure logic gets unit tests next to the code (`#[cfg(test)] mod tests`).
- Anything that needs Docker is marked `#[ignore = "needs Docker"]`.
- The live model test is opt-in (`MODCORD_LIVE_LLM=1`).

### Naming

- Modules are nouns (`queue`, `pipeline`, `execute`); command groups live in `src/commands/`, one file each.
- Discord IDs are serenity's `GuildId`, `UserId`, `ChannelId`, `MessageId`, `RoleId`.

### Package Organization (`src/`)

- `main.rs`: start-up and shutdown only
- `config.rs`, `logging.rs`: configuration and logs
- `db/`: PostgreSQL access and the Liquibase takeover
- `ai/`: the model call, its input, schema, parsing and validation
- `moderation/`: queues, pipeline, collection, execution, rollback
- `discord/`: client, events, content, embeds, onboarding, permissions
- `commands/`: slash commands and interactions
- `tasks.rs`: background jobs
