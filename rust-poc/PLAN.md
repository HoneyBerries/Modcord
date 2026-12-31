# Modcord → Rust: feasibility & plan

**Verdict: feasible, no blockers found.** Estimated 4–6 weeks for one experienced Rust dev, roughly 2–3 weeks of calendar time with heavy AI assistance. Most of that time goes to the Discord layer and to verifying that moderation behaviour hasn't drifted, not to the "logic".

## What was tried (this directory)

Seven Java files (~856 code lines, ~12% of the codebase's 7.3k) were ported, covering every layer type: pure types, JSON parsing, schema generation, HTTP/LLM, DB, and a Discord command.

| Rust file | Ports | Java code lines → Rust | Verified by |
|---|---|---|---|
| `ids.rs` | 5× `*ID` records | 109 → 28 (one macro) | compiles, used everywhere |
| `action.rs` | `ActionType`, `ActionData`, `ActionDataBuilder`, `MessageDeletion` | 122 → 41 (builder disappears) | used by parser tests |
| `ai/parser.rs` | `ActionDataJSONParser` | 115 → 84 | 4 tests incl. Jackson-leniency cases (`asText`, `asLong(0)`) |
| `ai/schema.rs` | `DynamicSchemaGenerator` | 192 → 87 | 4 tests incl. key-order, string-sorted IDs, history-only channels |
| `ai/inference.rs` | `InferenceEngine` on `async-openai` (**OpenAI Responses API**, not Chat Completions) | 84 → 95 | 4 tests against a local mock server asserting `/responses`, `store:false`, strict schema with key order kept, custom `reasoning.effort`, no retry on 429/500, refusal/incomplete/error handling |
| `db/special_users.rs` | `SpecialUsersRepository` (sqlx) | 61 → 24 | integration test on real Postgres 16 |
| `discord.rs` | `/mod warn\|timeout\|kick\|ban\|unban` (poise 0.7 / serenity) | 173 → 81 | `cargo check --features discord` (compiles; **not** run against live Discord) |

Overall the ported slice came out at about half the Java line count (856 → ~440 non-test code lines). Naive extrapolation puts the whole bot at ~4–5k lines of Rust, but the Discord UI code (embeds, buttons, select menus) compresses less than the plumbing did, so budget 5–6k.

Run it: `cargo test` (13 tests; the DB test is skipped unless `MODCORD_TEST_DATABASE_URL` is set). `scripts/apply_changelogs.sh <url>` applies the repo's existing Liquibase SQL to a database.

## Findings

1. **Migrations carry over untouched.** All 22 `changelog-*.sql` files applied cleanly with plain `psql`, so no schema rewrite is needed. Open decision: production has Liquibase's `DATABASECHANGELOG` table. Either keep running Liquibase (CLI) before startup, or baseline `sqlx migrate` at v23 and write new migrations there.
2. **`async-openai` works for the Responses API, with three catches.** (a) It retries 429/5xx/connect errors 3 times by default; the Java bot makes one attempt, so the retry layer is left out (`middleware` feature). (b) `ReasoningEffort` is a closed enum, so a provider-specific value has to be sent through `create_byot` (`byot` feature). (c) Replies are parsed strictly: a compatible provider that omits `id`, `object`, `model`, `created_at`, `status` or `output` will fail. Check this against the provider you actually use.
3. **Hidden behaviours to preserve** (found while reading):
   - Schema property order is load-bearing (reason before action); needs `serde_json`'s `preserve_order`, and there is a test for it.
   - Message IDs in the schema are sorted as *strings*, not numbers.
   - Jackson leniency (numeric `user_id`, missing durations → 0, blank → empty list) is mirrored and tested.
   - Java's `safeQuery`/`safeTransaction` swallow all DB errors and return defaults. The port returns `Result`, so each call site must now decide fail-open or fail-closed. This is the most behaviour-sensitive mechanical change; audit each call.
4. **Singletons go away.** `getInstance()` everywhere becomes an explicit `Data`/`AppState` struct. That removes hidden coupling (e.g. the schema generator reading `PreferencesManager` internally became a plain parameter), but it touches every file's signatures.
5. **JDA → serenity/poise** is the one real translation risk. Slash commands, permission checks and deferred replies map cleanly (see `discord.rs`; `#[min]/#[max]` even moves range validation to Discord's side). Not yet probed: component interactions (buttons/select menus/modal in `ui/*`, `AppealCommands`, `SetupEmbedUI`), history fetching, and the CLAUDE.md rule "never use cache-only lookups". serenity's cache semantics differ from JDA's, so each `retrieve*` call needs a deliberate cache-then-HTTP choice.
6. **Ops get simpler.** A static musl binary replaces the JVM + shadow JAR. The Alpine VM needs no Java, the Docker image shrinks a lot, and memory use drops. CPU speed is irrelevant here (the bot waits 30 s batches and LLM calls), so this is an ops/footprint gain, not a performance one.

## Plan & estimates (one experienced dev; AI-assisted time is roughly half)

| # | Phase | Scope (Java raw lines) | Est. |
|---|---|---|---|
| 0 | Skeleton: Cargo workspace, tracing, config (`AppConfig` 658 → serde_yaml + `validate`), `.env`, resource bootstrap | ~900 | 2 d |
| 1 | Types, IDs, prefs, ActionData *(done in PoC)* + remaining `datatypes/content/*` | ~1,400 | 1–2 d |
| 2 | Repositories on sqlx (10 files), reuse Liquibase SQL, port the 8 DB tests | ~1,900 | 3 d |
| 3 | AI pipeline: batch → input items (`GuildModerationBatchToAIInput` 436, image handling), `DynamicSystemPrompt`, parser/schema/inference *(done)* | ~1,000 | 3 d |
| 4 | Orchestration: `GlobalOrchestrationService` + `GuildMessageProcessingService` on tokio (per-guild queues, coalescing timer, in-flight set, dedupe, eviction cap) + scheduled tasks (4) | ~1,500 | 4 d |
| 5 | Discord core: client/intents, listeners (message/guild/user/role), `HistoryFetcher`, `Onboarding`, `ActionHandler` (DM → delete → act → audit log), `RollbackHandler`, `NotificationService` | ~2,000 | 5 d |
| 6 | Slash commands + UI: 12 commands, embeds, buttons, select menus, modal (`PreferenceCommandHelper` 758, `AppealCommands`, `SetupEmbedUI`, …) | ~4,500 | 6–8 d |
| 7 | CI/CD: `unit-tests.yml`, `release.yml` (currently reads `project_version` from `gradle.properties`), `docker.yml`, VM deploy/OpenRC `run.sh`, `docker-compose` | n/a | 2 d |
| 8 | Parity & rollout: shadow-run against a test guild, replay recorded batches through both parsers/schemas, compare DB rows | n/a | 4–5 d |

## Recommended approach

- **Strangler, not big-bang.** Phases 1–3 can run first as a standalone Rust binary or test harness that replays real batches and diffs output against Java. That de-risks the logic before touching Discord.
- Keep the Postgres schema as the contract; both implementations can run against the same DB during rollout (never both connected to the same Discord token).
- Port the Java unit tests with each module (as done here), and add a golden-file test comparing the Java and Rust schema output for a fixed batch. It's the cheapest way to prove equivalence for the most delicate file.
- Do phase 6 last. It's the largest and most mechanical, and it is where serenity's component/collector API will take the most reading.

## Not covered by this PoC

Live Discord behaviour (nothing here connects to a gateway), component interactions, rate-limit/cache differences, `EmbedParser`/image handling, the shutdown flow, and the performance of the queue code under load.

## Should you do it?

It's doable, but the bot is I/O-bound, so there is no performance reason. The real wins are a leaner deploy (no JVM), stronger compile-time guarantees around the swallowed-error and null-check patterns, and one less runtime on the VM. The cost is ~1 month of work plus a nonzero risk of behavioural drift in a moderation tool. If the motivation is those wins, or learning Rust, go. If the Java version is working, the safest high-value step is Phases 1–3 as a parity harness first, then decide.
