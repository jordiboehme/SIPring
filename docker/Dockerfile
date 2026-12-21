# Build stage: runs on the machine that builds and compiles for the target.
# So no emulation is needed. The linker comes with Rust, there is no C code.
FROM --platform=$BUILDPLATFORM rust:1.100.0-slim AS builder

ARG TARGETARCH
WORKDIR /src
COPY . .
RUN case "$TARGETARCH" in \
        amd64) target=x86_64-unknown-linux-musl ;; \
        arm64) target=aarch64-unknown-linux-musl ;; \
        arm) target=armv7-unknown-linux-musleabihf ;; \
        *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && rustup target add "$target" \
    && RUSTFLAGS="-Clinker=rust-lld" cargo build --release --locked --target "$target" \
    && cp "target/$target/release/sipring" /sipring

# Final stage: only the program, no shell and no package manager.
# It runs as root like the images before 0.4.0, because the data directories
# of existing installations belong to root.
FROM gcr.io/distroless/static-debian13

COPY --from=builder /sipring /usr/local/bin/sipring

# Creates the data directory
WORKDIR /data
WORKDIR /

ENV SIPRING_DATA_DIR=/data
ENV SIPRING_LOG_LEVEL=INFO

# 8080: HTTP API (change it with SIPRING_PORT)
# 5062: SIP UDP (needs host networking or proper port mapping)
EXPOSE 8080
EXPOSE 5062/udp

HEALTHCHECK --interval=30s --timeout=10s --start-period=5s --retries=3 \
    CMD ["/usr/local/bin/sipring", "healthcheck"]

ENTRYPOINT ["/usr/local/bin/sipring"]
