FROM rust:1-slim AS builder

WORKDIR /build
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config libopus-dev cmake && rm -rf /var/lib/apt/lists/*

# Cache dependency compilation
COPY Cargo.toml Cargo.lock* ./
RUN mkdir -p src \
    && printf 'pub fn _stub() {}\n' > src/lib.rs \
    && printf 'fn main() {}\n' > src/main.rs \
    && cargo build --release \
    && rm -rf src

# Build cinder
COPY src ./src
RUN touch src/lib.rs src/main.rs \
    && cargo build --release

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends libopus0 ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system cinder \
    && useradd --system --gid cinder --home-dir /app --shell /usr/sbin/nologin cinder

COPY --from=builder /build/target/release/cinder /usr/local/bin/cinder

WORKDIR /app
USER cinder

EXPOSE 2333

ENTRYPOINT ["cinder"]
CMD ["serve"]
