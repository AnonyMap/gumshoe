# Hermes Agent and Gumshoe

Agent mode hands a question to [Hermes Agent](https://hermes-agent.nousresearch.com/docs) (Nous Research). Gumshoe talks to Hermes's OpenAI-compatible API server, shows the agent's tool calls live, and streams its answer. Hermes in turn searches through Gumshoe's MCP endpoint, so the agent uses your engines and your egress route.

```
browser ──► Gumshoe ──POST /v1/chat/completions──► Hermes API server (:8642)
               ▲                                        │
               └──────── MCP: web_search, fetch_page ◄──┘
```

There are four ways to connect a Hermes. You can use several at once; each is one `[[hermes]]` entry in `gumshoe.toml` (or Settings → Hermes).

| Option | Use it when | SOUL delivery | Incognito? |
|---|---|---|---|
| A. Gumshoe's own Hermes container | You want Agent mode with no other setup | `file` | No |
| B. An existing Hermes you already run | You want your main agent (and its model setup) to do searches | `system` | No |
| C. A dedicated profile on an existing Hermes | Same Hermes install, but isolated memory/sessions/key | `file` or `system` | No |
| D. The throwaway incognito Hermes | Incognito agent searches | `file` | Yes |

## Hermes API server basics

All options need the Hermes API server:

- `API_SERVER_ENABLED=true` and an `API_SERVER_KEY` (at least 8 characters) in Hermes's `.env` or environment.
- `API_SERVER_HOST=0.0.0.0` when Gumshoe runs in a different container or host (the default `127.0.0.1` only accepts local connections).
- It listens on port **8642**. Gumshoe's `base_url` is `http://<host>:8642/v1`.
- Gumshoe sends `Authorization: Bearer <API_SERVER_KEY>`; set the same key as `api_key_env` (recommended) or `api_key` on the `[[hermes]]` entry.

Gumshoe sends no session header, so every search is a new, stateless conversation.

## Connecting Hermes to Gumshoe's search (MCP)

Add this to the Hermes `config.yaml` (also in `deploy/hermes-config.snippet.yaml`):

```yaml
mcp_servers:
  gumshoe:
    url: "http://gumshoe:8080/mcp"
    headers:
      Authorization: "Bearer ${env:GUMSHOE_MCP_TOKEN}"
    tools:
      include: [web_search, fetch_page]
```

Put `GUMSHOE_MCP_TOKEN` (from `deploy/.env`, or generate one with `gumshoe gen-token`) in Hermes's environment, then `/reload mcp`. The tools appear as `mcp__gumshoe__web_search` and `mcp__gumshoe__fetch_page`, which the bundled SOUL tells the agent to prefer.

Without MCP, Agent mode still works: `seed_results = true` (default) puts Gumshoe's top results into the prompt, and Hermes can use its own web tools.

## A. Gumshoe's own Hermes container

```sh
cd deploy
podman compose --profile hermes up -d
podman compose run --rm hermes setup      # pick your model provider once
# then merge hermes-config.snippet.yaml into hermes-data/config.yaml
podman compose restart hermes
```

`gumshoe.toml`:

```toml
[[hermes]]
name = "hermes"
base_url = "http://hermes:8642/v1"
api_key_env = "HERMES_API_KEY"
soul_mode = "file"
soul_path = "/hermes-soul/SOUL.md"
```

`soul_mode = "file"` means Gumshoe writes your active SOUL.md (Settings → SOUL.md) to `deploy/hermes-soul/SOUL.md`, which is mounted as the container's `$HERMES_HOME/SOUL.md`. It is rewritten in place so the single-file bind mount keeps working. Hermes reads SOUL.md when it builds a session, so new searches pick up changes; restart the container if one doesn't.

**Pointing it at your local model:** run `hermes setup` (above) or set in `hermes-data/config.yaml`:

```yaml
model:
  provider: llamacpp
  default: local-model
providers:
  llamacpp:
    base_url: http://host.containers.internal:8081/v1
    model: local-model
```

## B. An existing Hermes

On the Hermes host: enable the API server (above), set `API_SERVER_HOST=0.0.0.0`, open port 8642 to the Gumshoe host only (`firewall-cmd --permanent --add-rich-rule='rule family="ipv4" source address="<gumshoe-ip>" port port="8642" protocol="tcp" accept'`), add the MCP snippet with Gumshoe's reachable URL, and restart `hermes gateway`.

```toml
[[hermes]]
name = "home-hermes"
base_url = "http://192.168.1.20:8642/v1"
api_key_env = "HOME_HERMES_API_KEY"
soul_mode = "system"      # don't touch that Hermes's own SOUL.md
```

With `soul_mode = "system"` the Gumshoe SOUL is sent as a system message with each search; Hermes layers it on top of its own persona and keeps its tools and memory active. Use `soul_mode = "none"` to rely on the instance's own SOUL.md.

**Model/provider per search:** fill in `model` (and `provider`) on the entry. Hermes ignores a bare model name unless `provider` is sent too or `gateway.platforms.api_server.direct_model_requests: true` is set on the Hermes side.

Note: a shared Hermes may remember searches in its memory and session store. The bundled SOUL asks it not to, but that is a request, not an enforcement. Use option C or D for separation.

## C. A dedicated profile on an existing Hermes

Profiles give one Hermes install several isolated agents, each with its own home, memory, `.env` and API key.

```sh
hermes profile create gumshoe
# in that profile's .env: API_SERVER_ENABLED=true, API_SERVER_PORT=8643, API_SERVER_KEY=...
```

Use either its own port (`base_url = "http://host:8643/v1"`) or, with `gateway.multiplex_profiles` enabled, the shared listener: `base_url = "http://host:8642/p/gumshoe/v1"` with that profile's key. If Gumshoe can write to the profile's SOUL.md (same machine or a shared mount), use `soul_mode = "file"` with `soul_path` pointing at the profile home's `SOUL.md`; otherwise use `system`.

## D. The throwaway incognito Hermes

This is what makes incognito agent searches leave nothing behind and go through your tunnel.

| Property | How |
|---|---|
| Nothing on disk | `HERMES_HOME` (`/opt/data`) is a tmpfs; config and SOUL are read-only/managed mounts |
| No memory | `memory.memory_enabled: false`, `user_profile_enabled: false`, background review off, memory toolset disabled (`deploy/hermes-incognito/config.yaml`) |
| No direct internet | The container is only on the `internal` network `incognito` |
| Traffic through your tunnel | `HTTP(S)_PROXY` points at Gumshoe's gateway (`:8089`), which forwards through the tunnel of the running incognito search and refuses everything otherwise |
| Local model still reachable | `gateway.direct_hosts` lists the llama.cpp `host:port`; those connections are dialled directly, never via the VPN |
| Searches use the incognito route | It uses the separate `GUMSHOE_MCP_INCOGNITO_TOKEN`; Gumshoe refuses those MCP calls unless an incognito run is active |
| Wiped after use (optional) | `restart = { socket, container }` restarts it after each run (below) |

Start it with `podman compose --profile incognito up -d`. The example `gumshoe.toml` already has the matching `[[hermes]] name = "hermes-incognito" ephemeral = true` entry and `[gateway] enabled = true`.

Incognito runs are serialised (one at a time) because the gateway can only route one tunnel at a time.

### Wipe after every run

Between restarts the tmpfs still holds that container's sessions in RAM. To erase them after each incognito search, Gumshoe can restart the container through the Podman/Docker API:

```toml
[[hermes]]
name = "hermes-incognito"
# ...
restart = { socket = "/run/podman/podman.sock", container = "gumshoe-hermes-incognito" }
```

```sh
systemctl --user enable --now podman.socket
# compose.yaml, gumshoe service volumes:
#   - ${XDG_RUNTIME_DIR}/podman/podman.sock:/run/podman/podman.sock
# Fedora/SELinux also needs: security_opt: [label=disable] on the gumshoe service
```

**Security trade-off:** whoever controls that socket controls every container of that user (rootless Podman) or the whole host (rootful Docker). A compromised Gumshoe would inherit that. If that is too much, skip `restart` and wipe on a timer instead: `systemctl --user` timer running `podman restart gumshoe-hermes-incognito` every few minutes, or after you finish.

### Gateway notes

- The gateway refuses to start without a token (`GUMSHOE_GATEWAY_TOKEN`), so it is never an open proxy.
- Its port 8089 is not published; only containers on Gumshoe's networks can reach it.
- Tools that ignore `HTTP(S)_PROXY` simply fail on the internal network. That is the intended fail-closed behaviour.

## Troubleshooting

| Symptom | Likely cause |
|---|---|
| `Hermes (x): HTTP 401` | `api_key_env` doesn't match the Hermes `API_SERVER_KEY` |
| `error sending request` / connection refused | `API_SERVER_HOST` is still `127.0.0.1`, or the port is firewalled |
| Agent never uses `gumshoe / web_search` | MCP not configured, wrong token (Hermes logs a 401), or `/reload mcp` not run |
| Incognito agent: "No incognito search is in progress" in tool output | The ephemeral Hermes used the incognito MCP token outside a run, as designed |
| Incognito agent can't reach the model | Model `host:port` missing from `gateway.direct_hosts`, or the host firewall blocks the container network |
| Settings → Status shows the instance unhealthy | Gumshoe can't reach `<base_url origin>/health` |
