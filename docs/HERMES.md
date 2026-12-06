# Hermes Agent and Gumshoe

Gumshoe's AI is a [Hermes Agent](https://hermes-agent.nousresearch.com/docs) that Gumshoe installs for itself, in its own container, already configured. It writes Quick answers and Deep dives from the search results, and in Agent mode it researches on its own, calling Gumshoe's search as a tool. You don't need to run `hermes setup`, and it doesn't touch any other Hermes on the machine.

Hermes in turn uses a model endpoint you choose (your llama.cpp server by default). You can also point Quick and Deep answers straight at a model, skipping Hermes: Settings → AI → "Who writes answers".

```
browser ─► Gumshoe ──POST /v1/chat/completions──► gumshoe-hermes (Hermes API server, :8642)
              ▲                                         │  model: your endpoint
              └────── MCP: web_search, fetch_page ◄─────┘  tools: only Gumshoe's
```

## What gets installed

`./install.sh` (or `deploy/compose.yaml`) starts two Hermes containers next to Gumshoe:

| Container | Used for | Home | Network |
|---|---|---|---|
| `gumshoe-hermes` | AI answers and Agent mode | named volume `gumshoe-hermes-home` | `gumshoe` (can reach your model and the internet) |
| `gumshoe-hermes-incognito` | the same, in incognito | RAM (tmpfs); gone on restart | `gumshoe-private`, internal only: its only way out is Gumshoe's gateway |

**Isolation from other Hermes instances on the machine.** Both containers:
- publish **no ports** on the host, so they can't clash with a Hermes you already run on 8642;
- have their own home (a volume or RAM, never `~/.hermes`), their own API keys, and their own networks;
- are named `gumshoe-*`, so `podman ps` keeps them apart from your other agents.

### How they are configured

Gumshoe writes each instance's Hermes `config.yaml` to `deploy/data/hermes-seed/` (and `hermes-seed-incognito/`), next to a small `run.sh` that the container runs. `run.sh` copies the config in, starts the gateway, and restarts Hermes by itself whenever Gumshoe writes a different config (a new model or key in Settings), so you never restart the containers by hand. The generated config sets up:

| Setting | Why |
|---|---|
| `model.provider: custom`, `base_url`, `default` | The model Hermes uses: Settings → AI → "Model Hermes uses" (`managed.provider` in `gumshoe.toml`). |
| `gateway.platforms.api_server.model_routes` + `direct_model_requests` | One route per model endpoint in Gumshoe. Gumshoe asks for the selected one by name with every request, so switching models works from the next search, even before Hermes has restarted with the new default. |
| `agent.disabled_toolsets` (web, browser, terminal, file, code, delegation, …) | The agent can only search through Gumshoe, using your engines and your tunnel. It cannot touch its container. |
| `tools.tool_search.enabled: "off"` | Without this, Hermes hides MCP tools behind a "tool search" step that many models never use. |
| memory, user profile and background review off | Searches are not remembered. |
| `mcp_servers.gumshoe` | Points at Gumshoe's `/mcp`, using `GUMSHOE_MCP_TOKEN` (incognito instance: `GUMSHOE_MCP_INCOGNITO_TOKEN`). |

This setup was tested against a real Hermes Agent gateway (2026.9 build): the model sees exactly `mcp__gumshoe__web_search` and `mcp__gumshoe__fetch_page`, calls them, and the answer streams back to Gumshoe along with the tool steps.

**Changing the model:** Settings → AI → "Model Hermes uses": pick the provider, then the model from that provider's own list (Gumshoe asks the provider for it with your key; type to filter, or type any name by hand). Add another provider (llama.cpp on another port, DeepInfra or OpenRouter with an API key, …) under Settings → Advanced → Models first; its Model field has the same list. The status light next to the Incognito switch shows "Hermes updating" while Hermes reloads, then "Hermes ready". From the command line, `./install.sh --model-url ... --model ...` does the same.

**SOUL.md:** the persona and research rules (Settings → SOUL.md) are sent with every request, so edits take effect on the next search with no restart. The SOUL.md file inside the container is a short stub that defers to them.

### Checking it

The pill next to the Incognito switch shows whether the Hermes that answers right now (the throwaway one while incognito) is up, accepts Gumshoe's key and has loaded the selected model. Every answer also says which Hermes and model wrote it. Click the pill, then **Run full check**, or on the server:

```sh
podman exec gumshoe gumshoe doctor
```

For each Hermes, the doctor checks that its API answers, that Gumshoe's key is accepted, and that the agent actually calls Gumshoe's `web_search` over MCP, which proves the whole chain works. If a check fails, it says why.

## Connecting to Gumshoe's Hermes yourself

### Chat with it in a terminal

```sh
podman exec -it -u hermes gumshoe-hermes hermes
```

This is the same agent, with the same model and tools (search only), in Hermes's interactive CLI.

### Use its API from the host (other frontends, scripts)

Uncomment the `ports:` line under `gumshoe-hermes` in `deploy/compose.yaml` (`127.0.0.1:8650:8642`), then:

```sh
podman compose -f deploy/compose.yaml up -d
source deploy/.env
curl -s http://127.0.0.1:8650/v1/chat/completions \
  -H "Authorization: Bearer $HERMES_API_KEY" -H 'Content-Type: application/json' \
  -d '{"model":"hermes-agent","messages":[{"role":"user","content":"Search for the latest llama.cpp release"}]}'
```

Any OpenAI-compatible client (Open WebUI, LibreChat, …) can use `http://127.0.0.1:8650/v1` with key `HERMES_API_KEY`. Port 8650 is used so it doesn't collide with a Hermes already on 8642.

### Watch its logs

```sh
podman logs -f gumshoe-hermes
```

## Connecting your other Hermes to Gumshoe

### Let your existing Hermes search through Gumshoe

Your sysadmin agent, or any other Hermes, can use Gumshoe as a search tool. Add this to that Hermes's `config.yaml` (also in `deploy/hermes-config.snippet.yaml`):

```yaml
mcp_servers:
  gumshoe:
    url: "http://127.0.0.1:8080/mcp"     # Gumshoe's port on this host
    headers:
      Authorization: "Bearer ${env:GUMSHOE_MCP_TOKEN}"
    tools:
      include: [web_search, fetch_page]
```

Put `GUMSHOE_MCP_TOKEN` from `deploy/.env` in that Hermes's `.env`, then run `/reload mcp`. Those searches use Gumshoe's normal-mode route and are not added to Gumshoe's history.

### Use another Hermes for Gumshoe's Agent mode

You can also point Agent mode at a Hermes you already run, as an extra instance in Settings → Advanced → Hermes or `gumshoe.toml`:

```toml
[[hermes]]
name = "home-hermes"
base_url = "http://192.168.1.20:8642/v1"   # that Hermes needs API_SERVER_HOST=0.0.0.0
api_key_env = "HOME_HERMES_API_KEY"        # its API_SERVER_KEY, added to deploy/.env
soul_mode = "system"
```

Gumshoe doesn't manage that instance's config. For it to search through Gumshoe, add the MCP snippet above to it. It may remember searches in its own memory; use the bundled instances if you want separation.

## Incognito agent searches

| Property | How |
|---|---|
| Nothing on disk | The incognito Hermes's home is a tmpfs |
| No memory | Memory, user profile and background review are off in its generated config |
| No direct internet | It is only on the internal `gumshoe-private` network |
| Traffic through your tunnel | `HTTP(S)_PROXY` points at Gumshoe's gateway (`:8089`). During an incognito search the gateway forwards through that search's tunnel; at all other times it refuses. |
| Local model still reachable | `install.sh` puts your model's `host:port` in `gateway.direct_hosts`; those connections are always direct, never through a VPN |
| Searches stay incognito | It uses the separate incognito MCP token. Gumshoe refuses those calls unless an incognito search is running. |
| Wiped after use (optional) | Configure `restart` (below) |

This path was also tested with a real Hermes: model calls went through the gateway to the direct host, and Gumshoe tool calls worked only during the incognito run.

Incognito agent searches run one at a time, because the gateway routes one tunnel at a time.

### Wipe after every run (optional)

Between restarts, the tmpfs still holds that container's sessions in RAM. To erase them after each incognito search, let Gumshoe restart the container:

```toml
# on the gumshoe-hermes-incognito entry
restart = { socket = "/run/podman/podman.sock", container = "gumshoe-hermes-incognito" }
```

```sh
systemctl --user enable --now podman.socket
# deploy/compose.yaml, gumshoe service volumes:
#   - ${XDG_RUNTIME_DIR}/podman/podman.sock:/run/podman/podman.sock
# On Fedora/SELinux also add to the gumshoe service:  security_opt: [label=disable]
```

Trade-off: whoever holds that socket controls all of your user's containers. If that's too much, skip it and restart on a timer instead, for example a `systemctl --user` timer running `podman restart gumshoe-hermes-incognito`.

## Troubleshooting

`gumshoe doctor` reports most of these. If it doesn't:

| Symptom | Fix |
|---|---|
| `hermes … API: not reachable` | The container is not running or is still starting (first boot takes a minute): `podman logs gumshoe-hermes` |
| `key rejected (HTTP 401)` | `HERMES_API_KEY` in `deploy/.env` changed after the container was created: `podman compose -f deploy/compose.yaml up -d --force-recreate` |
| `agent answered without calling any tool` | Check `GUMSHOE_MCP_TOKEN` in the container (`podman exec gumshoe-hermes env`), or the model doesn't support tool calling. With llama.cpp, start `llama-server` with `--jinja` so tool calls work. |
| Agent errors mentioning the model | Hermes can't reach your model at the `base_url` in `deploy/data/hermes-seed/config.yaml`. From containers, the host is `host.containers.internal`. |
| Incognito agent can't reach the model | The model's `host:port` is missing from `[gateway] direct_hosts`. Rerun `./install.sh --model-url ...` to set it. |
