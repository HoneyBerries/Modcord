# Modcord

[![GitHub Repo](https://img.shields.io/badge/repo-HoneyBerries%2FModcord-181717?logo=github)](https://github.com/HoneyBerries/Modcord)
[![Latest Release](https://img.shields.io/github/v/release/HoneyBerries/Modcord?sort=semver)](https://github.com/HoneyBerries/Modcord/releases/latest)
[![Java 25+](https://img.shields.io/badge/java-25%2B-orange?logo=openjdk&logoColor=white)](https://openjdk.org/)
[![License: GPL v3](https://img.shields.io/badge/license-GPLv3-blue.svg)](LICENSE)

An AI-powered Discord moderation bot. Instead of matching keywords, Modcord sends recent conversation history and your server's rules to an LLM and acts on the result, so it can tell "that's fire" in #gaming from an actual threat.

- ✅ Context-aware: reads recent channel history (50 messages by default)
- ✅ Per-server rules and per-channel guidelines
- ✅ Every action is logged with its reasoning
- ✅ Self-hostable, works with any OpenAI-compatible API (OpenAI, Ollama, etc.)
- ✅ Free software under the GPL-3.0

## Contents

- [How it works](#how-it-works)
- [Quick start](#quick-start)
- [Running with Docker](#running-with-docker)
- [Commands](#commands)
- [Configuration](#configuration)
- [Testing](#testing)
- [Data handling and privacy](#data-handling-and-privacy)
- [Contributing](#contributing)
- [License](#license)
- [Support](#support)

## How it works

1. A message arrives and is queued per guild for a short delay (30s by default) so nearby messages are batched.
2. The bot fetches recent history from the channel and loads the guild's rules and channel guidelines from the database.
3. The batch and rules are sent to the configured LLM, which returns structured JSON.
4. The response is parsed into actions (warn, delete, timeout, kick, ban). Each is recorded in the database for auditing and appeals.
5. For each action the user is sent a DM, flagged messages are deleted, the action is applied, and a summary is posted to the audit log channel.

If nothing is wrong, the message is left alone. Messages from bots, webhooks and excluded users, roles or channels are never queued. The last AI call's success/failure time is shown in `/status health`.

## Quick start

You need Java 25+, PostgreSQL (CI and `docker-compose.yml` use 18), a [Discord bot token](https://discord.com/developers/applications), and an OpenAI API key or an Ollama instance.

```bash
git clone https://github.com/HoneyBerries/Modcord.git
cd Modcord
cp .env.example .env
```

Fill in `.env`:

```env
DISCORD_BOT_TOKEN=your_discord_bot_token
OPENAI_API_KEY=your_openai_api_key
POSTGRES_DB_PASSWORD=your_database_password
```

`config/` is git-ignored. On first start the bot creates `config/app_config.yml` and `config/system_prompt.md` from the defaults bundled in the JAR (the tracked copies are in `src/main/resources/`). Review them before going live, in particular:

- `database.url` and `database.username`: the bundled default points at the maintainer's Azure Postgres, so change it to your own database.
- `ai_settings.base_url` and `ai_settings.model_name`: the LLM endpoint and model.
- `OPENAI_API_KEY` is always required, even for endpoints that ignore it (for Ollama, set any placeholder value). The endpoint itself is set in `ai_settings.base_url`, not in `.env`.

Then:

```bash
./gradlew run        # run the bot (DEBUG logging)
./gradlew assemble   # build build/libs/modcord-all.jar
./gradlew runTest    # boot the whole bot against a throwaway Postgres (needs Docker), shut down after 5s
```

Database migrations (Liquibase) run automatically on startup.

## Running with Docker

The repo ships a multi-stage `Dockerfile` (Alpine, Java 25, non-root) and a `docker-compose.yml` that runs the bot with a local PostgreSQL.

```bash
cp .env.example .env   # fill in DISCORD_BOT_TOKEN, OPENAI_API_KEY, POSTGRES_DB_PASSWORD
docker compose up -d --build
docker compose logs -f modcord
```

- **Secrets** are passed to the container as environment variables from your `.env` (`env_file`). The file is never copied into the image.
- **Config** lives in the `modcord_config` volume (mounted at `/modcord/config`). On first start the default `app_config.yml` and `system_prompt.md` are copied into it; after that the volume's copy is used. Logs live in `modcord_logs`.
- **Database:** Compose overrides the database URL with `-Ddb.url` / `-Ddb.username` (via `JAVA_OPTS`) so the bot talks to the bundled Postgres. Migrations run automatically on startup.
- **JVM flags** default to the `JAVA_OPTS` set in the `Dockerfile` (512 MB heap, G1GC); override them with the `JAVA_OPTS` environment variable.

Edit config by copying it out and back in, then restart:

```bash
docker compose cp modcord:/modcord/config/app_config.yml ./app_config.yml
# edit it, then:
docker compose cp ./app_config.yml modcord:/modcord/config/app_config.yml
docker compose restart modcord
```

Each release also publishes an image to Docker Hub (`honeyberries/modcord`, tagged with the version and `latest`; `amd64` and `arm64`), so you can `docker pull` it instead of building.

To run only the bot against an external database (for example Azure Postgres), build the image and pass the secrets with `--env-file`, mounting a config whose `database.url` points at that database:

```bash
docker build -t modcord .
docker run -d --name modcord --env-file .env -v modcord_config:/modcord/config modcord
```

## Commands

Most commands require **Manage Server** (`/preferences`, `/setup`, `/exclude`, `/debug`) or **Administrator** (`/action`, `/rollback`, and the admin parts of `/appeal`). `/mod` needs Moderate Members, Kick Members, Ban Members or Administrator. `/shutdown` is limited to the bot operator.

**`/preferences`** configures the bot for your server:
- `ai`: enable or disable AI moderation
- `rules_channel`, `audit_channel`: where rules are read from and actions are logged
- `action`: enable or disable warn, delete, timeout, kick, or ban
- `appeals`: allow or block appeals (default: allow)
- `remove_on_delete`: whether deleted messages leave the queue (default: keep, to catch ghost pings)
- `settings`: interactive view of current preferences
- `reset`: restore defaults

**`/mod`** takes manual action: `warn`, `timeout` (1-40,320 minutes), `kick`, `ban` (1-365 days), `unban`.

**`/action`** browses stored moderation actions (`list`, `user`, `get`). **`/rollback action`** reverses an action by ID. **`/appeal`** lets users `submit` an appeal (works in DMs); admins can `list`, `user`, `get` and `close` appeals.

**`/exclude`** (`add`, `remove`, `list`) exempts users, roles, or channels from moderation.

**Others:** `/status` (`health`, `ping`, `uptime`, `guilds`), `/setup` (checks permissions, channels and role order), `/help`, `/faq`, `/debug` (`refresh-rules`, `show-rules`, `purge`), `/shutdown`.

## Configuration

`config/app_config.yml` holds the database connection, cache refresh times, moderation timing, retention windows, AI settings, and fallback rules/guidelines for servers that set none. The database password comes from `POSTGRES_DB_PASSWORD`. Set the log level with `-DLOG_LEVEL=INFO|DEBUG|WARN|ERROR` (default INFO).

```yaml
moderation:
  queue_duration: 30                # seconds before a batch is processed
  num_history_context_messages: 50
  history_context_max_age: 86400    # seconds
  past_actions_lookback: 2592000    # seconds of a user's past actions shown to the AI (30 days)
  # Optional: max_queue_size_per_guild (default 1000), discord_request_timeout (seconds, default 30)

ai_settings:
  base_url: "https://your-api-endpoint/v1"
  model_name: "your-model-name"
  api_request_timeout: 300          # seconds
  reasoning_effort: "high"          # sent as reasoning.effort; blank = omit
```

`config/system_prompt.md` is the system prompt that guides the LLM's decisions. Edit it to fit your community.

## Testing

```bash
./gradlew test              # unit tests, no network or Docker
./gradlew integrationTest   # needs Docker for a Testcontainers Postgres
```

Some integration tests also need a live Discord bot or an LLM API key, and skip themselves if those aren't available.

## Data handling and privacy

This describes what the code does. It is not a privacy policy or terms of service. If you run a public instance, you are the operator and need your own policy and terms that match your deployment.

**Stored in PostgreSQL:** guild settings (preferences, rules, channel guidelines, exclusions) and moderation records (target user ID, action, reason, durations, deleted message IDs, reversals, and appeals including the appeal text).

**Not stored:** message content. Messages are held in memory only while a batch is processed. The old `ai_log` table, which held AI conversations, was dropped in migration `changelog-v23.sql`.

**Sent to your LLM provider:** the batch's message text, images, usernames, user IDs, roles, join dates, each user's recent moderation actions and reasons, and your guild's rules and channel guidelines, sent to the endpoint in `ai_settings.base_url`. That provider's terms govern what happens to it. Pick one that fits your needs, or self-host a model.

**Leaving a guild:** when the bot is removed from a server, all of that server's stored data is deleted.

**Retention:** a daily task enforces the `retention` settings in `config/app_config.yml`.

| Setting | Default | Effect |
|---------|---------|--------|
| `retention.actions_days` | 365 | Deletes older actions with their appeals, reversals, and deletions. Actions with an open appeal or an unexpired temporary ban are kept. |
| `retention.appeal_text_days` | 90 | Redacts appeal text this long after the appeal is resolved. |

If you change these, update your privacy policy to match.

**Operators** of a self-hosted instance are responsible for publishing their own privacy policy and terms (including that message content goes to a third-party LLM), complying with the [Discord Terms](https://discord.com/terms), [Developer Policy](https://discord.com/developers/docs/policies-and-agreements/developer-policy), and applicable privacy law, and securing their database and credentials. The maintainers do not receive data from self-hosted instances.

## Contributing

Contributions are welcome. Run `./gradlew test` and `./gradlew spotlessApply` before opening a PR. By submitting a contribution you agree it is licensed under the [GPL-3.0](#license) like the rest of the project, and that you have the right to submit it.

## License

Modcord is licensed under the [GNU General Public License v3.0](LICENSE). Earlier versions of this README described a custom license, which no longer applies.

In short (the license text controls):

- You can use, modify, and redistribute Modcord, including commercially, under the GPL.
- If you distribute it or a modified version (source or the compiled JAR), you must do so under the GPL-3.0, provide the corresponding source, mark your changes, and keep the copyright and license notices.
- The GPL-3.0 is not the AGPL. Running a modified version privately, including as a hosted bot, does not require you to publish your source.
- There is no warranty and no liability for moderation decisions, missed violations, or data loss (sections 15 and 16). AI moderation can be wrong, so staff should review actions and appeals.

Modcord depends on third-party libraries (JDA, HikariCP, Liquibase, and others), each under its own license. It is not affiliated with Discord Inc., OpenAI, or any LLM provider.

Copyright (C) 2026 Henry Ng and Modcord contributors.

## Support

- [GitHub Issues](https://github.com/HoneyBerries/Modcord/issues)
- [GitHub Discussions](https://github.com/HoneyBerries/Modcord/discussions)
- Email: [henry.rainbowfish@gmail.com](mailto:henry.rainbowfish@gmail.com)

## Stack

Java 25, Gradle, JDA, PostgreSQL, Liquibase, and an OpenAI-compatible API.

The previous Python version is on the [`old-python-version` branch](https://github.com/HoneyBerries/Modcord/tree/old-python-version). It predates the switch to GPL-3.0 and may have different license terms.
