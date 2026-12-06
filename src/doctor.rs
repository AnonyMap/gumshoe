//! `gumshoe doctor`: end-to-end health check of a deployment.
//!
//! Run it inside the Gumshoe container after installing or changing
//! settings:
//!
//! ```text
//! podman exec gumshoe gumshoe doctor          # everything, incl. an agent round trip
//! podman exec gumshoe gumshoe doctor --quick  # skip the slow model/agent calls
//! ```
//!
//! Every check prints one line, `PASS`/`WARN`/`FAIL`, with what to do on
//! failure. The exit code is non-zero if any check failed, so install
//! scripts and agents can rely on it.
//!
//! The agent check asks each Hermes instance to call Gumshoe's `web_search`
//! tool once. Seeing that tool call proves the whole chain: Gumshoe →
//! Hermes API → model → Hermes MCP client → Gumshoe `/mcp`. (For the
//! incognito instance the search itself is refused outside an incognito run,
//! by design; the tool *call* is what the check looks for.)

use std::time::Duration;

use futures::StreamExt;

use crate::config::{Config, HermesConfig, HermesKind, ProviderKind, TunnelKind, resolve_secret};
use crate::egress::ProxyTarget;
use crate::hermes;
use crate::llm::{ChatEndpoint, ChatMessage, LlmEvent};
use crate::search;
use crate::state::SharedState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pass,
    Warn,
    Fail,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Check {
    pub status: Status,
    pub name: String,
    pub detail: String,
}

impl Check {
    fn pass(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { status: Status::Pass, name: name.into(), detail: detail.into() }
    }
    fn warn(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { status: Status::Warn, name: name.into(), detail: detail.into() }
    }
    fn fail(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { status: Status::Fail, name: name.into(), detail: detail.into() }
    }
}

/// Run all checks. `deep` adds the model completion and agent round trips.
pub async fn run(state: &SharedState, deep: bool) -> Vec<Check> {
    let cfg = state.config();
    let mut out = Vec::new();

    out.push(check_data_dir(&cfg));
    out.push(check_auth(&cfg));
    out.extend(check_secrets(state, &cfg));
    out.extend(check_engines(state, &cfg).await);
    if deep {
        out.push(check_model(state, &cfg).await);
    }
    for r in hermes::managed::write_seeds(&cfg) {
        out.push(if r.ok {
            Check::pass(format!("hermes {} config", r.instance), "generated from Gumshoe settings")
        } else {
            Check::fail(format!("hermes {} config", r.instance), r.message)
        });
    }
    for inst in cfg.hermes.iter().filter(|h| h.kind == HermesKind::Hermes) {
        let api = check_hermes_api(state, inst).await;
        let reachable = api.status != Status::Fail;
        out.push(api);
        // The agent round trip only makes sense once the API answers.
        if deep && reachable {
            out.push(check_agent(state, &cfg, inst).await);
        }
    }
    // Research mode (Local Deep Research), when installed.
    if cfg.research.enabled && !cfg.research.base_url.starts_with("mock:") {
        out.push(match crate::research::check(&state.egress, &cfg).await {
            Ok(m) => Check::pass("research", m),
            Err(e) => Check::fail(
                "research",
                format!("{e}. Is the gumshoe-research container running? (./install.sh --research)"),
            ),
        });
    }
    out
}

pub fn check_data_dir(cfg: &Config) -> Check {
    let probe = cfg.server.data_dir.join(".doctor-write-test");
    match std::fs::write(&probe, b"ok").and_then(|_| std::fs::remove_file(&probe)) {
        Ok(()) => Check::pass("data directory", format!("{} is writable", cfg.server.data_dir.display())),
        Err(e) => Check::fail(
            "data directory",
            format!("{} is not writable: {e}{}", cfg.server.data_dir.display(), crate::config::permission_hint(&e)),
        ),
    }
}

fn check_auth(cfg: &Config) -> Check {
    use crate::config::AuthMode;
    match cfg.auth.mode {
        AuthMode::Password if crate::auth::password_hash(cfg).is_some() => Check::pass("login", "password set"),
        AuthMode::Password => {
            Check::fail("login", "no password hash: set GUMSHOE_PASSWORD_HASH (gumshoe hash-password) and restart")
        }
        AuthMode::Proxy => Check::warn(
            "login",
            format!("trusting the {} header: only expose Gumshoe through the proxy", cfg.auth.proxy_user_header),
        ),
        AuthMode::None => Check::warn("login", "no login: anyone who can reach Gumshoe can use it"),
    }
}

fn check_secrets(state: &SharedState, cfg: &Config) -> Vec<Check> {
    let mut out = Vec::new();
    let has_hermes = cfg.hermes.iter().any(|h| h.kind == HermesKind::Hermes);
    if has_hermes && cfg.mcp.enabled {
        let normal = resolve_secret(&cfg.mcp.token, &cfg.mcp.token_env).is_some();
        let incog = resolve_secret(&cfg.mcp.incognito_token, &cfg.mcp.incognito_token_env).is_some();
        let needs_incog = cfg.hermes.iter().any(|h| h.ephemeral && h.kind == HermesKind::Hermes);
        if normal && (incog || !needs_incog) {
            out.push(Check::pass("MCP tokens", "set"));
        } else {
            out.push(Check::fail(
                "MCP tokens",
                "GUMSHOE_MCP_TOKEN / GUMSHOE_MCP_INCOGNITO_TOKEN missing from the environment",
            ));
        }
    }
    if cfg.gateway.enabled {
        out.push(if state.gateway.is_some() {
            Check::pass("incognito gateway", format!("configured on {}", cfg.gateway.bind))
        } else {
            Check::fail("incognito gateway", "enabled but GUMSHOE_GATEWAY_TOKEN is missing, so it is not running")
        });
    }
    if cfg.tunnels.iter().any(|t| t.kind == TunnelKind::Wireguard) {
        let bin = &cfg.egress.wireproxy_bin;
        let found = bin.is_absolute() && bin.exists()
            || std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(bin).exists()));
        out.push(if found {
            Check::pass("wireproxy", format!("{} found", bin.display()))
        } else {
            Check::fail("wireproxy", format!("{} not found; WireGuard tunnels cannot start", bin.display()))
        });
    }
    out
}

async fn check_engines(state: &SharedState, cfg: &Config) -> Vec<Check> {
    let route = match state.egress.route(cfg, &cfg.egress.default_route).await {
        Ok(r) => r,
        Err(e) => return vec![Check::fail("default route", format!("{}: {e}", cfg.egress.default_route))],
    };
    let mut out = Vec::new();
    let direct = match state.egress.client_for(&ProxyTarget::Direct).await {
        Ok(c) => c,
        Err(e) => return vec![Check::fail("direct egress", format!("{e}"))],
    };
    for engine in cfg.engines.iter().filter(|e| e.enabled) {
        let outcome = search::search_all(
            std::slice::from_ref(engine),
            &cfg.search,
            &route.client,
            search::LocalEngines::for_route(&route, &direct, false),
            "open source search engine",
        )
        .await;
        let name = format!("engine {}", engine.name);
        out.push(match (outcome.results.len(), outcome.errors.first()) {
            (n, _) if n > 0 => Check::pass(name, format!("{n} results")),
            (_, Some(e)) => Check::fail(name, e.message.clone()),
            _ => Check::warn(name, "answered with no results"),
        });
    }
    if out.is_empty() {
        out.push(Check::fail("engines", "no search engine is enabled"));
    }
    out
}

async fn check_model(state: &SharedState, cfg: &Config) -> Check {
    let name = cfg.ai.default_provider.clone().or_else(|| cfg.providers.first().map(|p| p.name.clone()));
    let Some(mut p) = name.and_then(|n| cfg.provider(&n).cloned()) else {
        return Check::fail("model", "no model provider configured");
    };
    // AI = Hermes: check the model endpoint that Hermes instance uses (the
    // Hermes side is checked separately below).
    if p.kind == ProviderKind::Hermes {
        let inst = p.hermes.as_deref().and_then(|n| cfg.hermes_instance(n));
        if inst.is_some_and(|h| h.kind == HermesKind::Mock) {
            return Check::warn("model", "demo Hermes: canned answers");
        }
        let managed = inst.and_then(|h| h.managed.as_ref());
        match managed.map(|m| hermes::managed::provider_for(cfg, m)) {
            Some(Ok(mp)) => p = mp.clone(),
            Some(Err(e)) => return Check::fail("model", e.to_string()),
            None => return Check::pass("model", "answers come from an external Hermes (it uses its own model)"),
        }
    }
    let label = format!("model {}", p.name);
    if p.kind == ProviderKind::Mock {
        return Check::warn(label, "demo mock model");
    }
    let http = match state.egress.client_for(&ProxyTarget::Direct).await {
        Ok(c) => c,
        Err(e) => return Check::fail(label, e.to_string()),
    };
    let ep = ChatEndpoint::for_provider(&p, http, Duration::from_secs(cfg.ai.request_timeout_secs.max(30)));
    match ep.complete(&[ChatMessage::user("Reply with the single word OK.")]).await {
        Ok(text) if !text.trim().is_empty() => Check::pass(label, format!("{} answered", p.model)),
        Ok(_) => Check::warn(label, "answered with empty text"),
        Err(e) => Check::fail(
            label,
            format!("{e} (base_url {}; from inside containers the host is host.containers.internal)", p.base_url),
        ),
    }
}

/// What a quick look at a Hermes API server found. Used by `doctor` and by
/// the status pill in the UI (`/api/status`).
#[derive(Debug, Clone, serde::Serialize)]
pub struct HermesProbe {
    pub name: String,
    pub ephemeral: bool,
    /// `/health` answered.
    pub reachable: bool,
    /// `/v1/models` accepted our key.
    pub key_ok: bool,
    /// The model alias Gumshoe asks for (managed instances).
    pub model: Option<String>,
    /// Whether the running Hermes has loaded that alias (`None` = not checked).
    pub model_loaded: Option<bool>,
    /// User-facing explanation when something is wrong.
    pub detail: String,
}

impl HermesProbe {
    pub fn ok(&self) -> bool {
        self.reachable && self.key_ok && self.model_loaded != Some(false)
    }
}

pub async fn probe_hermes(client: &reqwest::Client, inst: &HermesConfig) -> HermesProbe {
    let model =
        inst.model.clone().filter(|m| !m.is_empty()).or_else(|| inst.managed.as_ref().and_then(|m| m.provider.clone()));
    let mut p = HermesProbe {
        name: inst.name.clone(),
        ephemeral: inst.ephemeral,
        reachable: false,
        key_ok: false,
        model: model.clone(),
        model_loaded: None,
        detail: String::new(),
    };
    if inst.kind == HermesKind::Mock {
        p.reachable = true;
        p.key_ok = true;
        p.detail = "demo".into();
        return p;
    }
    let Ok(mut health) = url::Url::parse(&inst.base_url) else {
        p.detail = format!("bad base_url {}", inst.base_url);
        return p;
    };
    health.set_path("/health");
    if let Err(e) = client.get(health).timeout(Duration::from_secs(4)).send().await.and_then(|r| r.error_for_status()) {
        p.detail =
            format!("not reachable at {}: {e}. Is the container running? (It takes ~20 s to start.)", inst.base_url);
        return p;
    }
    p.reachable = true;
    let models = format!("{}/models", inst.base_url.trim_end_matches('/'));
    let mut req = client.get(models).timeout(Duration::from_secs(8));
    if let Some(k) = resolve_secret(&inst.api_key, &inst.api_key_env) {
        req = req.bearer_auth(k);
    }
    match req.send().await {
        Ok(r) if r.status().is_success() => {
            p.key_ok = true;
            // Hermes lists the model_routes aliases it loaded at start.
            if let (Some(alias), Some(_)) = (&model, &inst.managed) {
                let ids: Vec<String> = r
                    .json::<serde_json::Value>()
                    .await
                    .ok()
                    .and_then(|v| v["data"].as_array().cloned())
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|m| m["id"].as_str().map(String::from))
                    .collect();
                let loaded = ids.contains(alias);
                p.model_loaded = Some(loaded);
                if !loaded {
                    p.detail = format!(
                        "running, but it has not loaded model {alias} yet. It restarts itself within seconds of a \
                         settings change; if this persists, restart the container (it must run sh /seed/run.sh)"
                    );
                }
            }
        }
        Ok(r) if r.status().as_u16() == 401 => {
            p.detail = "key rejected (HTTP 401): HERMES_API_KEY must equal the container's API_SERVER_KEY".into()
        }
        Ok(r) => p.detail = format!("HTTP {}", r.status()),
        Err(e) => p.detail = e.to_string(),
    }
    p
}

async fn check_hermes_api(state: &SharedState, inst: &HermesConfig) -> Check {
    let label = format!("hermes {} API", inst.name);
    let Ok(client) = state.egress.client_for(&ProxyTarget::Direct).await else {
        return Check::fail(label, "no HTTP client");
    };
    let p = probe_hermes(&client, inst).await;
    match (p.reachable && p.key_ok, p.model_loaded) {
        (false, _) => Check::fail(label, p.detail),
        (true, Some(false)) => Check::warn(label, p.detail),
        (true, Some(true)) => {
            Check::pass(label, format!("reachable, key accepted, model {} loaded", p.model.unwrap_or_default()))
        }
        (true, None) => Check::pass(label, "reachable, key accepted"),
    }
}

/// Ask the agent to call Gumshoe's web_search once and watch for the call.
async fn check_agent(state: &SharedState, cfg: &Config, inst: &HermesConfig) -> Check {
    let label = format!("hermes {} agent", inst.name);
    let Ok(http) = state.egress.client_for(&ProxyTarget::Direct).await else {
        return Check::fail(label, "no HTTP client");
    };
    let ep = ChatEndpoint {
        http,
        base_url: inst.base_url.clone(),
        api_key: resolve_secret(&inst.api_key, &inst.api_key_env),
        timeout: Duration::from_secs(cfg.agent.timeout_secs.clamp(60, 600)),
        extra_body: hermes::extra_body(inst),
    };
    let prompt = "Health check from Gumshoe. Call the gumshoe web_search tool exactly once with the query \
                  'gumshoe doctor', then reply with the single word DONE.";
    // MCP connects a few seconds after Hermes starts: try twice.
    for attempt in 0..2 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
        let mut stream = Box::pin(ep.stream(vec![ChatMessage::user(prompt)]));
        let mut tools = Vec::new();
        let mut text = String::new();
        let mut error = None;
        while let Some(ev) = stream.next().await {
            match ev {
                Ok(LlmEvent::Tool(t, _)) => tools.push(t),
                Ok(LlmEvent::Delta(d)) => text.push_str(&d),
                Ok(LlmEvent::Reasoning(_)) => {}
                Err(e) => {
                    error = Some(e.to_string());
                    break;
                }
            }
        }
        if tools.iter().any(|t| t.contains("gumshoe")) {
            return Check::pass(label, "agent called Gumshoe's web_search over MCP");
        }
        if let Some(e) = error {
            return Check::fail(label, format!("{e}. Check `podman logs {}`", container_hint(inst)));
        }
        if attempt == 1 {
            let why = if tools.is_empty() {
                "the agent answered without calling any tool. Either MCP is not connected (check the \
                 container's GUMSHOE_MCP_TOKEN) or the model does not support tool calling"
                    .to_string()
            } else {
                format!("the agent called {tools:?} but not Gumshoe's tools")
            };
            let _ = text;
            return Check::fail(label, why);
        }
    }
    unreachable!()
}

fn container_hint(inst: &HermesConfig) -> String {
    url::Url::parse(&inst.base_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| inst.name.clone())
}

/// Print checks as aligned lines; returns true if nothing failed.
pub fn print(checks: &[Check]) -> bool {
    let width = checks.iter().map(|c| c.name.len()).max().unwrap_or(10);
    for c in checks {
        let tag = match c.status {
            Status::Pass => "PASS",
            Status::Warn => "WARN",
            Status::Fail => "FAIL",
        };
        println!("{tag}  {:<width$}  {}", c.name, c.detail);
    }
    let failed = checks.iter().filter(|c| c.status == Status::Fail).count();
    println!();
    if failed == 0 {
        println!("All checks passed.");
    } else {
        println!("{failed} check(s) failed.");
    }
    failed == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppState;

    #[tokio::test]
    async fn demo_config_passes_quick_checks() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::demo(dir.path().to_path_buf());
        let state = AppState::build(cfg, None, true, true).unwrap();
        let checks = run(&state, false).await;
        assert!(checks.iter().all(|c| c.status != Status::Fail), "{checks:?}");
        assert!(checks.iter().any(|c| c.name == "engine demo-web" && c.status == Status::Pass));
    }

    #[tokio::test]
    async fn unreachable_hermes_fails_with_advice() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::demo(dir.path().to_path_buf());
        cfg.hermes[0].kind = HermesKind::Hermes;
        cfg.hermes[0].base_url = "http://127.0.0.1:9/v1".into();
        let state = AppState::build(cfg, None, true, true).unwrap();
        let checks = run(&state, false).await;
        let h = checks.iter().find(|c| c.name.contains("API")).unwrap();
        assert_eq!(h.status, Status::Fail);
        assert!(h.detail.contains("container running"));
    }

    #[tokio::test]
    async fn agent_check_detects_gumshoe_tool_call() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        let sse = "event: hermes.tool.progress\ndata: {\"tool\":\"mcp__gumshoe__web_search\",\"label\":\"gumshoe doctor\",\"status\":\"running\"}\n\n\
                   data: {\"choices\":[{\"delta\":{\"content\":\"DONE\"}}]}\n\ndata: [DONE]\n\n";
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).set_body_string(sse)).mount(&server).await;
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::demo(dir.path().to_path_buf());
        cfg.hermes[0].kind = HermesKind::Hermes;
        cfg.hermes[0].base_url = format!("{}/v1", server.uri());
        let state = AppState::build(cfg.clone(), None, true, true).unwrap();
        let c = check_agent(&state, &cfg, &cfg.hermes[0]).await;
        assert_eq!(c.status, Status::Pass, "{c:?}");
    }
}
