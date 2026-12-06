# Guide for agents (and humans) auditing or editing Gumshoe

Read this first. It maps the code, lists the invariants you must not break, and says how to check your work.

## Build, test, lint

```sh
cargo test                                   # unit + integration tests (no network needed)
cargo clippy --all-targets -- -D warnings    # must be clean
cargo fmt --check                            # rustfmt.toml: max_width 120
cargo run -- serve --demo --bind 127.0.0.1:8080   # UI with mock backends
```

Hermes integration was verified against a real Hermes Agent gateway: install hermes-agent from source (Python 3.14, extra `mcp`), run `hermes gateway run` with `API_SERVER_KEY`, point a `[[hermes]]` entry with `managed = {...}` at it, then `gumshoe doctor`.

Optional: `GUMSHOE_TEST_WIREPROXY=/path/to/wireproxy cargo test real_wireproxy` validates generated configs against the real binary. Some wireproxy tests use `python3` as a fake binary and skip if it is missing.

## Request flow

```
browser ─POST /api/answer─► web/api.rs::answer
                              │ policy::plan()        ← all incognito rules decided here
                              ▼
                            ai::run()                 ← streams AnswerEvent over SSE
                              ├─ egress::EgressManager::route()   direct / socks / http / wireguard
                              ├─ search::search_all()             engines in parallel → RRF merge
                              ├─ quick / deep (ai/mod.rs)         ai::Backend: a Hermes instance (default,
                              │                                   provider kind "hermes"), an endpoint, or the mock
                              ├─ hermes::run_agent()              Hermes API server, tool steps
                              └─ research::run()                  Local Deep Research (Research mode)
LDR ─GET /searxng/<token>/search─► research.rs (Gumshoe's engines, normal route)
Hermes ─POST /mcp─► mcp.rs   (web_search, fetch_page; token decides normal vs incognito route)
ephemeral Hermes ─HTTP(S)_PROXY─► egress/gateway.rs (open only while an incognito run holds a Lease)
```

## Module map

| Path | Responsibility |
|---|---|
| `src/main.rs` | CLI: `serve`, `init-config`, `doctor`, `hash-password`, `gen-token`, `check-config`; starts the gateway listener |
| `src/doctor.rs` | `gumshoe doctor` and `POST /api/doctor`: end-to-end checks (engines, model, Hermes API, agent → MCP round trip); `probe_hermes` also feeds `/api/status` (the header pill) |
| `src/config.rs` | Every setting, defaults, validation, secret redaction for the browser |
| `src/state.rs` | `AppState` (shared): config snapshotting, settings updates |
| `src/policy.rs` | **Request → Plan. Incognito rules R1–R6** (R6: no Research in incognito). Pure function, heavily tested |
| `src/ai/mod.rs` | Answer pipeline and `AnswerEvent` (the SSE protocol) |
| `src/ai/prompts.rs` | Every prompt sent to a model |
| `src/ai/fetch.rs` | Page fetching + **SSRF guard** |
| `src/search/` | Engines (`duckduckgo`, `searxng`, `brave`, `mock`) and RRF merging |
| `src/llm/` | OpenAI-compatible client, SSE parser, `<think>` filter, demo mock model |
| `src/hermes/` | Agent runs, SOUL.md storage/sync, container restart (wipe); `managed.rs` generates the bundled Hermes containers' `config.yaml` (with one `model_routes` entry per model endpoint) and `run.sh` (restarts Hermes when that config changes) |
| `src/egress/` | Routes, reqwest clients, wireproxy supervisor, WireGuard config sanitiser, incognito gateway |
| `src/mcp.rs` | MCP server (Streamable HTTP, JSON responses) |
| `src/research.rs` | Research mode: Local Deep Research client (login/CSRF/cookies, start, poll, report) and the token-protected SearXNG-compatible `/searxng/<token>` endpoint LDR searches through |
| `src/store.rs` | SQLite history + saved answers (normal mode only) |
| `src/auth.rs` | Login, sessions, proxy auth, CSRF header check |
| `src/web/` | Router, security headers, pages, JSON API; `assets/` is the whole UI (no build step) |
| `hermes/SOUL.md` | Bundled search persona (compiled into the binary) |
| `hermes/skills/gumshoe-setup/` | Hermes skill: deploy/configure runbook |
| `site/demo-backend.js`, `scripts/build-pages.sh` | Static GitHub Pages preview: the real UI plus an in-browser stand-in for the demo backend (keep it in step with `search/mock.rs`, `llm/mock.rs` and the SSE protocol) |
| `install.sh`, `INSTALL.md` | One-command install + agent-readable instructions |
| `deploy/` | compose (Gumshoe + two isolated Hermes), Quadlet, reverse proxies, MCP snippet for other Hermes |

## Invariants (do not break; each has tests)

Privacy (see `docs/PRIVACY.md` for the user-facing version):

1. Incognito never writes to `store` — `Plan::record` is the only gate (`policy.rs` R1); `/api/saved` refuses `incognito: true`.
2. Query text is never logged, in any mode, at any level. Don't add `tracing` fields containing queries, prompts, answers or gateway destinations.
3. Outbound HTTP goes only through clients from `egress::build_client` (no ambient proxy env, no Referer, no cookies). Never construct a bare `reqwest::Client` in production code.
4. A failing tunnel is an error, never a fallback to direct. Engines on this server (`egress::is_local_url`) are the one direct exception, decided in `search::LocalEngines`: never silent (notice), and skipped in incognito with `require_tunnel` unless `self_routed`.
5. SOCKS uses `socks5h` (remote DNS). Don't resolve hostnames locally on tunnelled routes (see `ai/fetch.rs::guard_url`).
6. Every fetch of a model/agent-chosen URL goes through `guard_url` per redirect hop.
7. The gateway is closed unless a `Lease` exists; leases are exclusive; it refuses to start without a token.
8. The UI never stores queries/answers in Web Storage (only the theme choice) and never puts incognito queries in URLs (`app.js`, grep `PRIVACY`).
13. Managed Hermes configs keep Hermes's own web/browser/terminal/file/code toolsets disabled and `tool_search` off (`hermes/managed.rs::DISABLED_TOOLSETS`); otherwise the agent bypasses Gumshoe (and the tunnel) or never sees the MCP tools.
9. Secrets never reach the browser: `/api/settings` returns `Config::redacted()`; `restore_secrets` maps placeholders back.

Security:

10. All `/api` mutations require `X-Gumshoe: 1` (CSRF); CSP forbids inline script/style — no `style=` attributes or inline `<script>` in assets.
11. Model output is rendered only through `markdown()` in `app.js`, which escapes first.
12. Files Gumshoe deletes must be inside `<data_dir>/tunnels/` (see `tunnel_delete`).
14. Without the password (`auth.protect = "settings"`, the default) requests are a **visitor**: access is an allowlist (`auth::visitor_allowed`), so a new route is admin-only unless deliberately added there. Visitors can't override the provider or Hermes instance (`apply_visitor_rules`) and record history only with `visitor_history`. `normal_use_needs_no_password_and_settings_need_it` lists every locked route; add new ones to it.

## How to…

- **Add a search engine:** new `src/search/<name>.rs` with `pub async fn search(&EngineConfig, &reqwest::Client, &SearchQuery) -> anyhow::Result<Vec<RawResult>>`, add a variant to `EngineKind`, a match arm in `search::run_engine`, the option in `SCHEMAS.engines` in `app.js`, and a wiremock test.
- **Add an answer mode:** variant in `policy::Mode`, branch in `ai::run`, prompts in `prompts.rs`, a `MockTask` so demo mode works, a radio button in `index.html`.
- **Change the SSE protocol:** `ai::AnswerEvent`, `handleEvent` in `app.js` and `site/demo-backend.js` must change together; `tests/api.rs` parses the stream.
- **Who answers:** `ai.default_provider` names a provider. `kind = "hermes"` providers (the default, added by `Config::normalize` to older configs) answer through a Hermes instance chosen in `policy::pick_instance` (the ephemeral one in incognito, same rules R4/R5 as Agent mode). Hermes's own model is `managed.provider`, sent per request as the `model` alias (`hermes::extra_body`).
- **Add a setting:** field in `config.rs` (with `#[serde(default)]` semantics), document it in `gumshoe.example.toml` (a test parses that file), expose it in `app.js` or leave it to Settings → Advanced.

## Style

- Comments explain *why* and name the invariant they protect.
- User-facing errors say what happened and how to fix it.
- Keep dependencies few; the UI has none.
