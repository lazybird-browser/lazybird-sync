FROM rust:1.100-slim AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN cargo build --release --locked

FROM debian:stable-slim
RUN useradd --uid 1000 lazybird && mkdir /data && chown lazybird /data
COPY --from=build /build/target/release/lazybird-sync /usr/local/bin/
USER lazybird
ENV DATABASE=/data/sync.db LISTEN=0.0.0.0:8675
VOLUME /data
EXPOSE 8675
CMD ["lazybird-sync"]
