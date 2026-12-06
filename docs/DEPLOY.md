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

### The password

By default Gumshoe opens straight to search and nobody needs a password to use it: search, answers, incognito, history and saved answers all just work. The password only unlocks **Settings**. Click Settings, enter it, make your change, and close the panel; Settings lock again (and after `unlock_minutes` at most).

Without the password nobody can:

- read or change settings, models, engines or tunnels;
- edit SOUL.md or anything about Hermes;
- run the full check;
- pick a different AI than the one you chose.

The server enforces this with an allowlist (`src/auth.rs`), so anything new is locked by default. Hermes can't be reprogrammed through a chat either: Gumshoe's Hermes only has Gumshoe's `web_search` and `fetch_page` tools, with no file, terminal, memory or skills tools.

Options (Settings → Privacy → Password, or `[auth]` in `gumshoe.toml`):

| Setting | Default | |
|---|---|---|
| The password protects | Only settings | **Everything** = sign in before searching (`./install.sh --lock-everything`). |
| Without it, people can use | all modes | Untick Deep dive / Agent to save GPU time. |
| History and saved answers without it | on | Turn off when other people use your Gumshoe: their searches then aren't recorded, and they can't see yours. |
| Settings stay unlocked for | 30 min | |

`--no-password` removes the lock entirely: then anyone who can reach the page can change settings.

### "Permission denied" when saving settings

That is the file system, not the password: Gumshoe (uid 10001 in its container) can't write its data directory. On the host, in the gumshoe folder:

```sh
git pull && ./install.sh
```

It gives `deploy/data` to uid 10001 from inside a container of your engine, so the uid mapping matches the real Gumshoe container (a plain `chown` on the host is wrong for rootless Podman and rootless Docker). By hand:

```sh
podman run --rm --user 0 --entrypoint chown -v "$PWD/deploy/data:/data:z" localhost/gumshoe:latest -R 10001:10001 /data
```

(`docker` instead of `podman` if you use Docker), then restart the `gumshoe` container. With Quadlet, make sure `gumshoe.container` has no `UserNS=keep-id` line (older copies did). `gumshoe doctor` shows the same check as "data directory".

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
