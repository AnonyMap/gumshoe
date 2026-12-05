# Gumshoe

A self-hosted search engine for your own AI server. It searches several engines at once, answers with citations using any OpenAI-compatible model (local or cloud), and can hand a question to a [Hermes Agent](https://hermes-agent.nousresearch.com/docs) to research on its own. An incognito mode stores nothing and can send every search, and the agent's own traffic, out through a WireGuard tunnel of your choosing.

![Deep dive answer with per-source summaries](docs/screenshots/02-deep-dive.png)

## What it does

- **Results**: DuckDuckGo, SearXNG and Brave queried in parallel, merged with reciprocal-rank fusion, de-duplicated.
- **Quick answer**: a short answer from the top results, every claim cited `[n]`.
- **Deep dive**: reads the top pages, summarises each one, then writes a detailed answer with a TL;DR and a "where sources disagree" section.
- **Agent**: streams a Hermes Agent run with its tool calls visible. Hermes searches *through* Gumshoe (MCP tools `web_search` and `fetch_page`), so it uses your engines and your tunnel.
- **Swap anything**: models and Hermes instances are entries in Settings; per-search pickers for model, agent and route.
- **SOUL.md**: ships a search-tuned SOUL for Hermes, editable in Settings, delivered to each instance as a file or a system prompt.
- **Incognito**: no history, no saved answers, no query in URLs, optional "tunnel required" and "local models only" rules, and a throwaway Hermes behind a fail-closed egress gateway. Details and limits: [docs/PRIVACY.md](docs/PRIVACY.md).
- **WireGuard per search**: upload configs from your VPN provider; each runs in a rootless userspace client (wireproxy). SOCKS5/HTTP proxies work too.
- **One Rust binary**, UI included (no Node, no build step), SQLite for history.

| Incognito | Agent mode |
|---|---|
| ![Incognito](docs/screenshots/04-incognito.png) | ![Agent](docs/screenshots/03-agent.png) |

## Try it in 30 seconds

```sh
cargo run --release -- serve --demo --bind 127.0.0.1:8080
# or
podman build -t localhost/gumshoe -f Containerfile . && podman run --rm -p 127.0.0.1:8080:8080 localhost/gumshoe serve --demo
```

Demo mode uses a built-in fake engine, model and agent, so every mode works with no network access or GPU.

## Deploy

```sh
deploy/setup.sh            # tokens, config, SOUL copies
cd deploy && podman compose --profile hermes --profile incognito up -d --build
```

- [docs/DEPLOY.md](docs/DEPLOY.md): Podman/Docker/Quadlet, password, local model, reverse proxy + domain (Caddy, nginx, Traefik), SSO, tunnels
- [docs/HERMES.md](docs/HERMES.md): connecting Gumshoe's own Hermes container, an existing Hermes, a dedicated profile, or the throwaway incognito instance
- [hermes/skills/gumshoe-setup/SKILL.md](hermes/skills/gumshoe-setup/SKILL.md): a Hermes skill so your agent can do the setup for you (copy it to `~/.hermes/skills/`)
- [gumshoe.example.toml](gumshoe.example.toml): every setting, documented

## How it fits together

```
            ┌──────────── Gumshoe (one container) ─────────────┐
browser ───►│ web UI + API ─► policy ─► search engines ────────┼──► egress route ──► internet
            │                      └──► LLM provider ──────────┼──► (direct | proxy | WireGuard)
            │                      └──► Hermes API ◄──┐        │
            │ /mcp (web_search, fetch_page) ◄─────────┤        │
            │ incognito gateway :8089 ◄───────────────┤        │
            └─────────────────────────────────────────┼────────┘
                                                      │
                         Hermes containers: regular + throwaway (internal network only)
```

## Development

```sh
cargo test          # 94 tests, no network needed
cargo clippy --all-targets -- -D warnings
```

The code is commented for review; [AGENTS.md](AGENTS.md) maps every module and lists the privacy and security invariants with the tests that pin them. Prior art and how Gumshoe differs: [docs/SURVEY.md](docs/SURVEY.md).

## License

MIT, see [LICENSE](LICENSE). Bundles [wireproxy](https://github.com/windtf/wireproxy) (ISC) in the container image.
