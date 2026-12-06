# Deploying Gumshoe

The short version is [INSTALL.md](../INSTALL.md): one `./install.sh` command, then `gumshoe doctor`. This page explains the pieces and the options around it. Fedora with rootless Podman is the reference setup; Docker works with the same files.

## Try the demo first

No configuration, no network, mock engine, model and agent:

```sh
podman build -t localhost/gumshoe:latest -f Containerfile .
podman run --rm -p 127.0.0.1:8080:8080 localhost/gumshoe:latest serve --demo
```

Or without containers: `cargo run --release -- serve --demo --bind 127.0.0.1:8080`.

## What install.sh sets up

```
deploy/
  .env                     secrets: MCP/gateway tokens, Hermes API keys, password hash (mode 600)
  compose.yaml             gumshoe + gumshoe-hermes + gumshoe-hermes-incognito (+ searxng profile)
  data/                    mounted at /data in the gumshoe container
    gumshoe.toml           all settings (the Settings page edits this file)
    gumshoe.db             history + saved answers
    SOUL.md                your customised SOUL, if any
    tunnels/               uploaded WireGuard configs (0600)
    hermes-seed/           generated Hermes config for gumshoe-hermes
    hermes-seed-incognito/ generated Hermes config for the incognito instance
```

Rerun `./install.sh` with new flags to change the model, password, port or public URL. Everything else is in the Settings page.

## Your model

Gumshoe and its Hermes need an OpenAI-compatible endpoint. With llama.cpp on the host:

```sh
llama-server -m /models/your-model.gguf --host 0.0.0.0 --port 8081 -ngl 99 -c 16384 --jinja
```

`--jinja` enables tool calling, which Agent mode needs. Containers reach the host as `host.containers.internal`. If a container can't connect, check that the server listens on `0.0.0.0`, then firewalld. `gumshoe doctor` tests this. Opening the port with `firewall-cmd --add-port=8081/tcp` also exposes it to your LAN, so restrict it to a zone or source if that matters.

On a box where the GPU shares system memory (like a BC-250), leave room for the context window and for Deep dive summaries. Set `ai.summary_concurrency = 1` if the model struggles with two at once.

## Reverse proxy and domain

Point a DNS name at the server and use one of:

- **Caddy** (automatic HTTPS): `deploy/reverse-proxy/Caddyfile`
- **nginx**: `deploy/reverse-proxy/nginx.conf`
- **Traefik**: labels in `deploy/reverse-proxy/traefik-labels.yaml`

What every proxy config must do:

1. **Not buffer** `/api/answer` (Server-Sent Events). Caddy: `flush_interval -1`. nginx: `proxy_buffering off` (Gumshoe also sends `X-Accel-Buffering: no`). Traefik streams by default.
2. **Allow long requests**: agent runs can take minutes.
3. **Block `/mcp`** from outside.
4. Preferably **not log query strings**. Normal-mode `/search?q=` URLs contain the search; incognito never puts queries in URLs.

Then run `./install.sh --public-url https://search.example.com`, so cookies get the `Secure` flag and the browser search-engine integration uses the right address. For a LAN-only name without public DNS, use Caddy's `tls internal`.

### Single sign-on

Set `[auth] mode = "proxy"` (or `--auth proxy` via `gumshoe init-config`) and let Authelia/Authentik authenticate with forward-auth. Gumshoe then requires the `Remote-User` header on every request, so make sure Gumshoe is only reachable through the proxy.

### Guest mode (search without a password)

Run `./install.sh --password '...' --guests`, or turn on Settings → Privacy → Guests. Anyone who reaches Gumshoe can then search and read answers without signing in, and that is all they can do:

| Guests can | Guests can't |
|---|---|
| Search in the modes you allow (Settings → Privacy → Guests) | Open Settings, or read or change any setting |
| Use incognito and pick a route you set up | Change SOUL.md, Hermes, models, engines or tunnels |
| See the AI status light | See history or saved answers, or save answers |
| | Choose a different AI than the one you picked |

Their searches are never recorded. Whoever signs in with the password is the admin and has everything. The server enforces this with an allowlist (`src/auth.rs`), so anything new is admin-only by default.

Hermes can't be reprogrammed by a guest through a chat either: Gumshoe's Hermes has no file, terminal, memory or skills tools (only Gumshoe's `web_search` and `fetch_page`), so a conversation can't change its files, instructions or what it remembers.

Guest mode needs a login for the admin, so it doesn't combine with `--no-password`.

## Add it to your browser

Use the browser's "add search engine" option (Gumshoe advertises OpenSearch), or add `https://search.example.com/search?q=%s`. For private windows, bookmark `/incognito`.

## Tunnels (WireGuard)

Settings → Tunnels: paste or upload a WireGuard `.conf` from your VPN provider, then click **Test** to see the exit IP. Pick a tunnel per search in the Route menu, or set defaults under Settings → Privacy. `incognito.require_tunnel = true` refuses incognito searches without one.

## systemd instead of compose

See `deploy/quadlet/README.md` for Quadlet units.

## Upgrading

```sh
git pull && ./install.sh
```

## Backups

Back up `deploy/.env` and `deploy/data/`. Tunnel configs contain private keys, so treat backups accordingly. The Hermes home volume (`gumshoe-hermes-home`) holds nothing you need: its config is regenerated from Gumshoe.
