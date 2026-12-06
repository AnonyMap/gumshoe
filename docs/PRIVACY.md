# Privacy model

This page says exactly what incognito does and does not protect, so you can decide whether it fits your threat model.

## What incognito guarantees

Each guarantee is enforced in code and covered by tests (file and test names in brackets).

1. **Nothing written to Gumshoe's storage.** Incognito searches never reach the history table, and the API refuses to save incognito answers. [`policy.rs` R1; `tests/api.rs::incognito_never_records_history`, `incognito_answers_cannot_be_saved`]
2. **No query in URLs.** The UI sends queries in POST bodies and keeps the address at `/incognito`, so nothing lands in browser history, bookmarks sync or reverse-proxy access logs. [`app.js`, search for PRIVACY]
3. **Nothing kept by the page.** No localStorage, sessionStorage or cookies hold queries or answers (the only stored item is your Light/Dark/Auto choice); closing the tab discards everything. Responses carry `Cache-Control: no-store`. [`web/mod.rs::security_headers`]
4. **No referrer.** `Referrer-Policy: no-referrer` and `rel="noreferrer"` on every result link, so sites you open don't learn your search. Gumshoe's own outbound requests send no Referer and no cookies. [`egress/mod.rs` invariant 3]
5. **Explicit egress.** Requests leave through the route you picked: direct, a SOCKS5/HTTP proxy, or a WireGuard tunnel. Switching to incognito picks your VPN by itself (the first tunnel, or the one chosen under Settings → Privacy; `incognito.auto_tunnel = false` turns that off), and the incognito banner says which route is in use. [`Config::incognito_route`; `incognito_uses_the_vpn_automatically`] If the tunnel cannot start, the search fails; it never silently falls back to direct. One exception, never silent: an engine running on this server (the bundled SearXNG, or anything on a local or container address) cannot be reached through a tunnel, so it is called directly; SearXNG then queries its upstream engines from this server's IP. On a tunnel route the answer says so, and in incognito with `require_tunnel` such engines are skipped unless marked `self_routed` (their own traffic uses the tunnel). [`search::LocalEngines`; `local_engines_on_tunnel_routes_warn_or_fail_closed`] Ambient `HTTP(S)_PROXY` variables are ignored. [`egress/mod.rs` invariants 1, 4; `unknown_tunnel_fails_instead_of_falling_back`]
6. **No DNS leak through proxies.** SOCKS routes resolve hostnames at the far end (`socks5h`), and the SSRF guard does no local DNS lookups on tunnelled routes. [`socks_route_carries_traffic_and_hostname`, `through_a_tunnel_hostnames_are_not_resolved_locally`]
7. **Fail closed when asked.** `require_tunnel` refuses incognito without a tunnel; `require_local_models` refuses cloud models. [`policy.rs` R2, R3]
8. **Agent isolation.** By default incognito searches that involve Hermes (AI answers and Agent mode) only use a Hermes marked `ephemeral`, whose home is a tmpfs, whose memory is off, and whose only network path is Gumshoe's gateway (closed except during an incognito run). [`policy.rs` R4; `egress/gateway.rs` tests]
9. **Honest warnings.** When something still leaves the tunnel (a cloud model called directly, an agent without the gateway), the UI says so before the answer. [`policy.rs` R5]
10. **Queries are never logged** by Gumshoe at any log level, in either mode. Engine errors are logged without the query. The gateway logs no destinations.

Research mode (Local Deep Research) is refused in incognito, because LDR keeps every report in its own database. [`policy.rs` R6]

## What it does not protect against

- **Your browser and device.** Use a private window too; extensions, the OS and anyone with access to the device are out of scope.
- **The search engines and websites** see the query and the tunnel's exit IP. DuckDuckGo often challenges VPN exits; SearXNG forwards your query to its upstream engines.
- **Model providers.** A cloud LLM sees the question and the page text sent to it. Use local models (`require_local_models`) to avoid this. If a cloud provider is marked `use_egress`, it sees the tunnel's IP instead of yours, but still sees the content.
- **Non-ephemeral Hermes instances** (`agent_policy = "any"`) may keep the conversation in their own session store or memory. Gumshoe cannot control another program's disk.
- **Gumshoe's RAM.** While a search runs, its text is in process memory, and the ephemeral Hermes keeps sessions in tmpfs (RAM) until it restarts. Enable `restart` for a wipe after every run (docs/HERMES.md).
- **Your reverse proxy** still sees that you used Gumshoe, and when. With TLS, it is the only party between your browser and Gumshoe.
- **Traffic analysis.** A network observer can see when and how much Gumshoe and the tunnel talk, even without seeing content.
- **The VPN provider** sees your traffic exiting its servers, as with any VPN.

## Normal mode storage

Normal mode stores, in `data/gumshoe.db`: each query, its mode, and a timestamp (history), plus answers you explicitly save. Nothing else: no results, no IPs, no user agents. Turn history off under Settings → Privacy. Deletion uses SQLite `secure_delete`, and "Clear all history" also runs `VACUUM`, so deleted text is overwritten on disk (tested in `store.rs`).
