FROM rust:1.100-slim AS build
RUN apt-get update && apt-get install -y --no-install-recommends gcc libc6-dev
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN cargo build --release --locked

FROM debian:stable-slim
RUN useradd --uid 1000 sync && mkdir /data && chown sync /data
COPY --from=build /build/target/release/lazybird-sync /usr/local/bin/
USER sync
ENV DATABASE=/data/sync.db LISTEN=0.0.0.0:8675
VOLUME /data
EXPOSE 8675
CMD ["lazybird-sync"]
