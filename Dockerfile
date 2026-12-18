# syntax=docker/dockerfile:1.7
#
# Multi-stage build for nagent-server (the voice-less main server, plan
# 1791998742957 — STT/TTS are served by nagent/nagent-voice-service, see
# Dockerfile.voice).
#
# Stage 1 (builder): compile the server in release mode with the `all-agents`
# cargo feature (override with the AGENTS build arg: `none` | `all`). The
# builder runs on BUILDPLATFORM and cross-compiles when TARGETARCH differs.
# Stage 2 (runtime): minimal debian:trixie-slim with the binary + static
# assets, running as a non-root user.
#
# Build:
#   docker build -f Dockerfile -t nagent/nagent-server .
#
# Run (the server refuses to boot without [voice.external] /
# VOICE_EXTERNAL_URL + VOICE_EXTERNAL_SHARED_SECRET):
#   docker run --rm -p 8080:8080 \
#     -e VOICE_EXTERNAL_URL=http://nagent-voice-service:8081 \
#     -e VOICE_EXTERNAL_SHARED_SECRET=... \
#     nagent/nagent-server

# ---- Builder --------------------------------------------------------------
# 1.100 is the workspace toolchain/MSRV, pinned here and in CI
# (.github/workflows/ci.yml). Edition 2024 needs Rust 1.85+ and `sqlx` 0.9
# declares `rust-version = "1.94.0"`, so 1.100 is the binding constraint.
FROM --platform=$BUILDPLATFORM rust:1.100-trixie AS builder

ARG AGENTS=all
ARG BUILDARCH
ARG TARGETARCH

ENV CARGO_TERM_COLOR=never \
    CARGO_HOME=/usr/local/cargo \
    RUST_BACKTRACE=1

RUN apt-get update && apt-get install -y --no-install-recommends \
        libssl-dev \
        pkg-config \
        ca-certificates \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /build

# Cache dependencies separately from sources so a code change does not
# invalidate the dependency build.
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

# The server's own features are addressed by bare name because the server
# is the build target (`-p nagent-server`); cargo silently ignores a
# `package/feature` prefix that matches the target.
# Native targets use the container compiler; cross targets need their own
# linker and sysroot.
RUN set -eux; \
    case "$TARGETARCH" in \
        amd64) \
            RUST_TARGET="x86_64-unknown-linux-gnu"; \
            if [ "$BUILDARCH" = "amd64" ]; then \
                LINKER="cc"; CXX="c++"; AR="ar"; \
            else \
                LINKER="x86_64-linux-gnu-gcc"; CXX="x86_64-linux-gnu-g++"; AR="x86_64-linux-gnu-ar"; \
            fi; \
            export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="$LINKER"; \
            export CC_x86_64_unknown_linux_gnu="$LINKER"; \
            export CXX_x86_64_unknown_linux_gnu="$CXX"; \
            export AR_x86_64_unknown_linux_gnu="$AR"; \
            ;; \
        arm64) \
            RUST_TARGET="aarch64-unknown-linux-gnu"; \
            if [ "$BUILDARCH" = "arm64" ]; then \
                LINKER="cc"; CXX="c++"; AR="ar"; \
            else \
                LINKER="aarch64-linux-gnu-gcc"; CXX="aarch64-linux-gnu-g++"; AR="aarch64-linux-gnu-ar"; \
            fi; \
            export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="$LINKER"; \
            export CC_aarch64_unknown_linux_gnu="$LINKER"; \
            export CXX_aarch64_unknown_linux_gnu="$CXX"; \
            export AR_aarch64_unknown_linux_gnu="$AR"; \
            ;; \
        *) echo "unsupported TARGETARCH=$TARGETARCH" >&2; exit 1 ;; \
    esac; \
    if [ "$BUILDARCH" != "$TARGETARCH" ]; then \
        apt-get update; \
        case "$TARGETARCH" in \
            amd64) \
                apt-get install -y --no-install-recommends \
                    gcc-x86-64-linux-gnu \
                    g++-x86-64-linux-gnu \
                    libc6-dev-amd64-cross; \
                ;; \
            arm64) \
                apt-get install -y --no-install-recommends \
                    gcc-aarch64-linux-gnu \
                    g++-aarch64-linux-gnu \
                    libc6-dev-arm64-cross; \
                ;; \
        esac; \
        rm -rf /var/lib/apt/lists/*; \
    fi; \
    rustup target add "$RUST_TARGET"; \
    case "$AGENTS" in \
        none) FEATURES="" ;; \
        all)  FEATURES="all-agents" ;; \
        *) echo "unknown AGENTS=$AGENTS (expected none|all)" && exit 1 ;; \
    esac; \
    if [ -n "$FEATURES" ]; then \
        cargo build --release --target "$RUST_TARGET" --features "$FEATURES" -p nagent-server; \
    else \
        cargo build --release --target "$RUST_TARGET" -p nagent-server; \
    fi; \
    cp "/build/target/$RUST_TARGET/release/nagent-server" /build/nagent-server

# ---- Runtime --------------------------------------------------------------
FROM --platform=$TARGETPLATFORM debian:trixie-slim AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates \
        libstdc++6 \
        wget \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --create-home --uid 1000 --shell /usr/sbin/nologin nagent

WORKDIR /app
COPY --from=builder /build/nagent-server /usr/local/bin/nagent-server

# [voice.external] is mandatory at boot — supply VOICE_EXTERNAL_URL and
# VOICE_EXTERNAL_SHARED_SECRET (see docs/examples/config.toml.example).
ENV BIND_ADDR=0.0.0.0:8080 \
    RUST_LOG=info,nagent_server=info

EXPOSE 8080
USER nagent:nagent

HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
    CMD wget -qO- http://127.0.0.1:8080/healthz || exit 1

ENTRYPOINT ["/usr/local/bin/nagent-server"]
