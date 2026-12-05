---
name: gumshoe-setup
description: Deploy, configure, connect and verify Gumshoe (self-hosted metasearch with AI answers) on this server, including its Hermes containers, reverse proxy domain, WireGuard tunnels and MCP search tools. Use when the user asks to install, update, expose, troubleshoot or connect Gumshoe.
---

# Setting up Gumshoe

Gumshoe is a Rust web app (one container) that searches several engines, answers with a local or cloud LLM, and hands questions to Hermes Agent ("Agent mode"). You are helping the user run it on their own server. The repository has the full documentation; this skill is the order of operations and the checks.

Repository layout you will use:
- `Containerfile` — the image (gumshoe + wireproxy)
- `deploy/setup.sh` — creates `deploy/.env` (random tokens), `deploy/data/gumshoe.toml`, SOUL copies
- `deploy/compose.yaml` — services `gumshoe`, and profiles `searxng`, `hermes`, `incognito`
- `deploy/quadlet/` — systemd (Quadlet) units, the Fedora-native alternative
- `deploy/reverse-proxy/` — Caddy, nginx, Traefik examples
- `deploy/hermes-incognito/config.yaml`, `deploy/hermes-config.snippet.yaml`
- `docs/DEPLOY.md`, `docs/HERMES.md`, `docs/PRIVACY.md`

## Rules for you

- **Never print secrets** (`deploy/.env`, API keys, password hashes, WireGuard private keys) into chat, logs or files other than where they belong. Refer to them by variable name.
- **Ask before** opening firewall ports, changing DNS, mounting a container-engine socket into Gumshoe, or replacing an existing reverse-proxy config. Show the exact change first.
- **Don't edit files the user maintains by hand** (an existing Caddyfile, their main Hermes `config.yaml`) without showing a diff and getting a yes.
- Prefer Podman and Quadlet on Fedora; use whatever engine the user already runs.
- After every step, run its check. Stop and report if a check fails instead of continuing.

## Step 0 — Decide with the user

Ask (one message, with defaults):
1. Engine: Podman compose, Podman Quadlet, or Docker compose? (default: whatever is installed; Quadlet if they want boot-start on Fedora)
2. Domain for the reverse proxy, and which proxy is already running (Caddy/nginx/Traefik/none)?
3. Model endpoint for answers (e.g. `http://host.containers.internal:8081/v1` for llama-server on the host) and model name.
4. Hermes for Agent mode: Gumshoe's own container (A), this/another existing Hermes (B), a dedicated profile (C), and/or the throwaway incognito Hermes (D)? See `docs/HERMES.md`.
5. WireGuard configs to add now? (They can upload them in the UI later.)

## Step 1 — Build and prepare

```sh
cd <repo>
podman build -t localhost/gumshoe:latest -f Containerfile .
deploy/setup.sh
```
Check: `podman image exists localhost/gumshoe:latest && test -f deploy/.env && test -f deploy/data/gumshoe.toml`.

Ask the user to set their password (they type it; you never see it):
```sh
podman run --rm -i localhost/gumshoe:latest hash-password
```
They paste the output into `deploy/.env` as `GUMSHOE_PASSWORD_HASH=`.

## Step 2 — Configure `deploy/data/gumshoe.toml`

Edit only what Step 0 decided:
- `[server] public_url = "https://<domain>"`
- the first `[[providers]]` entry: `base_url`, `model`, `local = true` for on-box models
- `[gateway] direct_hosts` must contain the model's `host:port` if the incognito Hermes is used
- `[[engines]]`: enable `searxng` if that profile will run; Brave only with `BRAVE_API_KEY` in `.env`
- remove `[[hermes]]` entries for options the user did not choose

Check: `podman run --rm -v ./deploy/data:/data:Z localhost/gumshoe:latest check-config` prints `OK:`.

## Step 3 — Start

Compose:
```sh
cd deploy && podman compose [--profile searxng] [--profile hermes] [--profile incognito] up -d
```
Quadlet: follow `deploy/quadlet/README.md`.

Checks:
```sh
curl -fsS http://127.0.0.1:8080/healthz            # → ok
podman logs gumshoe 2>&1 | tail -20                 # no ERROR lines; "listening on"
```
If the incognito profile runs, the log must say `incognito gateway listening`. If it says `gateway NOT started`, `GUMSHOE_GATEWAY_TOKEN` is missing from `.env`.

## Step 4 — Hermes

Follow the chosen option in `docs/HERMES.md`. In short:
- **A (own container):** `podman compose run --rm hermes setup` (interactive: the user picks a provider), then merge `deploy/hermes-config.snippet.yaml` into `deploy/hermes-data/config.yaml`, `podman compose restart hermes`.
- **B (existing Hermes):** in that Hermes's `.env`: `API_SERVER_ENABLED=true`, `API_SERVER_HOST=0.0.0.0`, `API_SERVER_KEY=<new token>`; merge the MCP snippet with Gumshoe's reachable URL and `GUMSHOE_MCP_TOKEN`; restart `hermes gateway`; add a `[[hermes]]` entry with `soul_mode = "system"`.
- **C (profile):** `hermes profile create gumshoe`, set its `.env` (own port or multiplexed `/p/gumshoe/`), same MCP snippet.
- **D (incognito):** `podman compose --profile incognito up -d`; edit `deploy/hermes-incognito/config.yaml` so `providers.llamacpp.base_url` and `model` match the user's model.

Checks:
- Settings → Status in the UI lists each Hermes as healthy (Gumshoe polls `<base_url origin>/health`). With `auth.mode = "none"` the same data is at `curl -fsS http://127.0.0.1:8080/api/status`. Then run one Agent-mode search in the UI and confirm the steps panel shows `gumshoe / web_search`.

## Step 5 — Reverse proxy and domain

Use the matching file in `deploy/reverse-proxy/`, replacing `search.example.com`. Requirements: no buffering for `/api/answer`, long read timeout, `/mcp` blocked, preferably no query strings in access logs.

Checks:
```sh
curl -fsSI https://<domain>/healthz                 # 200 over HTTPS
curl -s -o /dev/null -w '%{http_code}\n' -X POST https://<domain>/mcp   # 404 (blocked)
```

## Step 6 — Tunnels (optional)

The user uploads WireGuard configs in Settings → Tunnels (keeps private keys out of chat). If they want you to do it from a file on disk:
```sh
install -m 600 <their.conf> deploy/data/tunnels/<name>.conf
```
then add `[[tunnels]] name = "<name>" kind = "wireguard" config_file = "tunnels/<name>.conf"` and restart Gumshoe. Check with Settings → Tunnels → Test (shows the exit IP; it must differ from `curl -s https://api.ipify.org`).

## Step 7 — Final verification

Report to the user, with pass/fail for each:
1. Demo-free search works in Results mode (engines answer; note any engine errors shown under Results).
2. Quick answer streams with numbered citations.
3. Agent mode shows tool steps (if Hermes configured).
4. Incognito: a search leaves the URL at `/incognito`, and History does not list it.
5. Incognito agent (if D): the answer arrives, and Settings → Status shows the gateway `closed` again afterwards.
6. HTTPS domain works; `/mcp` is 404 from outside.

## Updating later

```sh
cd <repo> && git pull && podman build -t localhost/gumshoe:latest -f Containerfile . && cd deploy && podman compose up -d
```
Quadlet: `systemctl --user restart gumshoe`.
