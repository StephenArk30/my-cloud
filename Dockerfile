FROM node:22-bookworm-slim AS web-build
RUN corepack enable
WORKDIR /app
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
COPY web/package.json web/package.json
RUN pnpm install --frozen-lockfile
COPY web ./web
RUN pnpm --filter web build

FROM rust:1.96-bookworm AS backend-build
WORKDIR /app
ENV SQLX_OFFLINE=true
COPY Cargo.toml Cargo.lock ./
COPY backend/Cargo.toml backend/Cargo.toml
COPY backend/src backend/src
COPY backend/migrations backend/migrations
COPY .sqlx .sqlx
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/app/target \
    cargo build --release --workspace \
    && cp /app/target/release/my-cloud-backend /usr/local/bin/my-cloud-backend

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 10001 mycloud
WORKDIR /app
COPY --from=backend-build /usr/local/bin/my-cloud-backend /usr/local/bin/my-cloud-backend
COPY --from=web-build /app/web/dist /app/web/dist
ENV WEB_DIST=/app/web/dist \
    DATA_DIR=/data/blobs \
    BIND_ADDR=0.0.0.0:8080
RUN mkdir -p /data/blobs && chown -R mycloud:mycloud /data /app
USER mycloud
VOLUME ["/data"]
EXPOSE 8080
HEALTHCHECK --interval=10s --timeout=3s --retries=12 \
  CMD curl --fail --silent http://127.0.0.1:8080/health/ready || exit 1
ENTRYPOINT ["/usr/local/bin/my-cloud-backend"]
