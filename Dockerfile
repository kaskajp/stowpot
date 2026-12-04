FROM rust:1.98-slim-bookworm AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY migrations ./migrations
COPY docs ./docs
RUN cargo build --locked --release --bins

FROM debian:bookworm-slim
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=build /build/target/release/stowpot /usr/local/bin/stowpot
COPY --from=build /build/target/release/stowpot-bench /usr/local/bin/stowpot-bench
RUN install -d -m 0700 -o 10001 -g 10001 /var/lib/stowpot/assets
USER 10001:10001
EXPOSE 8080
ENTRYPOINT ["stowpot"]
