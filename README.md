# Modcord

Modcord is an AI moderation bot for Discord, written in Rust. It reads new messages in batches,
asks an OpenAI-compatible model what to do about them, and carries out the answer: it can warn
a user, delete messages, time a user out, kick or ban. Every action is logged, posted to an
audit channel and sent to the user by DM, and users can appeal it. Moderators can undo actions
with `/rollback`.

Modcord was rewritten from Java in version 4.0.0. The database schema did not change, so the
bot can adopt an existing Java installation. See [Rolling back to the Java release](#rolling-back-to-the-java-release).

## What you need

- A Discord application with a bot user. Turn on the privileged **Server Members** and
  **Message Content** intents in the Developer Portal.
- An API key, endpoint and model name for an OpenAI-compatible Chat Completions API with structured output. The endpoint and
  model have no default; set them in `config/app_config.yml`.
- PostgreSQL 18 (the Docker Compose file runs one for you).
- For the Docker route: Docker with Compose. For the Cargo route: the Rust toolchain
  (install it with [rustup](https://rustup.rs)).

Never commit secrets. Keep them in `.env`, which is ignored by git.

## Configuration

On first start the bot writes these files into `config/` (next to where it runs) if they are
missing. Existing files are never overwritten. On a new install the bot then stops until you fill in
`database.url`, `database.username`, `ai_settings.base_url` and `ai_settings.model_name`:

- `config/app_config.yml`: database address, moderation timing, retention, and the model
  endpoint and name. Every key is commented in the file.
- `config/system_prompt.md`: the instructions given to the model. It must keep the
  `<|ALLOWED_ACTIONS_INJECT|>` and `<|SERVER_RULES_INJECT|>` placeholders.
- `config/server_rules.md`: the rules used for a server that has none of its own.
- `.env.example`: a template for `.env`.

The model is sent the images, videos and GIFs of messages, up to `ai_settings.max_images`
(default 16) and `ai_settings.max_videos` (default 32) per request; 0 sends none. Set `max_videos`
to 0 for a model that takes no video, and lower `max_images` to your provider's limit. New messages
come before history, which fills the places left over; new places are shared between authors. If a request with media fails, the bot asks
again with the media of new messages only, then their images only, then none, so that one bad file
does not lose the batch. After a timeout, including a 408 or 504 from the provider, it goes straight
to none. A rejected key (401) and a rate limit (429) are not retried.

Restart the bot after editing any of these. An older `app_config.yml` that still has
`generic_server_rules` has it copied into `config/server_rules.md` the first time; after that the key
is ignored.

A channel's guidelines are its topic. For a channel without one, the model is told "No specific
guidelines.". The `generic_channel_guidelines` key and `config/channel_guidelines.md` of older
installs are ignored.

Secrets and overrides come from `.env` or from the environment. A variable already set in the
environment wins over `.env`, and a blank value counts as unset.

| Variable | Required | Purpose |
| --- | --- | --- |
| `DISCORD_BOT_TOKEN` | yes | The bot's token |
| `OPENAI_API_KEY` | yes | The model provider's key |
| `POSTGRES_DB_PASSWORD` | yes | The database password |
| `DB_URL` | no | Overrides `database.url` in the config file |
| `DB_USERNAME` | no | Overrides `database.username` in the config file |
| `LOG_LEVEL` | no | `ERROR`, `WARN`, `INFO` (default), `DEBUG` or `TRACE`, for the bot's own messages. `DEBUG` can include message content |
| `RUST_LOG` | no | A full `tracing` filter; when set it replaces `LOG_LEVEL` |

The database URL may be written as `postgresql://...` or with the `jdbc:` prefix the Java
bot used. The JDBC-only options in that form are ignored.

Logs go to the console and to `logs/latest.log`. The file is rotated daily and older files are
kept compressed.

## Running it with Docker Compose

This starts the bot and a PostgreSQL 18 database. The database keeps its data in the `pgdata`
volume, so an existing install keeps its data.

```bash
cp .env.example .env        # then fill in the three required values
docker compose up -d --build
docker compose logs -f modcord
```

The bot's settings live in the `modcord_config` volume (`/modcord/config` in the container).
Copy a changed file in with `docker compose cp`, for example:

```bash
docker compose cp ./app_config.yml modcord:/modcord/config/app_config.yml
docker compose restart modcord
```

Stop everything with `docker compose down`. `docker compose down -v` also deletes the volumes,
which deletes the database. Do not run it on a server you care about.

## Running it with Cargo (for testing)

Run the bot from the project directory so it finds `.env`, `config/` and `logs/`:

```bash
cp .env.example .env        # fill in the values, ideally for a test bot and test server
cargo run                   # builds a debug build and starts the bot
```

Point `DB_URL` at a database you can throw away. For a quick check that the bot can connect,
log in and register its commands, use `--runtest`:

```bash
cargo run -- --runtest
```

It waits up to 60 seconds for the bot to be ready, keeps it running for 5 seconds, shuts it
down, and exits with code 0. If the bot is not ready in time, it exits with an error.

## Cargo commands

Cargo is Rust's build tool. These are the commands this project uses:

| Command | What it does |
| --- | --- |
| `cargo build` | Compiles the bot into `target/debug/modcord`. Fast to build, slow to run |
| `cargo build --release` | Compiles an optimised binary into `target/release/modcord`. This is what the releases ship |
| `cargo run` | Builds if needed, then runs the bot. Anything after `--` goes to the bot, as in `cargo run -- --runtest` |
| `cargo test` | Runs the unit tests. They need no network, no Docker and no Discord |
| `cargo test -- --include-ignored` | Also runs the tests that need Docker (they start a throwaway PostgreSQL) |
| `cargo fmt` | Formats the code. `cargo fmt --check` only reports differences and is what CI runs |
| `cargo clippy --all-targets -- -D warnings` | Runs the linter over everything, including tests; any warning fails the run |
| `cargo clean` | Deletes `target/`, the build output. It is safe to run at any time |

`--locked` (for example `cargo build --locked`) makes Cargo use exactly the versions in
`Cargo.lock`. CI always does this. Do not run `cargo update` unless you mean to change the
dependencies.

The live model test is off by default. It sends a real request and costs money. It uses the bundled
settings, not your `config/app_config.yml`, and calls W&B Inference unless you set
`MODCORD_LIVE_LLM_BASE_URL` and `MODCORD_LIVE_LLM_MODEL`. For a model that takes video,
`MODCORD_LIVE_LLM_VIDEO=1` also runs the GIF test:

```bash
MODCORD_LIVE_LLM=1 OPENAI_API_KEY=... cargo test --test live_llm -- --include-ignored --nocapture
```

## Commands

Commands are Discord slash commands. Permissions are checked in the bot, and a special user
(listed in the `special_users` table) passes every permission check. The exception is `/mod`,
which still applies the role hierarchy check to special users: it refuses a moderation that the
role order does not allow, whoever asks.

| Command | Who can use it | What it does |
| --- | --- | --- |
| `/mod warn\|timeout\|kick\|ban\|unban` | Any of Moderate Members, Kick Members, Ban Members, or Administrator | Moderate a user by hand |
| `/action list\|user\|get` | Administrator | Browse stored moderation actions |
| `/rollback action` | Administrator | Undo an action by its ID, where Discord allows it |
| `/appeal submit` | Everyone, about their own actions | Appeal an action |
| `/appeal list\|user\|get\|close` | Administrator | Review appeals |
| `/preferences` | Manage Server | Turn AI moderation and each action type on or off, set the rules and audit channels, and more |
| `/setup` | Manage Server | Check that the bot has the permissions and role order it needs |
| `/exclude add\|remove\|list` | Manage Server | Users, roles and channels that moderation leaves alone |
| `/debug refresh-rules\|show-rules\|purge` | Manage Server | Re-read the server rules from the rules channel, show them, or delete and recreate a text channel |
| `/status health\|ping\|uptime\|guilds` | Everyone | Bot health and status |
| `/shutdown` | Special users only | Stop the bot |
| `/help`, `/faq` | Everyone | Help text |

When the bot joins a server, it finds the rules and audit-log channels, creates a private
`modcord-audit-log` channel if the server has none that fits, and posts a welcome message.

## Tests and CI

Tests live in `src/` (unit tests next to the code they test), `tests/database.rs` (the database,
against a PostgreSQL container, so they need Docker) and `tests/live_llm.rs` (the real model,
opt-in).

`.github/workflows/rust.yml` runs these jobs:

- `other-systems` (every push and pull request): builds and runs the unit tests on macOS and
  Windows.
- `checks` (every push, pull request and release): `cargo fmt --check`, clippy, and
  `cargo test --locked -- --include-ignored`.
- `live-llm` (pushes and manual runs): asks the real model. It fails if `OPENAI_API_KEY` is not set.
- `discord-smoke` (pushes and manual runs): starts the real bot with `--runtest`. It uses the
  `DISCORD_BOT_TOKEN` and `OPENAI_API_KEY` secrets. Only one run at a time, because two bots
  would share one gateway session.

The live jobs are skipped when `release.yml` calls `rust.yml`, so a release never contacts the
model or Discord.

## Releases and deployment

The version is the `version` field in `Cargo.toml`.

- A push to `main` with a new version creates the release `v<version>`. The Linux binaries and
  `modcord-<version>-SHA256SUMS` are attached first, then the Docker image `honeyberries/modcord`
  is pushed (the version tag and `latest`, for amd64 and arm64). The binaries are:
  - Linux, static (musl): `x86_64` and `aarch64`
  - macOS: `macos-aarch64` (Apple silicon) and `macos-x86_64` (Intel)
  - Windows: `windows-x86_64.exe`
- The macOS and Windows binaries are built after the release exists and are added to it with
  their own `.sha256` files. They are not needed by the deploy, so a failure there leaves the
  Linux release and the deploy intact; rerun the failed job to add them.
- The macOS and Windows binaries are not code-signed, so both systems warn before running a
  downloaded one. Run a binary from the folder that holds `.env`.
- Each release is deployed to the production VM. The deploy uploads the binary for the VM's
  architecture, the deploy script (`deploy/deploy.sh`) and the launcher (`deploy/run.sh`) to
  `~/Modcord`, then runs the script there. The script stops the old bot, starts the `modcord`
  service and waits up to 90 s for `logs/ready`. The bot creates that file once it has connected
  and registered its commands. The deploy also checks that the bot process (not only the launcher)
  is still alive a few seconds after the file appears.
- The script does everything that can fail (copies of the current version) while the old bot
  still runs. Once the bot is stopped it only renames files, so a full disk cannot leave the bot
  down. If the script is interrupted while the bot is stopped, it starts the service again.
- The bot is found by its command (`./modcord`) and its working directory (`~/Modcord`). If the old
  bot is stuck it is killed after about 30 s by OpenRC, or after 90 s by the script if that fails. If it still runs, nothing is replaced.
- If the health check fails, the deploy rolls back automatically: it stops the new bot, moves the
  previous launcher (`run.sh.previous`) and binary (`modcord.previous`) back into place, starts
  them and waits for `logs/ready` as for a new version. The rollback only returns to the previous
  Rust version; a deploy with no previous version leaves the bot stopped. The log says whether the
  rollback worked.
- The service's `run.sh` restarts the bot if it exits with an error, waiting 10 s and then
  doubling the wait up to 600 s. The wait starts again after a run of more than 10 minutes. If the
  bot exits with status 0 (after `/shutdown`), `run.sh` exits too.
- Nothing is deployed unless the version is new, except for a manual run.
- A second deploy script run on the VM (for example after a dropped SSH session) exits at once,
  changing nothing, while the first holds `~/Modcord/deploy.lock`.
- Two runs never release or deploy at the same time. GitHub keeps one waiting job per group, so a
  run that queues while another waits cancels it. A waiting manual deploy can therefore be
  cancelled by a newer push; run it again once the other run has finished.
- Deploy an existing release by hand: run the `Create Release` workflow with the `version`
  input (for example `4.0.0`, without the `v`). A manual run with a version does not create a
  release. The workflow cannot deploy a Java release (3.x): those releases have only the Java
  jar, so use the manual rollback below instead.

**One-time setup on the VM.** Run this once, so that `sudo rc-service modcord stop` waits for the bot
to exit (TERM, then 30 s, then KILL):

```bash
echo 'retry="TERM/30/KILL/5"' | sudo tee -a /etc/conf.d/modcord
```

Without it OpenRC gives up after about 5 s. With start-stop-daemon the stop then reports a
failure while the bot still runs, so a manual restart is unsafe. The deploy sends TERM itself
and waits, then KILLs.

`.github/workflows/docker.yml` builds the Docker image. `release.yml` calls it to publish the image
of a new version. Otherwise it only builds, without publishing: for a pull request that changes
`Dockerfile`, `.dockerignore`, `build.rs` or the workflow itself, and for manual runs.

## Rolling back to the Java release

The Java release is `v3.12.5`. Rolling back is safe because the database is already at
Liquibase changelog v23, which is the schema the Rust bot uses. The Rust bot adds no schema
changes, so the Java bot still works against the same database.

Rolling back to Java is a manual step. The release workflow cannot redeploy a Java version
(3.x), and its automatic rollback only returns to the previous Rust version.

**On the VM.** The server no longer has Java or the jar. Install Java, download the jar from the
[v3.12.5 release](https://github.com/HoneyBerries/Modcord/releases/tag/v3.12.5), stop the bot with the
steps in [Restarting the service by hand](#restarting-the-service-by-hand), and replace `run.sh`:

```bash
ssh ModcordVPS
cd ~/Modcord
sudo apk add openjdk25-jre-headless
wget -O Modcord.jar https://github.com/HoneyBerries/Modcord/releases/download/v3.12.5/Modcord-3.12.5-all.jar
sudo rc-service modcord stop
# wait for the exit, then:
sudo rc-service modcord zap
cat > run.sh <<'EOF'
#!/bin/sh
cd /home/modcorduser/Modcord
exec java -Xmx512m -XX:+UseG1GC -XX:+ExitOnOutOfMemoryError -DLOG_LEVEL=INFO -jar Modcord.jar
EOF
sudo rc-service modcord start
```

The Java bot never creates `logs/ready`, so check its log instead of the ready file after a start.
Nothing restarts the Java bot if it crashes under this service script: use
`sudo rc-service modcord restart`.

### Restarting the service by hand

Use these steps after a manual stop, after `/shutdown`, or before a manual start. Never run `zap`
while Modcord still runs: `zap` only clears OpenRC's record of the service.

```bash
ssh ModcordVPS
cd ~/Modcord
sudo rc-service modcord stop
# Wait until no Modcord process is left. Stop can return before the bot has exited.
modcord_running() {
  for pid in $(sudo pgrep -f 'modcord|Modcord\.jar|run\.sh' 2>/dev/null); do
    [ "$(sudo readlink /proc/$pid/cwd)" = "$HOME/Modcord" ] && return 0
  done
  return 1
}
while modcord_running; do sleep 1; done
sudo rc-service modcord zap
sudo rc-service modcord start
```

If the bot does not exit after a minute, look at `/var/log/modcord.err` and `~/Modcord/logs/` before
killing anything.

The service script is `/etc/init.d/modcord` on the server. It uses start-stop-daemon, so `/shutdown`
keeps the bot down until the next `restart` or reboot.

After `/shutdown`, `status` reports `crashed` and `start` does nothing. Use
`sudo rc-service modcord restart`.

**With Docker.** Check out the Java tag and rebuild from it:

```bash
git checkout v3.12.5
docker compose up -d --build
```

Going back to the Rust bot later means checking out `main` again. The data stays in the same
volumes.

## Project layout

- `src/main.rs`: start-up and shutdown
- `src/config.rs`: configuration, secrets, and the first-start files
- `src/database/`: PostgreSQL access and the migration takeover
- `src/ai/`: the model call, its input, schema, reply parsing and validation
- `src/moderation/`: the per-server queues, batch building, and carrying out actions
- `src/discord/`: the gateway connection, events, embeds, onboarding and permissions
- `src/commands/`: slash commands and buttons, menus and modals
- `src/tasks.rs`: rules and guidelines refresh, unbans, and data retention
- `deploy/`: the VM deploy script and the bot's launcher
- `migrations/`: the schema, as sqlx migrations generated from the Liquibase changelogs
- `resources/`: the default config and system prompt, compiled into the binary

## Licence

See [LICENSE](LICENSE).
