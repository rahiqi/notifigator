# syntax=docker/dockerfile:1

FROM oven/bun:1.4.5 AS eitaa-builder
WORKDIR /build
COPY connectors/eitaa/package.json connectors/eitaa/bun.lock ./
RUN bun install --frozen-lockfile --ignore-scripts
ADD --checksum=sha256:fb8a58847fb980f021bd2b4a945b2c4ea8aa13634baac811a3db2db5dff30cfd https://codeload.github.com/ghaemifard/EitaaBun/tar.gz/7c03eaf0c8de5d81822441a179413e5ea18e8db2 /tmp/eitaabun.tgz
RUN mkdir /build/upstream && tar -xzf /tmp/eitaabun.tgz -C /build/upstream --strip-components=1
COPY connectors/eitaa/ ./
RUN EITAABUN_SOURCE=/build/upstream bun build.ts

# Stage 1: Build Leptos WASM UI + Unified notifigator-node Server Binary
FROM rust:1-bookworm AS builder
WORKDIR /workspace
ENV CARGO_HTTP_MULTIPLEXING=false

RUN rustup target add wasm32-unknown-unknown \
    && curl -fsSL https://github.com/trunk-rs/trunk/releases/latest/download/trunk-x86_64-unknown-linux-gnu.tar.gz \
       | tar -xz -C /usr/local/bin trunk

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY apps ./apps

# Build unified server binary (runs hub, agent, or hub,agent)
RUN cargo build --release -p notifigator-node

# Build Leptos CSR WASM bundle so the Hub can also serve the Web UI directly
WORKDIR /workspace/apps/client/ui
RUN trunk build --release

# Stage 2: Minimal Debian Runtime Image
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY --from=builder /workspace/target/release/notifigator-node /usr/local/bin/notifigator-node
COPY --from=builder /workspace/apps/client/ui/dist /app/ui
COPY --from=eitaa-builder /usr/local/bin/bun /usr/local/bin/bun
COPY --from=eitaa-builder /build/dist/worker.js /app/eitaa/worker.js

ENV NODE_ID=master-node \
    NODE_ROLES=hub,agent \
    BIND_ADDR=0.0.0.0:8080 \
    DATA_DIR=/data \
    STATIC_UI_DIR=/app/ui

VOLUME ["/data"]
EXPOSE 8080

HEALTHCHECK --interval=30s --timeout=5s --retries=3 \
  CMD curl -fsS http://127.0.0.1:8080/health || exit 1

ENTRYPOINT ["notifigator-node"]
