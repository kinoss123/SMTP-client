# syntax=docker/dockerfile:1

FROM rust:1.90-bookworm AS build
WORKDIR /app

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/app/target \
    cargo build --release --locked -p web-server -p worker -p mock-smtp \
    && mkdir -p /out \
    && cp target/release/web-server target/release/worker target/release/mock-smtp /out/

FROM debian:bookworm-slim

RUN useradd --system --uid 10001 --user-group --create-home smtp \
    && mkdir -p /data \
    && chown smtp:smtp /data

WORKDIR /app
COPY --from=build /out/web-server /out/worker /out/mock-smtp /app/

USER smtp
ENV DATABASE_URL="sqlite:///data/smtp_client.db?mode=rwc"
EXPOSE 8080
CMD ["/app/web-server"]
