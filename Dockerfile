# Build the monitor-only Rust engine in a reproducible Linux environment.
FROM rust:1-bookworm AS builder
WORKDIR /build

COPY Cargo.toml Cargo.lock ./
COPY src ./src

RUN cargo build --release --locked --bin arb_engine

# Runtime image contains only the compiled engine and CA certificates.
FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 arb \
    && useradd --uid 10001 --gid arb --no-create-home --shell /usr/sbin/nologin arb

WORKDIR /app
COPY --from=builder /build/target/release/arb_engine /usr/local/bin/arb_engine

ENV ARB_DATA_DIR=/app
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/arb_engine"]
