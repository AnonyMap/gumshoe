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

## Search agents, Google AI Mode and Hermes plugins (second look, December 2026)

### What Google AI Mode does that matters here

| Feature | What it is | Fit for Gumshoe |
|---|---|---|
| **Query fan-out** | The model splits a question into subtopics and runs many searches at once, then merges them ([Google](https://support.google.com/websearch/answer/16011537)). Also behind Deep Search. | **High.** Deep dive searches the question once; it should ask the model for 3-5 sub-queries, search them in parallel and merge with the existing RRF. Cheap, and the biggest quality gap. |
| **Follow-up questions** | Ask a follow-up that keeps the previous answer's context; suggested follow-ups under each answer. | **High.** A thread on the answer page (kept in memory only in incognito). |
| **Deep Search** | Longer, report-style research using the same fan-out with many more searches. | Partly there: Deep dive + Agent mode. Fan-out would close most of the gap. |
| **Charts / data visualisation** | Interactive charts for numeric questions (finance, sports). | Later. |
| **Personal context, agentic checkout, reservations** | Uses Gmail/Photos; buys tickets. | Out of scope for a private search engine. |

### Alternative engines and agents

| Project | What it offers | How it could plug in |
|---|---|---|
| [Vane](https://github.com/ItzCrazyKns/Vane) (ex-Perplexica) | Speed / Balanced / Quality modes, sources (web, academic, discussions), REST API. | Reference for focus modes; its API could be another answer backend. |
| [Local Deep Research](https://github.com/LearningCircuit/local-deep-research) | Iterative deep research with Ollama/any OpenAI-compatible model + SearXNG; reports ~95% on SimpleQA (preliminary); ships an MCP server. | Strongest candidate for a "Research" backend: Hermes (or Gumshoe) could call it over MCP for long reports, all local. |
| [Gigaxity Deep Research](https://github.com/yoloshii/gigaxity-deep-research) | MCP server: multi-source search (SearXNG, Tavily, LinkUp) with RRF fusion and cited synthesis. | Another MCP research backend; the hosted sources don't fit incognito. |
| Morphic, Scira, Khoj, SurfSense, Open WebUI | Answer engines inside larger apps. | Ideas for UI (generative answers, follow-ups), not backends. |

### Hermes plugins and skills for search

Hermes's marketplace has a web category with search plugins, for example [Keenable](https://hermes-agent.nousresearch.com/docs/plugins/keenable-plugin) (keyless; a `keenable-research` skill that splits a question and searches in rounds), Tavily, Parallel, You.com, Linkup (asynchronous deep research), Bright Data and [Web Search Plus](https://hermes-agent.nousresearch.com/docs/plugins/web-search-plus) (several providers behind one tool). Two things to know before adding any:

- **They send your queries to a hosted company.** Gumshoe's Hermes deliberately searches only through Gumshoe's MCP tools, so searches use your engines and your VPN route (AGENTS.md invariant 13). A hosted search plugin would bypass both, and must never be enabled on the incognito instance.
- **The useful part is the skill, not the backend.** The research skills are Markdown procedures (split the question, search in rounds, read the best pages, cross-check). Gumshoe can carry the same procedure for its own tools: in the agent prompt today, or as a bundled `gumshoe-research` skill in the managed Hermes seed.

### Refusals

How often answers refuse depends on the model at least as much as the prompt. Nous built RefusalBench to measure this, and its Hermes 4 models answer more of it than the other closed and open models they compared ([model card](https://huggingface.co/NousResearch/Hermes-4.3-36B)). Gumshoe's bundled SOUL.md and answer prompts now tell any model that this is an adult search engine where refusing is a failure, with three narrow hard limits; a model with heavy built-in filtering will still refuse more than a Hermes 4 model.

### Recommended next steps

1. Query fan-out in Deep dive (and as the first step of Agent mode).
2. Follow-up questions with context, plus suggested follow-ups.
3. A bundled research skill/procedure for the managed Hermes, built on Gumshoe's own tools.
4. Optional Local Deep Research backend over MCP for long reports.
5. Optional hosted search providers (Brave, Tavily, …) as normal-mode engines only, never in incognito.
