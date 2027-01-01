# syntax=docker/dockerfile:1

# ---- Build stage: compile the binary for the target architecture ----
# The compiler runs on the builder's own architecture and cross-compiles for the target, which is
# much faster than emulating the compiler under QEMU.
FROM --platform=$BUILDPLATFORM rust:1-bookworm AS build
ARG TARGETARCH
RUN apt-get update \
    && apt-get install -y --no-install-recommends gcc-aarch64-linux-gnu libc6-dev-arm64-cross \
    && rm -rf /var/lib/apt/lists/*
RUN case "$TARGETARCH" in \
        amd64) echo x86_64-unknown-linux-gnu > /target-triple ;; \
        arm64) echo aarch64-unknown-linux-gnu > /target-triple ;; \
        *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && rustup target add "$(cat /target-triple)"
ENV CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc

WORKDIR /src
# Only what the build reads: migrations and resources are embedded in the binary.
COPY Cargo.toml Cargo.lock build.rs ./
COPY migrations ./migrations
COPY resources ./resources
COPY .env.example ./
COPY src ./src
# The two platforms build at the same time. "private" stops them writing into one cache together,
# which fails with "File exists" while Cargo unpacks crates.
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=private \
    --mount=type=cache,target=/src/target,sharing=private \
    cargo build --release --locked --target "$(cat /target-triple)" \
    && cp "target/$(cat /target-triple)/release/modcord" /modcord

# ---- Runtime stage: slim Debian, CA certificates for the LLM and Discord, non-root ----
FROM debian:bookworm-slim
# The LLM client verifies TLS against the system certificate store.
# The uid/gid are pinned to the ones the Java image (Alpine adduser -S) used, 100:101, so the
# config and logs named volumes of an existing install stay writable after the switch.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 101 modcord \
    && useradd --system --uid 100 --gid modcord --home-dir /modcord --no-create-home modcord

# The bot resolves config/ and logs/ relative to the working directory.
WORKDIR /modcord
COPY --from=build /modcord /modcord/modcord
RUN mkdir -p /modcord/config /modcord/logs && chown -R modcord:modcord /modcord

USER modcord

# Mount a volume at /modcord/config: missing files (app_config.yml, the .md
# texts and .env.example) are written from the defaults compiled into the binary on first start.
VOLUME ["/modcord/config"]

# Secrets (DISCORD_BOT_TOKEN, OPENAI_API_KEY, POSTGRES_DB_PASSWORD) are NOT baked in;
# pass them at runtime (--env-file / compose env_file / secrets manager).
ENTRYPOINT ["/modcord/modcord"]
