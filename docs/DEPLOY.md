# Deploying Gumshoe

This guide targets a Fedora server with Podman (rootless), which is what Gumshoe is developed against. Docker works with the same files.

## 0. Try the demo first

No configuration, no network access, mock engine/model/agent:

```sh
podman build -t localhost/gumshoe:latest -f Containerfile .
podman run --rm -p 127.0.0.1:8080:8080 localhost/gumshoe:latest serve --demo
# open http://localhost:8080
```

Or without containers: `cargo run --release -- serve --demo --bind 127.0.0.1:8080`.

## 1. Prepare

```sh
git clone https://github.com/AnonyMap/gumshoe && cd gumshoe
deploy/setup.sh
```

`setup.sh` creates `deploy/.env` with random tokens, `deploy/data/gumshoe.toml` from the example, SOUL.md copies for the Hermes containers, and SearXNG settings. It never overwrites existing files.

Set a login password:

```sh
podman build -t localhost/gumshoe:latest -f Containerfile .
podman run --rm -i localhost/gumshoe:latest hash-password
# paste the $argon2id$... line into deploy/.env as GUMSHOE_PASSWORD_HASH=...
```

## 2. Point it at your model

Gumshoe needs an OpenAI-compatible endpoint for Quick answer and Deep dive. With llama.cpp on the host:

```sh
llama-server -m /models/your-model.gguf --host 0.0.0.0 --port 8081 -ngl 99 -c 16384
```

Containers reach the host as `host.containers.internal` (Podman; the compose file adds it for Docker), and the example config already uses `http://host.containers.internal:8081/v1`. If a container can't connect, check that `llama-server` listens on `0.0.0.0` rather than `127.0.0.1`, then check firewalld. Test from inside the container network with `podman run --rm --network gumshoe_frontend docker.io/curlimages/curl -s http://host.containers.internal:8081/v1/models` (compose names the network `gumshoe_frontend`; the Quadlet units call it `gumshoe`). Opening the port with `firewall-cmd --add-port=8081/tcp` also exposes it to your LAN, so restrict it to a zone or source if that matters.

On a BC-250 (or any box where the GPU shares system memory) keep the model small enough to leave memory for the context window and for two summaries at once, or set `ai.summary_concurrency = 1`.

Edit `deploy/data/gumshoe.toml`: `server.public_url`, the `[[providers]]` model name, and which `[[engines]]` are enabled. Every field is documented in `gumshoe.example.toml`.

## 3. Start

```sh
cd deploy
podman compose up -d                                   # Gumshoe only
podman compose --profile searxng up -d                 # + SearXNG engine (enable it in the config)
podman compose --profile hermes --profile incognito up -d   # + Agent mode (see docs/HERMES.md)
podman compose logs -f gumshoe
```

Gumshoe listens on `127.0.0.1:8080` on the host. For systemd-managed services instead of compose, see `deploy/quadlet/README.md`.

## 4. Reverse proxy and domain

Point a DNS name (e.g. `search.example.com`) at the server and use one of:

- **Caddy** (automatic HTTPS): `deploy/reverse-proxy/Caddyfile`
- **nginx**: `deploy/reverse-proxy/nginx.conf`
- **Traefik**: labels in `deploy/reverse-proxy/traefik-labels.yaml`

What every proxy config must do:

1. **Not buffer** `/api/answer` (Server-Sent Events). Caddy: `flush_interval -1`. nginx: `proxy_buffering off` (Gumshoe also sends `X-Accel-Buffering: no`). Traefik streams by default.
2. **Allow long requests**: agent runs can take minutes (`proxy_read_timeout 900s` in nginx).
3. **Block `/mcp`** from outside. Hermes reaches it on the container network.
4. Preferably **not log query strings**. Normal-mode `/search?q=` URLs contain the search; incognito never puts queries in URLs.

Then set `server.public_url = "https://search.example.com"` so login cookies get the `Secure` flag and the browser search-engine integration uses the right address.

For a LAN-only name without public DNS, use Caddy's `tls internal` or a DNS-challenge certificate.

### Single sign-on

Set `[auth] mode = "proxy"` and let Authelia/Authentik authenticate via forward-auth. Gumshoe then requires the `Remote-User` header (configurable as `proxy_user_header`) on every request. Make sure Gumshoe is only reachable through the proxy, otherwise anyone can send that header.

## 5. Add it to your browser

Visit Gumshoe and use the browser's "add search engine" option (it advertises OpenSearch), or add a custom engine with `https://search.example.com/search?q=%s`. For private windows, bookmark `https://search.example.com/incognito`.

## 6. Tunnels (WireGuard)

Settings → Tunnels → paste or upload a WireGuard `.conf` from your VPN provider, then **Test** to see the public IP. Configs are stored with mode 0600 in `data/tunnels/`. Unsupported wg-quick lines (`PostUp`, `Table`, ...) are dropped and listed. Make sure the config has a `DNS =` line, or hostname lookups through the tunnel may fail.

Pick a tunnel per search in the Route menu, set a default for normal mode, and/or for incognito (Settings → Privacy). `incognito.require_tunnel = true` refuses incognito searches without one.

## Upgrading

```sh
git pull
podman compose build && podman compose up -d
```

Config and data live in `deploy/data/`; the image is stateless.

## Backups

`deploy/data/` holds the config, `gumshoe.db` (history, saved answers), your SOUL.md and tunnel configs (private keys — treat backups accordingly).
