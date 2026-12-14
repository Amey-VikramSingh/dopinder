# One small server running two things:
#  - the coding coach: Telegram bot, daily schedules, usage numbers to GitHub
#  - the front-desk demo: a public chat page (the live link)
# Data (projects, per-person logs) lives on a Fly volume mounted at /data.

FROM rust:1-slim-bookworm AS build
RUN apt-get update \
 && apt-get install -y --no-install-recommends pkg-config libssl-dev \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN cargo build --release -p agentkit

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates libssl3 git tzdata bash \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/agentkit /usr/local/bin/agentkit
COPY deploy/entrypoint.sh /usr/local/bin/entrypoint.sh
RUN chmod +x /usr/local/bin/entrypoint.sh
# Schedules (08:00, 18:00...) are in this time zone.
ENV TZ=Asia/Kolkata \
    DATA_DIR=/data
EXPOSE 8080
CMD ["/usr/local/bin/entrypoint.sh"]
