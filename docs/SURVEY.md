# Prior art (surveyed December 2026)

Gumshoe sits between two kinds of existing projects. This is what was out there when it was started, and what Gumshoe does differently. Check each project for current status before relying on these notes.

## AI answer engines

| Project | Stack | Notes |
|---|---|---|
| [Vane](https://github.com/ItzCrazyKns/Vane) (formerly Perplexica) | Next.js / TypeScript, MIT | The most mature self-hosted Perplexity-style engine: SearXNG for search, any OpenAI-compatible or Ollama model, cited answers, focus modes. Renamed from Perplexica in March 2026. |
| [Morphic](https://github.com/miurla/morphic) | Next.js | "Generative UI" answers; compose stack with PostgreSQL, Redis and SearXNG. |
| [Scira](https://github.com/zaidmukaddam/scira) (formerly MiniPerplx) | Next.js | Easiest of the group to stand up; leans on hosted APIs. |
| [Farfalle](https://github.com/rashadphz/farfalle) | FastAPI + Next.js | Local models or cloud via LiteLLM. |
| [LLocalSearch](https://github.com/nilsherzig/LLocalSearch) | Go | Fully local chain of LLM agents. |
| Perplexideez, Khoj, Open WebUI web search | various | Search features inside broader chat/knowledge apps. |

## Metasearch without AI

| Project | Notes |
|---|---|
| [SearXNG](https://github.com/searxng/searxng) | The standard self-hosted metasearch engine (AGPL-3.0). Gumshoe can use it as an engine. |
| [Websurfx](https://github.com/neon-mmd/websurfx) | Rust metasearch engine (actix-web, AGPL-3.0) with proxy/Tor support for upstream requests. The closest Rust precedent. Its code is AGPL, so Gumshoe (MIT) takes no code from it. |
| Whoogle, LibreY, 4get | Google/other front-ends; several are unmaintained. |

## What Gumshoe adds

- **Agentic search via a persistent agent you already run** (Hermes Agent), with live tool steps, instead of a fixed retrieve-then-summarise pipeline only.
- **Gumshoe as an MCP search tool for that agent**, so the agent's searches use your engines and your egress route.
- **Per-search egress**: pick direct, a proxy or one of several WireGuard tunnels for each search, rootless (userspace wireproxy), with no fallback to direct.
- **An incognito mode with enforced rules** (no storage, no URL queries, tunnel/local-model requirements, throwaway agent behind a fail-closed gateway) rather than a UI toggle.
- **Single static Rust binary**, no Node/Python runtime, no database server.

Things the others do that Gumshoe does not (yet): image/video search tabs, focus modes (academic, Reddit, YouTube), file uploads, multi-user accounts, chat-style follow-up questions.
