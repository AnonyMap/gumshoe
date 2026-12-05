# Gumshoe container image. Works with `podman build` and `docker build`:
#
#   podman build -t localhost/gumshoe:latest -f Containerfile .
#
# Three stages:
#   1. build wireproxy (userspace WireGuard → SOCKS5) from source
#   2. build gumshoe
#   3. a small Debian runtime with just the two binaries and CA certificates

# ── 1. wireproxy ──────────────────────────────────────────────────────────
# Upstream moved from pufferffish → whyvl → windtf; GitHub redirects old URLs.
# v1.1.3's go.mod requires Go >= 1.26.
FROM docker.io/library/golang:1.26-bookworm AS wireproxy
ARG WIREPROXY_REF=v1.1.3
RUN git clone --depth 1 --branch "${WIREPROXY_REF}" https://github.com/windtf/wireproxy /src \
 && cd /src \
 && CGO_ENABLED=0 go build -trimpath -ldflags="-s -w" -o /out/wireproxy ./cmd/wireproxy

# ── 2. gumshoe ────────────────────────────────────────────────────────────
FROM docker.io/library/rust:1-bookworm AS build
# cmake/clang: needed by aws-lc-rs (rustls' crypto provider) on some arches.
RUN apt-get update && apt-get install -y --no-install-recommends cmake clang \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock rustfmt.toml gumshoe.example.toml ./
COPY hermes ./hermes
COPY src ./src
RUN cargo build --release --locked

# ── 3. runtime ────────────────────────────────────────────────────────────
FROM docker.io/library/debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --user-group --home-dir /data --no-create-home gumshoe \
 && mkdir -p /data && chown gumshoe:gumshoe /data
COPY --from=wireproxy /out/wireproxy /usr/local/bin/wireproxy
COPY --from=build /src/target/release/gumshoe /usr/local/bin/gumshoe

USER 10001:10001
VOLUME ["/data"]
# 8080 = web UI/API/MCP, 8089 = incognito gateway (container network only!)
EXPOSE 8080 8089
ENV GUMSHOE_CONFIG=/data/gumshoe.toml
ENTRYPOINT ["/usr/local/bin/gumshoe"]
CMD ["serve"]
