# syntax=docker/dockerfile:1
FROM rust:1-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY docs ./docs
COPY SKILL.md README.md LICENSE ./
# Build only the server binary; examples and tests are not needed in the image.
RUN cargo build --release --locked --bin trends-mcp

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home --home-dir /home/trends trends \
    && mkdir -p /data && chown trends:trends /data
COPY --from=builder /src/target/release/trends-mcp /usr/local/bin/trends-mcp
USER trends
ENV TRENDS_DATA_DIR=/data
ENV TRENDS_LOG_LEVEL=warn
VOLUME ["/data"]
# 8787 is only used when running with: trends-mcp serve --http
EXPOSE 8787
ENTRYPOINT ["trends-mcp"]
