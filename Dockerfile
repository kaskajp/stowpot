FROM rust:1.98-slim-bookworm AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
COPY migrations ./migrations
COPY docs ./docs
RUN cargo build --locked --release --bins

FROM debian:bookworm-slim AS scanner
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates clamav-daemon clamav-freshclam clamdscan \
    && rm -rf /var/lib/apt/lists/*
COPY ops/clamd.conf ops/freshclam.conf /etc/clamav/
COPY --chmod=755 ops/clamd-start /usr/local/bin/stowpot-clamd
USER clamav
ENTRYPOINT ["/usr/local/bin/stowpot-clamd"]

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends \
        curl ffmpeg libimage-exiftool-perl libvips-tools poppler-utils tesseract-ocr tesseract-ocr-eng \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=build /build/target/release/stowpot /usr/local/bin/stowpot
COPY --from=build /build/target/release/stowpot-bench /usr/local/bin/stowpot-bench
COPY --from=build /build/target/release/stowpot-import /usr/local/bin/stowpot-import
RUN install -d -m 0700 -o 10001 -g 10001 /var/lib/stowpot/assets
USER 10001:10001
EXPOSE 8080
ENTRYPOINT ["stowpot"]
