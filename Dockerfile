# syntax=docker/dockerfile:1

# ---- build ----
FROM rust:1.100-slim-trixie AS build
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY templates templates
COPY static static
# Cache mounts keep the registry and target dir between builds, so the binary
# is copied out in the same step (the mounted target dir isn't in the layer).
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/app/target \
    cargo build --release --locked \
    && cp target/release/kids-meds /usr/local/bin/kids-meds

# ---- runtime ----
# Follows linuxserver.io conventions: everything persistent lives in /config,
# the app runs as user "abc" whose uid/gid are set from PUID/PGID at startup,
# and TZ / UMASK are honoured.
FROM debian:trixie-slim
# ca-certificates for HTTPS calls to Telegram; tzdata so TZ works.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates tzdata \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 911 abc \
    && useradd --uid 911 --gid abc --home-dir /config --no-create-home --shell /bin/false abc
COPY --from=build /usr/local/bin/kids-meds /usr/local/bin/kids-meds
COPY --chmod=755 docker/entrypoint.sh /entrypoint.sh

# config.toml and the SQLite database live here. A default config.toml is
# written on first start, so nothing secret is baked into the image.
ARG CONFIG_DIR=/config
ENV CONFIG_DIR=${CONFIG_DIR} \
    PUID=911 \
    PGID=911 \
    TZ=Etc/UTC
VOLUME ${CONFIG_DIR}

EXPOSE 3000
ENTRYPOINT ["/entrypoint.sh"]
CMD ["kids-meds"]
