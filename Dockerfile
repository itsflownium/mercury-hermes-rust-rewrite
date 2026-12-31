# Mercury gateway — multi-stage build.
# Builder: Rust 1.100 toolchain matching the development host.
# Runtime: Debian slim with only the gateway binary and CA roots (for outbound
# provider calls). The HEALTHCHECK uses the gateway's private readiness command.
# The gateway binary runs unprivileged as `mercury` (uid 10001); state lives in
# the /data volume.
FROM rust:1.100-bookworm AS builder
# The vendored Opus build script shells out to cmake.
RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p mercury-gateway \
    && cp target/release/mercury-gateway /usr/local/bin/mercury-gateway

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
RUN groupadd --system mercury \
    && useradd --system --gid mercury --uid 10001 \
        --home-dir /home/mercury --create-home mercury
COPY --from=builder /usr/local/bin/mercury-gateway /usr/local/bin/mercury-gateway

# Env-based bind config (explicit --host/--port/--data-dir flags still win).
# The gateway refuses non-loopback binds without --allow-remote plus TLS
# cert/key flags, so the default stays loopback-only inside the container;
# see docker-compose.yml and crates/gateway/README.md before publishing ports.
ENV MERCURY_GATEWAY_HOST=127.0.0.1 \
    MERCURY_GATEWAY_PORT=8000 \
    MERCURY_DATA_DIR=/data \
    MERCURY_DRAIN_TIMEOUT_SECS=25 \
    HOME=/home/mercury
RUN mkdir -p /data && chown mercury:mercury /data
USER mercury
WORKDIR /data
VOLUME ["/data"]
EXPOSE 8000
# `gateway status` reads the gateway's private readiness snapshot and prints
# JSON. Require state "ready" so draining and degraded profiles fail the probe.
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 \
    CMD mercury-gateway gateway status | grep -q '"state": "ready"' || exit 1
ENTRYPOINT ["mercury-gateway"]
