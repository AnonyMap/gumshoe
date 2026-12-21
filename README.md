# Gumshoe

> **Try it in your browser:** [anonymap.github.io/gumshoe](https://anonymap.github.io/gumshoe/), a static preview of the real UI with fake engines, a fake model and a fake agent.
>
> **Installing with an AI agent?** Give it this repository's link and tell it to follow [INSTALL.md](INSTALL.md).

A self-hosted search engine for your own AI server. It searches several engines at once and answers with citations through its own [Hermes Agent](https://hermes-agent.nousresearch.com/docs), which runs on any OpenAI-compatible model (local or cloud) and can also research a question on its own. An incognito mode stores nothing and can send every search, and the agent's own traffic, out through a WireGuard tunnel of your choosing.

> **Built with AI**<br>
> I used Claude, an AI coding assistant, to write much of Gumshoe's code and tests.

![Deep dive answer with per-source summaries](docs/screenshots/02-deep-dive.png)

## What it does

- **Results**: DuckDuckGo, SearXNG and Brave queried in parallel, merged with reciprocal-rank fusion, de-duplicated.
- **AI by Gumshoe's own Hermes**: Gumshoe installs **its own isolated Hermes container**, configured automatically (model, tools, MCP), and it writes every answer by default. A status light in the header says whether it is ready, and each answer says which Hermes and model wrote it.
- **Quick answer**: a short answer from the top results, every claim cited `[n]`.
- **Deep dive**: reads the top pages, summarises each one, then writes a detailed answer with a TL;DR and a "where sources disagree" section. Like Google's AI Mode, it first fans the question out into a few extra searches and merges them.
- **Research**: a full report from [Local Deep Research](https://github.com/LearningCircuit/local-deep-research) after several rounds of searching and reading, with live progress (`./install.sh --research`; searches go through Gumshoe). See [docs/RESEARCH.md](docs/RESEARCH.md).
- **Agent**: streams a Hermes run with its tool calls visible. Hermes searches *through* Gumshoe (MCP tools `web_search` and `fetch_page`), so it uses your engines and your tunnel.
- **Swap the model in one click**: Settings → AI picks the model Hermes uses from your provider's own model list (DeepInfra, OpenRouter, llama.cpp, vLLM, Ollama…), or lets a model answer directly. Simple settings show the everyday choices; Advanced adds API keys, extra model endpoints, engines, Hermes instances and the raw config.
- **SOUL.md**: ships a search-tuned SOUL for Hermes, editable in Settings, delivered to each instance as a file or a system prompt.
- **Incognito**: switches to your VPN by itself, no history, no saved answers, no query in URLs, optional "tunnel required" and "local models only" rules, and a throwaway Hermes behind a fail-closed egress gateway. Details and limits: [docs/PRIVACY.md](docs/PRIVACY.md).
- **WireGuard per search**: upload configs from your VPN provider; each runs in a rootless userspace client (wireproxy). SOCKS5/HTTP proxies work too.
- **Opens straight to search**: no login for normal use. The password only unlocks Settings, so nobody else can change SOUL.md, Hermes, models or tunnels. See [docs/DEPLOY.md](docs/DEPLOY.md#the-password).
- **A handwritten logo** that writes itself when the page opens (never in the way of typing; off in Settings → AI)
- **Light, dark or automatic theme**; incognito switches the page to violet in either.
- **`gumshoe doctor`** checks a deployment end to end, including that the agent really calls Gumshoe's tools.
- **One Rust binary**, UI included (no Node, no build step), SQLite for history.

| Home | Dark |
|---|---|
| ![Home: one big search box](docs/screenshots/01-home-light.png) | ![Quick answer in dark mode](docs/screenshots/04-quick-dark.png) |

| Incognito, light | Incognito, dark |
|---|---|
| ![Incognito in light mode](docs/screenshots/07-incognito-light.png) | ![Incognito in dark mode](docs/screenshots/06-incognito-dark.png) |

![Agent mode with live tool steps](docs/screenshots/03-agent.png)

| Settings → AI (Simple) | Settings → Status |
|---|---|
| ![Choosing who writes answers and the model Hermes uses](docs/screenshots/05-settings-ai.png) | ![Hermes health and the full end-to-end check](docs/screenshots/08-status.png) |

## Try it in 30 seconds

```sh
cargo run --release -- serve --demo --bind 127.0.0.1:8080
# or
podman build -t localhost/gumshoe -f Containerfile . && podman run --rm -p 127.0.0.1:8080:8080 localhost/gumshoe serve --demo
```

Demo mode uses a built-in fake engine, model and agent, so every mode works with no network access or GPU.

## Install

```sh
git clone https://github.com/AnonyMap/gumshoe && cd gumshoe
./install.sh --model-url http://host.containers.internal:8081/v1 --password 'choose-one'
```

This builds the image, generates secrets, writes the config, starts Gumshoe and its two Hermes containers, and runs `gumshoe doctor`.

- [INSTALL.md](INSTALL.md): step-by-step install, written so an AI sysadmin agent can follow it
- [docs/HERMES.md](docs/HERMES.md): the bundled Hermes, how to talk to it, and connecting your other Hermes to Gumshoe
- [docs/DEPLOY.md](docs/DEPLOY.md): model server, reverse proxy + domain (Caddy, nginx, Traefik), SSO, tunnels, systemd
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
cargo test          # 104 tests, no network needed
cargo clippy --all-targets -- -D warnings
```

The code is commented for review; [AGENTS.md](AGENTS.md) maps every module and lists the privacy and security invariants with the tests that pin them. Prior art and how Gumshoe differs: [docs/SURVEY.md](docs/SURVEY.md).

## License

MIT, see [LICENSE](LICENSE). Bundles [wireproxy](https://github.com/windtf/wireproxy) (ISC) in the container image.
