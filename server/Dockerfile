# syntax=docker/dockerfile:1
#
# Multi-stage build:
#   1. rust:1-slim-bookworm compiles the standalone crate (its own Cargo.lock and
#      target/ directory — never built from the app repository root);
#   2. debian:bookworm-slim runs the result as a non-root user with only /data
#      and /keys writable.
#
# The runtime image needs no shell, curl, or TLS tooling: the healthcheck is a
# subcommand of the binary itself, and TLS is terminated by Caddy.

FROM rust:1-slim-bookworm AS build
WORKDIR /src
ENV CARGO_TERM_COLOR=never

# Compile third-party dependencies first so source edits do not rebuild them.
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src \
    && printf 'pub fn placeholder() {}\n' > src/lib.rs \
    && printf 'fn main() {}\n' > src/main.rs \
    && cargo build --release --locked \
    && rm -rf src

COPY src ./src
RUN cargo build --release --locked

FROM debian:bookworm-slim AS runtime
RUN groupadd --system --gid 10001 license \
    && useradd --system --uid 10001 --gid license --no-create-home \
       --shell /usr/sbin/nologin license

COPY --from=build /src/target/release/supercopy-license /usr/local/bin/supercopy-license

# Non-root, no writable paths outside the two volumes.
USER 10001:10001
ENV LICENSE_LISTEN=0.0.0.0:8080 \
    LICENSE_DATA_DIR=/data \
    LICENSE_KEY_DIR=/keys \
    LICENSE_LOG_LEVEL=info

VOLUME ["/data", "/keys"]
EXPOSE 8080

# Pure-HTTP probe against /healthz; exits non-zero when the store or a signing
# key is missing.
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD ["supercopy-license", "healthcheck"]

ENTRYPOINT ["supercopy-license"]
CMD ["serve"]
