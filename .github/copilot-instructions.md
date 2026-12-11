# Copilot Instructions for Modcord

## Before You Code

**Surface assumptions. Ask for clarification before implementing.**

1. **State assumptions explicitly.** If the request is ambiguous, ask—don't guess.
2. **Present tradeoffs.** If multiple approaches exist, lay them out. Let the human choose.
3. **Push back on scope.** If the request seems overcomplicated or vague, say so.
4. **Stop if confused.** Name what's unclear. Don't code your way out of confusion.

## During Implementation

### Simplicity First

- **Minimum code that solves the problem.** No speculative features, no flexibility that wasn't asked for.
- **No abstractions for single-use code.** Avoid premature over-engineering.
- **No error handling for impossible scenarios.**
- If you write 200 lines and it could be 50, rewrite it.

### Surgical Changes

- **Touch only what you must.** Every changed line should trace back to the user's request.
- **Match existing style**, even if you'd do it differently.
- **Don't "improve" unrelated code**, comments, or formatting.
- **Clean up your own mess.** Remove imports/variables/functions that *your changes* made unused. Don't remove pre-existing dead code.

### Goal-Driven Execution

**Define success criteria before and after each change.**

- State a brief plan: `[Step] → verify: [check]`
- Loop until verified. A change isn't done until you've checked it works.
- After configuration changes (package.json, .env, gradle.kts): apply them (`npm install`, `pip install`, `./gradlew build`)
- After starting a process: verify it's running and responsive.

## Build, Test, and Lint

### Prerequisites
- **Java 25+** (required; the Gradle toolchain enforces it)
- **PostgreSQL** for runtime; Docker for `runTest` and integration tests (Testcontainers)
- Secrets in `.env` (copy from `.env.example`): `DISCORD_BOT_TOKEN`, `OPENAI_API_KEY`, `POSTGRES_DB_PASSWORD`

### Key Commands

```bash
./gradlew assemble        # build the fat JAR (build/libs/modcord-all.jar)
./gradlew run             # run the bot (DEBUG logging)
./gradlew runTest         # boot Main against a throwaway Testcontainers Postgres, auto-shutdown after 5s
./gradlew test            # unit tests (excludes the "integration" tag; no network/Docker)
./gradlew integrationTest # tests tagged "integration" (Testcontainers Postgres; some need a Discord bot or LLM key and skip otherwise)
./gradlew spotlessApply   # format code (there is no spotlessCheck)

# A single test class / method
./gradlew test --tests "net.honeyberries.config.AppConfigTest"
```

## High-Level Architecture

Modcord is an AI-powered Discord moderation bot that processes messages in context-aware batches. See `CLAUDE.md` for the full description; the short version:

1. **Discord Gateway (JDA)** — `JDAManager` connects and registers listeners (`discord/listener/`) and slash command handlers (`discord/slashCommands/`).
2. **Message pipeline** — `MessageListener` → `GlobalOrchestrationService` (per-guild queues, delayed batch run after `moderation.queue_duration`, in-flight tracking so a guild is never processed concurrently) → `GuildMessageProcessingService.runPipeline()`:
   1. Take the queued messages (skip if empty or AI disabled for the guild)
   2. Fetch historical context from Discord (`HistoryFetcher`)
   3. Build a `GuildModerationBatch` (users, roles, channel guidelines, recent past actions)
   4. Generate the dynamic JSON schema (`DynamicSchemaGenerator`) and system prompt (`DynamicSystemPrompt`, injecting guild rules and allowed actions)
   5. Call `InferenceEngine` (OpenAI Responses API, stateless, single attempt)
   6. Parse the JSON into `ActionData` (`ActionDataJSONParser`)
   7. Persist actions (`GuildModerationActionsRepository`), then apply them in parallel via `ActionHandler` (DM user → delete messages → apply action → audit log)
   8. Remove processed messages from the queue
3. **Persistence** — PostgreSQL via HikariCP, schema managed by Liquibase (`src/main/resources/db/changelog/`), accessed through `*Repository` singletons. No message text or AI conversations are stored.
4. **Background tasks** (`task/`) — `GuildRulesTask`, `ChannelGuidelinesTask`, `UnbanWatcherTask`, and the daily `RetentionPurgeTask`, all started from `Main`.

### Configuration
- `config/app_config.yml` (runtime settings) and `config/system_prompt.md` are git-ignored; they are created from the copies in `src/main/resources/` on first start. Update both when adding a setting.
- Secrets come from `.env` or the process environment via `TokenManager`. `build.gradle.kts` also reads `.env` for the Liquibase Gradle task.

## Key Conventions

### Null Safety & Type Annotations
- Public APIs use `@NotNull`/`@Nullable` from `org.jetbrains.annotations`
- Defensive checks: `Objects.requireNonNull()` for `@NotNull` parameters

### Javadoc Standards
- Public classes need class-level Javadoc (2-4 sentences explaining purpose)
- Public methods need Javadoc with `@param`, `@return`, `@throws` where applicable
- Override methods (e.g., `onSlashCommandInteraction`) should document triggers and side effects

### Slash Command Handlers
- Extend `ListenerAdapter` and override `onSlashCommandInteraction()`
- Register the command structure in a `register*Commands(CommandListUpdateAction)` method and wire it in `JDAManager.registerCommands()`
- Examples: `ModerationCommands.java`, `StatusCommands.java`

### Singleton Pattern
- Core services (`Database`, `AppConfig`, `JDAManager`, `GlobalOrchestrationService`, `InferenceEngine`, `ActionHandler`, repositories, etc.) use `getInstance()`
- `InferenceEngine` initializes lazily on first use

### JDA
- Prefer `retrieve*` calls (`retrieveMemberById`, `retrieveUserById`, ...) over cache-only getters when the entity may not be cached

### Testing
- JUnit 5 with `@Nested` and `@DisplayName`
- Anything touching a database, the LLM or Discord is `@Tag("integration")`; database tests extend `PostgresTestSupport` (Testcontainers)

### Naming Conventions
- ID wrappers: `GuildID`, `MessageID`, `ChannelID`, `UserID`, `RoleID`
- Suffixes: `*Repository`, `*Service`, `*Listener`, `*Commands` / `*Command`, `*Task`

### Package Organization (`net.honeyberries`)
- `discord/` - JDA manager, listeners, slash commands
- `database/` - `Database` and `repository/`
- `services/` - orchestration and per-guild processing, notifications
- `ai/` - inference, schema, prompt, AI input/output
- `datatypes/` - records and IDs (`action`, `content`, `discord`, `preferences`)
- `config/` - `AppConfig`
- `action/` - `ActionHandler`, `RollbackHandler`
- `message/` - history fetching, filtering, embed parsing
- `preferences/` - `PreferencesManager`, `Onboarding`
- `task/` - scheduled maintenance tasks
- `ui/` - embed/UI builders
- `util/` - helpers (`TokenManager`, `DiscordUtils`, ...)

### Concurrency
- `CompletableFuture` for AI inference; the pipeline joins the result on the scheduler thread
- Prefer `Thread.startVirtualThread()` over `new Thread()` for new threads
