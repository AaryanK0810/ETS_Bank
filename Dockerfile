FROM rust:1.83-slim AS builder
WORKDIR /app

COPY Cargo.toml ./
COPY crates ./crates

RUN cargo build --release -p ets2-bank-server

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /data

COPY --from=builder /app/target/release/ets2-bank-server /usr/local/bin/ets2-bank-server

ENV HOST=0.0.0.0
ENV PORT=8787
ENV DB_PATH=/data/ets2-bank.db

EXPOSE 8787
ENTRYPOINT ["/usr/local/bin/ets2-bank-server"]
