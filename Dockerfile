FROM rust:1.100-slim@sha256:ad7ede69a91f2774ba938f9beeb7971568f056854f269b7be7b27cfb4d72062e AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN cargo build --release --locked

FROM debian:stable-slim@sha256:09afc6087a444deec19abd798c3329eb75ced50e45e37455e4fe638ef4bc84db
RUN useradd --uid 1000 lazybird && mkdir /data && chown lazybird /data
COPY --from=build /build/target/release/lazybird-sync /usr/local/bin/
USER lazybird
ENV DATABASE=/data/sync.db LISTEN=0.0.0.0:8675
VOLUME /data
EXPOSE 8675
CMD ["lazybird-sync"]
