# syntax=docker/dockerfile:1
FROM rust:1-trixie AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src/ src/
COPY assets/ assets/
RUN cargo build --locked --release && cp target/release/openscholartool /openscholartool

FROM debian:trixie-slim AS runtime
LABEL org.opencontainers.image.title="OpenScholarTool" \
      org.opencontainers.image.source="https://github.com/kenvix/OpenScholarTool"
RUN mkdir /data && chown 65532:65532 /data
COPY --from=builder /openscholartool /usr/local/bin/openscholartool
ENV HOME=/data SG_CONTAINER=true SG_LISTEN_HTTP=0.0.0.0:7899 SG_LISTEN_SOCKS=0.0.0.0:1080 SG_DOMAINS_FILE=/data/domains.txt
USER 65532:65532
EXPOSE 7899 1080
ENTRYPOINT ["/usr/local/bin/openscholartool"]
CMD ["serve"]
