# Installing Gumshoe (instructions for a person or an AI sysadmin agent)

You were probably given this repository link and asked to install Gumshoe. These steps take a fresh Linux server (Fedora with Podman is the reference) to a running, verified Gumshoe with its own Hermes Agent. Follow them in order, run each check, and stop and report if a check fails.

## Rules for agents

- Do not print secrets (`deploy/.env`, the password, API keys, WireGuard keys) in chat or logs.
- Ask the user before opening firewall ports, changing DNS, or editing an existing reverse-proxy config. Show the exact change first.
- Do not touch other Hermes instances or containers on the machine. Gumshoe's containers are all named `gumshoe*`.
- `install.sh` is idempotent: re-running it keeps secrets and settings and only changes what you pass.

## 1. Collect three facts from the user

| Fact | Example | Notes |
|---|---|---|
| Model endpoint | `http://host.containers.internal:8081/v1` | Any OpenAI-compatible server: llama.cpp `llama-server`, vLLM, Ollama (`:11434/v1`), or a cloud URL. Use `host.containers.internal` for a server on this machine. It must include `/v1`. |
| Login password | (the user chooses) | Or `--no-password` for a trusted LAN with no login. Searching never needs it: the password only unlocks Settings (docs/DEPLOY.md → The password). `--lock-everything` requires it for searching too. |
| Research mode (optional) | `--research` | Adds Local Deep Research for long reports (docs/RESEARCH.md). |
| Domain (optional) | `search.example.com` | Only if they want HTTPS through a reverse proxy. |

Check that the model server is up before installing. For a server on the host:

```sh
curl -s http://127.0.0.1:8081/v1/models     # must list at least one model
```

For llama.cpp, tool calling (which Agent mode needs) requires starting `llama-server` with `--jinja`.

## 2. Prerequisites

```sh
# Fedora
sudo dnf install -y podman podman-compose git curl
# Debian/Ubuntu with Docker
sudo apt-get install -y docker.io docker-compose-plugin git curl
```

Check: `podman compose version` (or `docker compose version`) prints a version.

## 3. Install

```sh
git clone https://github.com/AnonyMap/gumshoe && cd gumshoe
./install.sh --model-url http://host.containers.internal:8081/v1 --password 'THE-PASSWORD'
```

Useful options (all of them: `./install.sh --help`):

- `--model NAME` picks the model. When omitted, the first one at `<url>/models` is used.
- `--model-key KEY --cloud-model` for a cloud endpoint such as OpenRouter.
- `--public-url https://search.example.com` if a reverse proxy will serve it.
- `--port 8080 --listen 127.0.0.1` sets where Gumshoe is published on the host. Keep loopback when using a reverse proxy.
- `--searxng` also runs a private SearXNG engine.

What it does:
1. Generates secrets in `deploy/.env`.
2. Builds the image (a few minutes).
3. Writes `deploy/data/gumshoe.toml`.
4. Starts `gumshoe`, `gumshoe-hermes` and `gumshoe-hermes-incognito`. The Hermes image is pulled on first start.
5. Waits, then runs `gumshoe doctor`.

The script exits non-zero if anything failed.

## 4. Verify

The installer finishes with `gumshoe doctor` output. Run it again any time:

```sh
./install.sh --doctor        # or: podman exec gumshoe gumshoe doctor
```

Every line should be `PASS` (a `WARN` for "no login" is expected with `--no-password`). The important lines:

- `model …` means Gumshoe can reach the model.
- `hermes gumshoe-hermes API` means the bundled Hermes is up and accepts Gumshoe's key.
- `hermes gumshoe-hermes agent` means the agent called Gumshoe's `web_search` through MCP: Agent mode works end to end.
- `engine duckduckgo` means web search works from this server. DuckDuckGo sometimes shows bot checks to servers; if it fails, rerun with `--searxng` and enable SearXNG in Settings → Search (or Advanced → Engines).

Then open `http://127.0.0.1:8080` (or tunnel to it: `ssh -L 8080:127.0.0.1:8080 server`), log in, and run one search in each mode.

## 5. HTTPS and the domain (optional)

Ask the user first. Use the example for the proxy they already run:

- Caddy: `deploy/reverse-proxy/Caddyfile`
- nginx: `deploy/reverse-proxy/nginx.conf`
- Traefik: `deploy/reverse-proxy/traefik-labels.yaml`

Each config must stream answers without buffering, allow long requests, and block `/mcp` from outside. The examples do all three. Afterwards:

```sh
./install.sh --public-url https://search.example.com     # sets secure cookies + browser search integration
curl -sI https://search.example.com/healthz              # 200
curl -s -o /dev/null -w '%{http_code}\n' -X POST https://search.example.com/mcp   # 404
```

## 6. Report back to the user

Tell them:
- the URL;
- the doctor result, PASS/FAIL per line;
- that answers come from Gumshoe's own Hermes, and the light next to the Incognito switch shows whether it is ready (click it for details and a full check);
- that Settings → AI picks the model Hermes uses, and Settings → Advanced holds API keys, extra model endpoints and engines;
- that their own Hermes can search through Gumshoe with the MCP snippet in `docs/HERMES.md` (→ "Connecting your other Hermes to Gumshoe"). The token is `GUMSHOE_MCP_TOKEN` in `deploy/.env`; don't paste it in chat, put it straight into that Hermes's `.env`.

## Updating

```sh
cd gumshoe && git pull && ./install.sh   # recreates containers whose definition changed; Hermes reloads its config by itself
```

## If something fails

| Doctor says | Do |
|---|---|
| `data directory … not writable` | `podman unshare chown -R 10001:10001 deploy/data` (rootless Podman) or `sudo chown -R 10001:10001 deploy/data` |
| `login: no password hash` | `./install.sh --password '...'` |
| `data directory ... not writable`, or Settings say "Permission denied" when saving | `podman unshare chown -R 10001:10001 deploy/data` (rootless Podman) or `sudo chown -R 10001:10001 deploy/data`, then restart `gumshoe`. With Quadlet, remove any `UserNS=keep-id` line from `gumshoe.container`. |
| `model …: error sending request` | Model server down, wrong port, or listening on 127.0.0.1 only. It must listen on `0.0.0.0`. |
| `hermes … API: not reachable` | `podman logs gumshoe-hermes`; the first boot can take a minute. |
| `hermes … agent: answered without calling any tool` | The model lacks tool calling (llama.cpp: add `--jinja`; or pick a model trained for tools). |
| `engine duckduckgo: … bot check` | Use `--searxng`, or Brave with `BRAVE_API_KEY` in `deploy/.env`. |

More detail: `docs/DEPLOY.md`, `docs/HERMES.md`, `docs/PRIVACY.md`.
