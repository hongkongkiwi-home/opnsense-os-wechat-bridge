# syntax=docker/dockerfile:1

FROM rust:1.95-bookworm AS builder
WORKDIR /build
COPY daemon/Cargo.toml daemon/Cargo.lock ./
COPY daemon/src ./src
COPY daemon/vendor ./vendor
RUN cargo build --release --locked --bin wechatbridge-daemon

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --home-dir /var/lib/wechat-bridge --create-home wechat \
 && mkdir -p /var/lib/wechat-bridge && chown wechat:wechat /var/lib/wechat-bridge
COPY --from=builder /build/target/release/wechatbridge-daemon /usr/local/bin/wechatbridge-daemon
USER wechat
ENV WECHAT_LISTEN=0.0.0.0:9511 \
    WECHAT_DATA_DIR=/var/lib/wechat-bridge
EXPOSE 9511
VOLUME ["/var/lib/wechat-bridge"]
ENTRYPOINT ["wechatbridge-daemon"]
