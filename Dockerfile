# syntax=docker/dockerfile:1

# Tierbend Docker deployment image (headless: tierbend serve)
# Default port: 17523; data lives in /data (config.yaml, tierbend.db, .tierbend/).

ARG RUST_IMAGE=rust:1-bookworm
ARG RUNTIME_IMAGE=debian:bookworm-slim

# ---------- build stage ----------
FROM ${RUST_IMAGE} AS builder

ARG APP_UID=10001
ARG APP_GID=10001

WORKDIR /build

ENV CARGO_NET_RETRY=5
ENV CARGO_REGISTRIES_CRATES_IO_PROTOCOL=sparse
ENV CARGO_BUILD_JOBS=2

COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
COPY web ./web
COPY agents ./agents
COPY assets ./assets
COPY presets.yaml ./presets.yaml

# CLI/library build only (no Tauri desktop dependencies)
RUN cargo build --release --no-default-features --locked \
    && mkdir -p /out \
    && cp target/release/tierbend /out/tierbend \
    && cp -r agents /out/agents \
    && cp presets.yaml /out/presets.yaml

# ---------- runtime stage ----------
FROM ${RUNTIME_IMAGE} AS runtime

ARG APP_UID=10001
ARG APP_GID=10001

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl gosu tzdata \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid ${APP_GID} tierbend \
    && useradd --uid ${APP_UID} --gid ${APP_GID} --home-dir /data --shell /usr/sbin/nologin tierbend \
    && mkdir -p /data /app

WORKDIR /app

COPY --from=builder /out/tierbend /app/tierbend
COPY --from=builder /out/agents /app/agents
COPY --from=builder /out/presets.yaml /app/presets.yaml
COPY docker/config.yaml /app/config.default.yaml
COPY docker/entrypoint.sh /app/entrypoint.sh
RUN chmod 0644 /app/config.default.yaml && chmod 0755 /app/entrypoint.sh

ENV HOME=/data \
    TZ=UTC \
    TIERBEND_DATA_DIR=/data

VOLUME ["/data"]
EXPOSE 17523

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:17523/healthz >/dev/null || exit 1

ENTRYPOINT ["/app/entrypoint.sh"]
CMD ["serve", "--config", "/data/config.yaml"]
