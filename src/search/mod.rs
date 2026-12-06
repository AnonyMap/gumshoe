//! Metasearch: query several engines concurrently and merge their results.
//!
//! Flow: [`search_all`] → one future per enabled engine (each with its own
//! timeout) → [`merge`] (dedupe by normalised URL + reciprocal-rank fusion).
//!
//! Engines receive a `reqwest::Client` from the caller. That client already
//! encodes the egress route (direct / SOCKS5 / WireGuard), so engines never
//! decide *how* traffic leaves the box — see `crate::egress`.

pub mod brave;
pub mod duckduckgo;
pub mod mock;
pub mod searxng;

use std::collections::HashMap;

use futures::StreamExt;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::config::{EngineConfig, EngineKind, SearchConfig};

/// What the user asked for, normalised for engines.
#[derive(Debug, Clone)]
pub struct SearchQuery {
    pub text: String,
    /// Engine-specific region hint, e.g. `us-en`.
    pub region: Option<String>,
    /// 0 off, 1 moderate, 2 strict.
    pub safe_search: u8,
}

/// A result as returned by one engine, before merging.
#[derive(Debug, Clone, PartialEq)]
pub struct RawResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// A merged result shown in the UI and given to the LLM.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    /// Engines that returned this URL (more engines ≈ more confidence).
    pub engines: Vec<String>,
    /// Reciprocal-rank-fusion score; higher is better.
    pub score: f64,
}

/// Everything one search produced, including per-engine failures so the UI
/// can say "DuckDuckGo timed out" instead of silently showing fewer results.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct SearchOutcome {
    pub results: Vec<SearchResult>,
    pub errors: Vec<EngineError>,
    pub took_ms: u128,
    /// Things the user should know about where this search went, e.g. a
    /// local engine that searched from this server's IP instead of the tunnel
    /// (PRIVACY.md "honest warnings").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<String>,
}

/// How to treat engines that run on this machine or its container network
/// (`egress::is_local_url`, e.g. the bundled SearXNG at `http://searxng:8080`).
/// A tunnel cannot reach them, so they need the direct client — but an engine
/// like SearXNG then forwards the query to its upstream engines from this
/// server's own IP, not the tunnel's. That must never happen silently.
#[derive(Clone, Copy)]
pub enum LocalEngines<'a> {
    /// The search route is direct: every engine uses the route's client.
    SameRoute,
    /// Use this direct client for local engines, and add a notice for each
    /// one not marked `self_routed`.
    Direct { client: &'a reqwest::Client, route: &'a str },
    /// Fail closed (incognito with `require_tunnel`): skip local engines that
    /// are not `self_routed`; `self_routed` ones use `client`.
    Skip { client: &'a reqwest::Client, route: &'a str },
}

impl<'a> LocalEngines<'a> {
    /// `strict` = the search must not leave outside the tunnel
    /// (incognito with `incognito.require_tunnel`).
    pub fn for_route(route: &'a crate::egress::RouteHandle, direct: &'a reqwest::Client, strict: bool) -> Self {
        if route.name == "direct" {
            Self::SameRoute
        } else if strict {
            Self::Skip { client: direct, route: &route.name }
        } else {
            Self::Direct { client: direct, route: &route.name }
        }
    }
}

/// Does this engine run on this machine / container network?
fn is_local_engine(e: &EngineConfig) -> bool {
    e.base_url.as_deref().is_some_and(crate::egress::is_local_url)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EngineError {
    pub engine: String,
    pub message: String,
}

/// Dispatch to the engine implementation for one config entry.
async fn run_engine(
    engine: &EngineConfig,
    client: &reqwest::Client,
    q: &SearchQuery,
) -> anyhow::Result<Vec<RawResult>> {
    match engine.kind {
        EngineKind::Duckduckgo => duckduckgo::search(engine, client, q).await,
        EngineKind::Searxng => searxng::search(engine, client, q).await,
        EngineKind::Brave => brave::search(engine, client, q).await,
        EngineKind::Mock => Ok(mock::search(q)),
    }
}

/// Query every enabled engine concurrently and merge the results.
///
/// Never fails as a whole: engine errors are collected in
/// [`SearchOutcome::errors`]. An empty `results` with errors means every
/// engine failed.
pub async fn search_all(
    engines: &[EngineConfig],
    settings: &SearchConfig,
    client: &reqwest::Client,
    local: LocalEngines<'_>,
    text: &str,
) -> SearchOutcome {
    search_many(engines, settings, client, local, &[text.to_string()]).await
}

/// Weight of the extra (fan-out) searches relative to the question itself
/// in the merge: they widen the net, the question still decides the top.
const FAN_OUT_WEIGHT: f64 = 0.7;

/// [`search_all`] for several queries at once (query fan-out): every engine
/// answers every query, and all the lists are merged with RRF, the first
/// query (the question) at full weight. Requests run with bounded
/// concurrency so one engine isn't hit with all queries at once.
pub async fn search_many(
    engines: &[EngineConfig],
    settings: &SearchConfig,
    client: &reqwest::Client,
    local: LocalEngines<'_>,
    queries: &[String],
) -> SearchOutcome {
    let started = Instant::now();
    let timeout = Duration::from_secs(settings.timeout_secs.max(1));
    let queries: Vec<SearchQuery> = queries
        .iter()
        .map(|t| SearchQuery {
            text: t.trim().to_string(),
            region: settings.region.clone(),
            safe_search: settings.safe_search,
        })
        .collect();
    // Local engines (see `LocalEngines`): they cannot be reached through a
    // tunnel, so they use the direct client; external engines always follow
    // the route, and a failing tunnel stays an error (egress invariant 4).
    let mut notices = Vec::new();
    let mut errors = Vec::new();
    let mut enabled: Vec<(&EngineConfig, &reqwest::Client)> = Vec::new();
    for e in engines.iter().filter(|e| e.enabled) {
        if !is_local_engine(e) {
            enabled.push((e, client));
            continue;
        }
        match local {
            LocalEngines::SameRoute => enabled.push((e, client)),
            LocalEngines::Direct { client: direct, route } => {
                if !e.self_routed {
                    notices.push(format!(
                        "{} runs on this server, so it searched from this server's IP, not through {route}. \
                         Turn it off for tunnelled searches, or mark it self_routed if its own traffic uses the tunnel.",
                        e.name
                    ));
                }
                enabled.push((e, direct));
            }
            LocalEngines::Skip { client: direct, route } => {
                if e.self_routed {
                    enabled.push((e, direct));
                } else {
                    errors.push(EngineError {
                        engine: e.name.clone(),
                        message: format!(
                            "skipped: it runs on this server and would search from this server's IP, not through \
                             {route} (incognito requires a tunnel). Mark it self_routed if its own traffic uses the tunnel."
                        ),
                    });
                }
            }
        }
    }
    // One job per (query, engine). At most two requests per engine at a time.
    // Jobs own their data (cheap clones): borrowed captures inside a stream
    // trip the compiler's higher-ranked lifetime check in spawned tasks.
    let jobs: Vec<(usize, EngineConfig, reqwest::Client, SearchQuery)> = queries
        .iter()
        .enumerate()
        .flat_map(|(qi, q)| enabled.iter().map(move |&(e, cl)| (qi, e.clone(), cl.clone(), q.clone())))
        .collect();
    let concurrency = (enabled.len() * 2).max(1);
    let outcomes: Vec<(usize, EngineConfig, anyhow::Result<Vec<RawResult>>)> =
        futures::stream::iter(jobs.into_iter().map(|(qi, e, cl, q)| async move {
            let r = match tokio::time::timeout(timeout, run_engine(&e, &cl, &q)).await {
                Ok(inner) => inner,
                Err(_) => Err(anyhow::anyhow!("timed out after {}s", timeout.as_secs())),
            };
            (qi, e, r)
        }))
        .buffer_unordered(concurrency)
        .collect()
        .await;

    let mut per_engine = Vec::new();
    let mut ok_engines = std::collections::HashSet::new();
    let mut failures: Vec<(String, String)> = Vec::new();
    // Stable order: question first, then by engine.
    let mut outcomes = outcomes;
    outcomes.sort_by_key(|(qi, e, _)| (*qi, e.name.clone()));
    for (qi, engine, result) in outcomes {
        match result {
            Ok(list) => {
                ok_engines.insert(engine.name.clone());
                let weight = if qi == 0 { engine.weight } else { engine.weight * FAN_OUT_WEIGHT };
                per_engine.push((engine.name.clone(), weight, list));
            }
            // Note: we log the engine and error but never the query text.
            Err(err) => {
                tracing::warn!(engine = %engine.name, error = %err, "engine failed");
                if !failures.iter().any(|(n, _)| *n == engine.name) {
                    failures.push((engine.name.clone(), err.to_string()));
                }
            }
        }
    }
    // An engine that answered some queries isn't reported as failed.
    for (engine, message) in failures {
        if !ok_engines.contains(&engine) {
            errors.push(EngineError { engine, message });
        }
    }

    let mut results = merge(per_engine);
    results.truncate(settings.max_results.max(1));
    SearchOutcome { results, errors, took_ms: started.elapsed().as_millis(), notices }
}

/// Constant from the original RRF paper (Cormack et al., 2009). It damps the
/// advantage of the very top ranks so agreement between engines matters more
/// than any single engine's #1.
const RRF_K: f64 = 60.0;

/// Merge per-engine result lists with weighted reciprocal-rank fusion.
///
/// `score(url) = Σ_engines weight / (RRF_K + rank)` with 1-based ranks.
/// Duplicates (same [`normalize_url`]) are folded together; the longest
/// snippet wins because it is usually the most informative.
pub fn merge(per_engine: Vec<(String, f64, Vec<RawResult>)>) -> Vec<SearchResult> {
    let mut by_key: HashMap<String, SearchResult> = HashMap::new();
    // Remember first-seen order to break score ties deterministically.
    let mut order: Vec<String> = Vec::new();

    for (engine, weight, list) in per_engine {
        let mut seen_in_this_engine = std::collections::HashSet::new();
        for (idx, r) in list.into_iter().enumerate() {
            let Some(key) = normalize_url(&r.url) else { continue };
            // An engine listing the same URL twice should only count once.
            if !seen_in_this_engine.insert(key.clone()) {
                continue;
            }
            let contribution = weight / (RRF_K + (idx as f64 + 1.0));
            match by_key.get_mut(&key) {
                Some(existing) => {
                    existing.score += contribution;
                    if !existing.engines.contains(&engine) {
                        existing.engines.push(engine.clone());
                    }
                    if r.snippet.len() > existing.snippet.len() {
                        existing.snippet = r.snippet;
                    }
                    if existing.title.is_empty() {
                        existing.title = r.title;
                    }
                }
                None => {
                    order.push(key.clone());
                    by_key.insert(
                        key,
                        SearchResult {
                            title: r.title,
                            url: r.url,
                            snippet: r.snippet,
                            engines: vec![engine.clone()],
                            score: contribution,
                        },
                    );
                }
            }
        }
    }

    let mut out: Vec<(usize, SearchResult)> =
        order.into_iter().enumerate().filter_map(|(i, k)| by_key.remove(&k).map(|r| (i, r))).collect();
    out.sort_by(|(ia, a), (ib, b)| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal).then(ia.cmp(ib)));
    out.into_iter().map(|(_, r)| r).collect()
}

/// Canonical form of a URL used only for de-duplication (the original URL is
/// what we display and link to).
///
/// * only http/https are accepted (filters `javascript:` and friends)
/// * host lower-cased, leading `www.` dropped
/// * fragment dropped, trailing `/` dropped
/// * common tracking parameters (`utm_*`, `fbclid`, `gclid`, ...) dropped
pub fn normalize_url(raw: &str) -> Option<String> {
    let mut u = url::Url::parse(raw.trim()).ok()?;
    if u.scheme() != "http" && u.scheme() != "https" {
        return None;
    }
    u.set_fragment(None);
    let kept: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| {
            let k = k.to_ascii_lowercase();
            !(k.starts_with("utm_") || matches!(k.as_str(), "fbclid" | "gclid" | "mc_cid" | "mc_eid" | "ref_src"))
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.is_empty() {
        u.set_query(None);
    } else {
        u.query_pairs_mut().clear().extend_pairs(kept);
    }
    let host = u.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    let path = u.path().trim_end_matches('/');
    let query = u.query().map(|q| format!("?{q}")).unwrap_or_default();
    // Scheme is ignored on purpose: http and https copies are the same page.
    Some(format!("{host}{path}{query}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(url: &str, snippet: &str) -> RawResult {
        RawResult { title: url.to_string(), url: url.to_string(), snippet: snippet.to_string() }
    }

    #[test]
    fn normalize_folds_trivial_differences() {
        let a = normalize_url("https://www.Example.com/a/?utm_source=x#frag").unwrap();
        let b = normalize_url("http://example.com/a").unwrap();
        assert_eq!(a, b);
        assert_ne!(normalize_url("https://example.com/a?id=1"), normalize_url("https://example.com/a?id=2"));
    }

    #[test]
    fn normalize_rejects_non_http() {
        assert!(normalize_url("javascript:alert(1)").is_none());
        assert!(normalize_url("not a url").is_none());
    }

    #[test]
    fn rrf_rewards_agreement_between_engines() {
        // "b" is #2 on both engines; "a" is #1 on only one. Agreement wins.
        let merged = merge(vec![
            ("e1".into(), 1.0, vec![r("https://a.com", "a"), r("https://b.com", "b")]),
            ("e2".into(), 1.0, vec![r("https://c.com", "c"), r("https://b.com", "b-longer snippet")]),
        ]);
        assert_eq!(merged[0].url, "https://b.com");
        assert_eq!(merged[0].engines, vec!["e1", "e2"]);
        assert_eq!(merged[0].snippet, "b-longer snippet", "longest snippet kept");
        assert_eq!(merged.len(), 3);
    }

    #[test]
    fn weight_boosts_an_engine() {
        let merged = merge(vec![
            ("low".into(), 1.0, vec![r("https://low.com", "")]),
            ("high".into(), 2.0, vec![r("https://high.com", "")]),
        ]);
        assert_eq!(merged[0].url, "https://high.com");
    }

    #[test]
    fn duplicates_within_one_engine_count_once() {
        let merged = merge(vec![(
            "e".into(),
            1.0,
            vec![r("https://a.com/", ""), r("https://www.a.com", ""), r("https://z.com", "")],
        )]);
        assert_eq!(merged.len(), 2);
        assert!((merged[0].score - 1.0 / 61.0).abs() < 1e-12);
    }

    #[tokio::test]
    async fn search_all_reports_engine_errors_without_failing() {
        let engines = vec![
            EngineConfig {
                name: "mock".into(),
                kind: EngineKind::Mock,
                enabled: true,
                weight: 1.0,
                base_url: None,
                api_key: None,
                api_key_env: None,
                self_routed: false,
            },
            EngineConfig {
                name: "broken-searx".into(),
                kind: EngineKind::Searxng,
                enabled: true,
                weight: 1.0,
                // Nothing listens on port 9 (discard) on loopback in CI.
                base_url: Some("http://127.0.0.1:9".into()),
                api_key: None,
                api_key_env: None,
                self_routed: false,
            },
        ];
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let out = search_all(&engines, &SearchConfig::default(), &client, LocalEngines::SameRoute, "rust").await;
        assert!(!out.results.is_empty());
        assert_eq!(out.errors.len(), 1);
        assert_eq!(out.errors[0].engine, "broken-searx");
    }

    fn searx(name: &str, base: &str, self_routed: bool) -> EngineConfig {
        EngineConfig {
            name: name.into(),
            kind: EngineKind::Searxng,
            enabled: true,
            weight: 1.0,
            base_url: Some(base.into()),
            api_key: None,
            api_key_env: None,
            self_routed,
        }
    }

    async fn searx_server(url: &str) -> wiremock::MockServer {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"results": [{"url": url, "title": "t", "content": "c"}]})),
            )
            .mount(&server)
            .await;
        server
    }

    /// On a tunnel route, an engine on this server goes direct (a tunnel can't
    /// reach it) with a notice, while external engines still use the tunnel.
    #[tokio::test]
    async fn local_engines_go_direct_with_a_notice_and_external_ones_use_the_tunnel() {
        let local = searx_server("https://local-result.example").await;
        // Stands in for the tunnel: an HTTP proxy that answers like SearXNG.
        let tunnel = searx_server("https://remote-result.example").await;
        let tunnel_client =
            reqwest::Client::builder().proxy(reqwest::Proxy::all(tunnel.uri()).unwrap()).build().unwrap();
        let direct = reqwest::Client::builder().no_proxy().build().unwrap();
        let engines = vec![searx("bundled", &local.uri(), false), searx("public", "http://searx.example.org", false)];

        let local_mode = LocalEngines::Direct { client: &direct, route: "vpn" };
        let out = search_all(&engines, &SearchConfig::default(), &tunnel_client, local_mode, "q").await;
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(out.results.len(), 2);
        assert_eq!(local.received_requests().await.unwrap().len(), 1, "local engine reached directly");
        let via_tunnel = tunnel.received_requests().await.unwrap();
        assert_eq!(via_tunnel.len(), 1, "only the external engine used the tunnel");
        assert_eq!(via_tunnel[0].headers["host"], "searx.example.org");
        assert_eq!(out.notices.len(), 1);
        assert!(out.notices[0].contains("bundled") && out.notices[0].contains("not through vpn"), "{:?}", out.notices);
    }

    /// Incognito with require_tunnel: local engines are skipped (fail closed)
    /// unless marked self_routed.
    #[tokio::test]
    async fn strict_mode_skips_local_engines_unless_self_routed() {
        let local = searx_server("https://local-result.example").await;
        let routed = searx_server("https://routed-result.example").await;
        let direct = reqwest::Client::builder().no_proxy().build().unwrap();
        let engines = vec![searx("bundled", &local.uri(), false), searx("routed", &routed.uri(), true)];

        let strict = LocalEngines::Skip { client: &direct, route: "vpn" };
        let out = search_all(&engines, &SearchConfig::default(), &direct, strict, "q").await;
        assert!(local.received_requests().await.unwrap().is_empty(), "skipped engine never contacted");
        assert_eq!(out.errors.len(), 1);
        assert_eq!(out.errors[0].engine, "bundled");
        assert!(out.errors[0].message.starts_with("skipped"), "{}", out.errors[0].message);
        assert_eq!(out.results.len(), 1);
        assert_eq!(out.results[0].url, "https://routed-result.example");
        assert!(out.notices.is_empty(), "self_routed engines need no warning");
    }

    /// Query fan-out: every engine answers every query, the lists merge, and
    /// an engine is only reported failed if it failed for every query.
    #[tokio::test]
    async fn search_many_merges_all_queries() {
        let engines = vec![EngineConfig {
            name: "mock".into(),
            kind: EngineKind::Mock,
            enabled: true,
            weight: 1.0,
            base_url: None,
            api_key: None,
            api_key_env: None,
            self_routed: false,
        }];
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let settings = SearchConfig { max_results: 100, ..SearchConfig::default() };
        let one = search_all(&engines, &settings, &client, LocalEngines::SameRoute, "rust").await;
        let many = search_many(
            &engines,
            &settings,
            &client,
            LocalEngines::SameRoute,
            &["rust".into(), "tokio runtime".into()],
        )
        .await;
        assert!(many.errors.is_empty());
        assert!(many.results.len() > one.results.len(), "{} vs {}", many.results.len(), one.results.len());
        // The question's own results still rank first.
        assert_eq!(many.results[0].url, one.results[0].url);
    }
}
