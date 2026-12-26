FROM oven/bun:1 AS web
WORKDIR /web
COPY web/package.json web/bun.lock* ./
RUN bun install --frozen-lockfile
COPY web ./
RUN bun run build

FROM rust:1.100-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p kawanan

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
    && useradd -m -d /app kawanan
WORKDIR /app
COPY --from=build /src/target/release/kwn /app/kwn
COPY --from=web /web/dist /app/web/dist
ENV KWN_WEB_DIR=/app/web/dist KWN_DATA_DIR=/app/.kawanan
RUN mkdir -p /app/.kawanan && chown -R kawanan /app
USER kawanan
EXPOSE 8000
CMD ["/app/kwn", "serve", "--host", "0.0.0.0"]
