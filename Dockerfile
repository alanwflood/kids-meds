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
FROM debian:trixie-slim
# CA certificates are needed for HTTPS calls to the Telegram API.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home app \
    && mkdir /data && chown app /data
COPY --from=build /usr/local/bin/kids-meds /usr/local/bin/kids-meds

USER app
ENV PORT=3000 \
    DATABASE_PATH=/data/kids-meds.db
# KID1, KID2, TELEGRAM_BOT_TOKEN and TELEGRAM_CHAT_ID are deliberately not
# set here: pass them at runtime so they never end up in the image.
VOLUME /data
EXPOSE 3000
CMD ["kids-meds"]
