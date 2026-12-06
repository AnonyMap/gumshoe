//! "Research" mode: long, iterative reports from Local Deep Research (LDR,
//! <https://github.com/LearningCircuit/local-deep-research>), which runs in
//! its own container (compose profile `research`).
//!
//! How the pieces fit:
//!   * Gumshoe → LDR: LDR's own web API (session cookie + CSRF token, the same
//!     flow as LDR's Python client): log in as Gumshoe's LDR account
//!     (registered on first use), start a research, poll its status and log,
//!     fetch the report, stream it to the browser.
//!   * LDR → Gumshoe: LDR's SearXNG engine points at `/searxng/<token>`
//!     ([`searxng_search`]), so LDR searches with *your* engines through *your*
//!     route. Which pages LDR then opens itself is `research.read_pages`.
//!   * Model: the endpoint Hermes uses (or the AI provider, when that is a
//!     model endpoint), passed per research, so Settings → AI applies here too.
//!
//! Privacy: LDR stores every report in its own (encrypted) database, so
//! Research is never available in incognito (policy R6). Nothing here logs the
//! question (invariant 2).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::ai::{AnswerEvent, Deps, Tx, send};
use crate::config::{Config, ProviderConfig, ProviderKind, ResearchDepth, resolve_secret};
use crate::store::SourceRef;

/// How often the status is polled.
const POLL: Duration = Duration::from_secs(2);

/// A logged-in LDR session: cookies by name + the API CSRF token.
#[derive(Clone, Default)]
struct Session {
    cookies: BTreeMap<String, String>,
    csrf: String,
}

impl Session {
    fn cookie_header(&self) -> String {
        self.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ")
    }

    /// Take `Set-Cookie` headers into the jar (name=value only; attributes
    /// don't matter for a server-to-server client).
    fn absorb(&mut self, resp: &reqwest::Response) {
        for v in resp.headers().get_all(reqwest::header::SET_COOKIE) {
            if let Some((name, value)) =
                v.to_str().ok().and_then(|s| s.split(';').next()).and_then(|kv| kv.split_once('='))
            {
                self.cookies.insert(name.trim().to_string(), value.trim().to_string());
            }
        }
    }
}

/// One cached session (LDR rate-limits logins), with the `base_url` and
/// account it belongs to, so a settings change never reuses a stale one.
static SESSION: Mutex<Option<(String, Session)>> = Mutex::const_new(None);

/// The `csrf_token` hidden input of an LDR form page.
fn form_csrf(html: &str) -> Option<String> {
    let at = html.find("name=\"csrf_token\"")?;
    let tag_start = html[..at].rfind('<')?;
    let tag_end = at + html[at..].find('>')?;
    let tag = &html[tag_start..tag_end];
    let v = tag.find("value=\"")? + 7;
    Some(tag[v..v + tag[v..].find('"')?].to_string())
}

struct Ldr<'a> {
    /// Never follows redirects: login answers 302 and we need its cookies.
    http: reqwest::Client,
    base: &'a str,
    user: &'a str,
    password: String,
}

impl Ldr<'_> {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base.trim_end_matches('/'))
    }

    /// GET a form page and submit it; true if LDR answered with a redirect
    /// (its way of saying "done").
    async fn submit_form(&self, s: &mut Session, path: &str, fields: &[(&str, &str)]) -> anyhow::Result<bool> {
        let page = self.http.get(self.url(path)).header("Cookie", s.cookie_header()).send().await?;
        s.absorb(&page);
        let html = page.text().await?;
        let csrf =
            form_csrf(&html).ok_or_else(|| anyhow::anyhow!("no CSRF token on {path}: is this Local Deep Research?"))?;
        let mut form: Vec<(&str, &str)> = fields.to_vec();
        form.push(("csrf_token", &csrf));
        let resp = self.http.post(self.url(path)).header("Cookie", s.cookie_header()).form(&form).send().await?;
        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            anyhow::bail!(
                "Local Deep Research is rate-limiting logins (5 per 15 minutes unless LDR_SECURITY_RATE_LIMIT_LOGIN is raised, as deploy/compose.yaml does); try again later"
            );
        }
        s.absorb(&resp);
        Ok(resp.status().is_redirection())
    }

    /// Log in (registering Gumshoe's account the first time).
    async fn login(&self) -> anyhow::Result<Session> {
        let mut s = Session::default();
        let creds = [("username", self.user), ("password", self.password.as_str())];
        if !self.submit_form(&mut s, "/auth/login", &creds).await? {
            let mut r = Session::default();
            let registered = self
                .submit_form(
                    &mut r,
                    "/auth/register",
                    &[
                        ("username", self.user),
                        ("password", &self.password),
                        ("confirm_password", &self.password),
                        ("acknowledge", "true"),
                    ],
                )
                .await?;
            s = Session::default();
            if !registered || !self.submit_form(&mut s, "/auth/login", &creds).await? {
                anyhow::bail!(
                    "Local Deep Research refused Gumshoe's login (account {:?}). If that account was created with \
                     another password, delete LDR's data volume or set research.password to the old one.",
                    self.user
                );
            }
        }
        let resp = self.http.get(self.url("/auth/csrf-token")).header("Cookie", s.cookie_header()).send().await?;
        s.absorb(&resp);
        s.csrf = resp.json::<Value>().await?["csrf_token"].as_str().unwrap_or_default().to_string();
        Ok(s)
    }

    async fn session(&self, fresh: bool) -> anyhow::Result<Session> {
        let key = format!("{} {}", self.base, self.user);
        let mut cached = SESSION.lock().await;
        if fresh || cached.as_ref().is_none_or(|(k, _)| *k != key) {
            *cached = Some((key, self.login().await?));
        }
        Ok(cached.as_ref().map(|(_, s)| s.clone()).expect("set above"))
    }

    fn req(&self, s: &Session, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, self.url(path))
            .header("Cookie", s.cookie_header())
            .header("X-CSRF-Token", &s.csrf)
            .header("Accept", "application/json")
    }

    /// Change one of Gumshoe's LDR user settings.
    async fn set(&self, s: &Session, key: &str, value: Value) -> anyhow::Result<()> {
        let r = self
            .req(s, reqwest::Method::PUT, &format!("/settings/api/{key}"))
            .json(&json!({"value": value}))
            .send()
            .await?;
        let status = r.status();
        if status.is_success() {
            return Ok(());
        }
        let body = r.text().await.unwrap_or_default();
        // Pinned by LDR_* environment variables in the LDR container: the
        // operator's choice wins (and per-research fields still apply).
        if status == reqwest::StatusCode::FORBIDDEN && body.contains("environment-locked") {
            tracing::info!("Local Deep Research setting {key} is set by its environment; leaving it");
            return Ok(());
        }
        anyhow::bail!("Local Deep Research rejected setting {key}: HTTP {status}")
    }
}

/// The model endpoint research uses: Hermes's model when Hermes answers,
/// else the AI provider itself. `None` = the demo's mock model.
fn model_endpoint(cfg: &Config) -> anyhow::Result<Option<ProviderConfig>> {
    let name = cfg.ai.default_provider.clone().unwrap_or_default();
    let p = cfg.provider(&name).or_else(|| cfg.providers.first()).ok_or_else(|| anyhow::anyhow!("no AI configured"))?;
    match p.kind {
        ProviderKind::Openai => Ok(Some(p.clone())),
        ProviderKind::Mock => Ok(None),
        ProviderKind::Hermes => {
            let m = p
                .hermes
                .as_deref()
                .and_then(|n| cfg.hermes_instance(n))
                .and_then(|h| h.managed.as_ref())
                .ok_or_else(|| anyhow::anyhow!("Research needs a model endpoint; pick one in Settings → AI"))?;
            Ok(Some(crate::hermes::managed::provider_for(cfg, m)?.clone()))
        }
    }
}

/// Run one research and stream it to the browser.
pub async fn run(deps: &Deps<'_>, query: &str, tx: &Tx) -> anyhow::Result<()> {
    let cfg = deps.cfg;
    let r = &cfg.research;
    if r.base_url.starts_with("mock:") {
        return demo(query, tx).await;
    }
    let Some(endpoint) = model_endpoint(cfg)? else {
        return demo(query, tx).await;
    };
    send(
        tx,
        AnswerEvent::Backend { label: format!("Local Deep Research using {} ({})", endpoint.name, endpoint.model) },
    )
    .await?;
    send(tx, AnswerEvent::Status { message: "Connecting to Local Deep Research…".into() }).await?;

    let ldr = Ldr {
        // Same direct, cookie-less, no-redirect client as page fetching.
        http: deps.egress.route(cfg, "direct").await?.fetch_client,
        base: &r.base_url,
        user: &r.username,
        password: resolve_secret(&r.password, &r.password_env)
            .ok_or_else(|| anyhow::anyhow!("research.password is not set (GUMSHOE_RESEARCH_PASSWORD)"))?,
    };
    let mut s = ldr.session(false).await?;
    // A cached session may have expired: one retry with a fresh login.
    let key = resolve_secret(&endpoint.api_key, &endpoint.api_key_env);
    let configure = |s: Session| {
        let ldr = &ldr;
        let endpoint = &endpoint;
        let key = key.clone();
        async move {
            // The key only goes to the endpoint it belongs to: LDR sends
            // llm.openai_endpoint.api_key only to llm.openai_endpoint.url.
            ldr.set(&s, "llm.openai_endpoint.url", json!(endpoint.base_url)).await?;
            ldr.set(&s, "llm.openai_endpoint.api_key", json!(key.unwrap_or_default())).await?;
            let fetch = if cfg.research.read_pages { "summary_focus_query" } else { "disabled" };
            ldr.set(&s, "search.fetch.mode", json!(fetch)).await
        }
    };
    if configure(s.clone()).await.is_err() {
        s = ldr.session(true).await?;
        configure(s.clone()).await?;
    }

    let depth = match r.depth {
        ResearchDepth::Quick => "quick",
        ResearchDepth::Detailed => "detailed",
    };
    let started: Value = ldr
        .req(&s, reqwest::Method::POST, "/api/start_research")
        .json(&json!({
            "query": query,
            "mode": depth,
            "model_provider": "openai_endpoint",
            "model": endpoint.model,
            "custom_endpoint": endpoint.base_url,
            "search_engine": "searxng",
        }))
        .send()
        .await?
        .json()
        .await?;
    let id = started["research_id"]
        .as_str()
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Local Deep Research did not start: {}",
                started["message"].as_str().unwrap_or("no reason given")
            )
        })?
        .to_string();

    let deadline = Instant::now() + Duration::from_secs(r.timeout_secs.max(60));
    let mut last_log = String::new();
    loop {
        tokio::time::sleep(POLL).await;
        // The browser left (or time is up): stop LDR's work too.
        if tx.is_closed() || Instant::now() > deadline {
            let _ = ldr.req(&s, reqwest::Method::POST, &format!("/api/terminate/{id}")).send().await;
            if tx.is_closed() {
                return Ok(());
            }
            anyhow::bail!("Research took longer than {} minutes and was stopped", r.timeout_secs / 60);
        }
        let status: Value =
            ldr.req(&s, reqwest::Method::GET, &format!("/api/research/{id}/status")).send().await?.json().await?;
        // The latest log line, shown as a step (best effort).
        let logs: Value =
            match ldr.req(&s, reqwest::Method::GET, &format!("/api/research/{id}/logs?limit=1")).send().await {
                Ok(r) => r.json().await.unwrap_or(Value::Null),
                Err(_) => Value::Null,
            };
        let message = logs.as_array().and_then(|a| a.last()).and_then(|l| l["message"].as_str()).unwrap_or("").trim();
        if !message.is_empty() && message != last_log {
            last_log = message.to_string();
            send(tx, AnswerEvent::Step { tool: "research".into(), detail: crate::text::truncate_chars(message, 200) })
                .await?;
        }
        match status["status"].as_str().unwrap_or("") {
            "completed" => break,
            "failed" | "error" | "cancelled" | "suspended" => {
                let why =
                    status["metadata"]["error"].as_str().or(status["error"].as_str()).unwrap_or("no reason given");
                anyhow::bail!("Local Deep Research stopped: {why}");
            }
            _ => {
                let pct = status["progress"].as_f64().map(|p| format!(" {p:.0}%")).unwrap_or_default();
                send(tx, AnswerEvent::Status { message: format!("Researching{pct}… (this takes a few minutes)") })
                    .await?;
            }
        }
    }

    let report: Value = ldr.req(&s, reqwest::Method::GET, &format!("/api/report/{id}")).send().await?.json().await?;
    let sources: Vec<SourceRef> = report["sources"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| {
                    let url = v["url"].as_str().or(v["link"].as_str()).or(v.as_str())?.to_string();
                    Some((v["title"].as_str().unwrap_or(&url).to_string(), url))
                })
                .enumerate()
                .map(|(i, (title, url))| SourceRef { index: i + 1, title, url })
                .collect()
        })
        .unwrap_or_default();
    if !sources.is_empty() {
        send(tx, AnswerEvent::Sources { sources }).await?;
    }
    let text = report["content"].as_str().or(report["summary"].as_str()).unwrap_or("").to_string();
    if text.trim().is_empty() {
        anyhow::bail!("Local Deep Research finished without a report");
    }
    stream_text(tx, &text).await
}

/// For `gumshoe doctor`: can Gumshoe log in to LDR, and is the search
/// token that LDR uses set?
pub async fn check(egress: &crate::egress::EgressManager, cfg: &Config) -> anyhow::Result<String> {
    let r = &cfg.research;
    if resolve_secret(&r.search_token, &r.search_token_env).is_none_or(|t| t.is_empty()) {
        anyhow::bail!(
            "research.search_token is not set (GUMSHOE_RESEARCH_SEARCH_TOKEN): LDR can't search through Gumshoe"
        );
    }
    let ldr = Ldr {
        http: egress.route(cfg, "direct").await?.fetch_client,
        base: &r.base_url,
        user: &r.username,
        password: resolve_secret(&r.password, &r.password_env)
            .ok_or_else(|| anyhow::anyhow!("research.password is not set (GUMSHOE_RESEARCH_PASSWORD)"))?,
    };
    // Reuse a cached session if there is one: LDR rate-limits logins.
    ldr.session(false).await.map_err(|e| anyhow::anyhow!("{}: {e}", r.base_url))?;
    Ok(format!("logged in to Local Deep Research at {} as {}", r.base_url, r.username))
}

/// Send a finished text as a few deltas, so the page renders progressively.
async fn stream_text(tx: &Tx, text: &str) -> anyhow::Result<()> {
    let mut chunk = String::new();
    for line in text.split_inclusive('\n') {
        chunk.push_str(line);
        if chunk.len() > 400 {
            send(tx, AnswerEvent::Delta { text: std::mem::take(&mut chunk) }).await?;
        }
    }
    if !chunk.is_empty() {
        send(tx, AnswerEvent::Delta { text: chunk }).await?;
    }
    Ok(())
}

/// Demo mode / Pages preview: what a research run looks like, without LDR.
async fn demo(query: &str, tx: &Tx) -> anyhow::Result<()> {
    send(tx, AnswerEvent::Backend { label: "Local Deep Research (demo)".into() }).await?;
    for (pct, step) in [
        (10, "Generating questions to research"),
        (35, "Searching through Gumshoe: 3 queries"),
        (60, "Reading and summarising 6 sources"),
        (85, "Writing the report"),
    ] {
        tokio::time::sleep(Duration::from_millis(350)).await;
        send(tx, AnswerEvent::Step { tool: "research".into(), detail: step.into() }).await?;
        send(tx, AnswerEvent::Status { message: format!("Researching {pct}%… (this takes a few minutes)") }).await?;
    }
    let text = format!(
        "# {query}\n\n## Summary\n\nA research report on **{query}**, written by Local Deep Research after several rounds of \
         searching and reading. In a real install this takes a few minutes and cites every claim.\n\n## Findings\n\n\
         - Each round asks new sub-questions based on what the previous round found.\n\
         - Searches go through Gumshoe, so they use your engines and your route.\n\n\
         _Demo output: install Local Deep Research with `./install.sh --research` for real reports._\n"
    );
    stream_text(tx, &text).await
}

/// `GET /searxng/<token>/search?q=…&format=json`: a SearXNG-compatible search
/// endpoint for LDR, answered with Gumshoe's engines through the normal
/// route. JSON only (LDR is configured with `result_format = json`).
pub async fn searxng_search(state: &crate::state::SharedState, q: &str) -> anyhow::Result<Value> {
    let cfg = state.config();
    let route = state.egress.route(&cfg, &cfg.egress.default_route).await?;
    let direct = state.egress.client_for(&crate::egress::ProxyTarget::Direct).await?;
    let local = crate::search::LocalEngines::for_route(&route, &direct, false);
    let o = crate::search::search_all(&cfg.engines, &cfg.search, &route.client, local, q).await;
    Ok(json!({
        "query": q,
        "number_of_results": o.results.len(),
        "results": o.results.iter().map(|r| json!({
            "url": r.url, "title": r.title, "content": r.snippet,
            "engine": r.engines.first().cloned().unwrap_or_else(|| "gumshoe".into()), "category": "general",
        })).collect::<Vec<_>>(),
        "unresponsive_engines": o.errors.iter().map(|e| json!([e.engine, e.message])).collect::<Vec<_>>(),
    }))
}

/// Is `presented` the configured search token? Constant-time.
pub fn search_token_ok(cfg: &Config, presented: &str) -> bool {
    resolve_secret(&cfg.research.search_token, &cfg.research.search_token_env)
        .is_some_and(|t| !t.is_empty() && crate::egress::gateway::constant_time_eq(t.as_bytes(), presented.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_form_csrf_token() {
        let html = r#"<form><input type="hidden" name="csrf_token" value="abc.123"/></form>"#;
        assert_eq!(form_csrf(html).as_deref(), Some("abc.123"));
        let swapped = r#"<input value="xyz" type="hidden" name="csrf_token">"#;
        assert_eq!(form_csrf(swapped).as_deref(), Some("xyz"));
        assert_eq!(form_csrf("<p>nothing</p>"), None);
    }
}
