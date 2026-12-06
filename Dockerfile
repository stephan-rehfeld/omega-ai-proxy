# Image des Omega AI Proxy (ohne Agent und ohne Engines; siehe docker/compose.yml).
#   docker build -t omega-proxy .
# Gebaut wird für die Architektur des bauenden Rechners; das CI baut amd64 und arm64 je auf
# einem eigenen Runner (.github/workflows/release.yml).

FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
# Abhängigkeiten und Zwischenstände bleiben zwischen Builds im Cache von BuildKit
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p omega-proxy \
 && cp target/release/omega-proxy /usr/local/bin/omega-proxy

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 990 --user-group --home-dir /var/lib/omega omega \
 && install -d -o omega -g omega -m 0750 /etc/omega /var/lib/omega
COPY --from=build /usr/local/bin/omega-proxy /usr/bin/omega-proxy
COPY docker/entrypoint.sh /usr/local/bin/entrypoint.sh
COPY LICENSE /usr/share/doc/omega-proxy/LICENSE
USER omega
WORKDIR /var/lib/omega
VOLUME ["/etc/omega", "/var/lib/omega"]
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
CMD ["omega-proxy", "-c", "/etc/omega/config.toml", "serve"]
