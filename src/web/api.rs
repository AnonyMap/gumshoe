//! JSON API used by the web UI (all routes under `/api`, behind auth).
//!
//! Mutating routes require the `X-Gumshoe: 1` header (CSRF, see `auth`).
//! Errors are `{"error": "<user-facing message>"}` with a 4xx/5xx status.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_stream::wrappers::ReceiverStream;

use crate::ai::{self, Deps};
use crate::auth::Role;
use crate::config::{Config, HermesKind, ProviderKind, TunnelConfig, TunnelKind};
use crate::egress::gateway::GatewayRoute;
use crate::egress::{self, ProxyTarget, wireguard};
use crate::hermes::soul::BUNDLED_SOUL;
use crate::policy::{self, AnswerRequest, Mode};
use crate::search;
use crate::state::SharedState;
use crate::store::SaveRequest;

fn error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({"error": msg.into()}))).into_response()
}

/// Everything the UI needs to render menus. Contains no secrets.
/// Who is asking (set by `auth::require_auth`). Missing only if a route was
/// mounted without the middleware; treat that as the least privileged role.
fn role_of(role: Option<Extension<Role>>) -> Role {
    role.map_or(Role::Visitor, |Extension(r)| r)
}

/// Visitors always use the AI the admin chose (no provider/instance
/// override) and only the modes the admin allows.
fn apply_visitor_rules(cfg: &Config, role: Role, req: &mut AnswerRequest) -> Result<(), String> {
    if role == Role::Admin {
        return Ok(());
    }
    req.provider = None;
    req.instance = None;
    if !cfg.auth.visitor_modes.contains(&req.mode) {
        let name = serde_json::to_value(req.mode).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
        return Err(format!("{name} mode is turned off here (Settings → Privacy). Pick another mode."));
    }
    Ok(())
}

pub async fn meta(State(st): State<SharedState>, role: Option<Extension<Role>>) -> Json<Value> {
    let c = st.config();
    let role = role_of(role);
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "demo": st.demo,
        "auth_mode": c.auth.mode,
        "role": role,
        "protect": c.auth.protect,
        // What a visitor may use; the admin may use everything.
        "allowed_modes": if role == Role::Visitor { json!(c.auth.visitor_modes) } else { json!(["results", "quick", "deep", "agent", "research"]) },
        // Research mode needs Local Deep Research (install.sh --research).
        "research_enabled": c.research.enabled,
        "history_allowed": role == Role::Admin || c.auth.visitor_history,
        "default_mode": c.ui.default_mode,
        "handwriting": c.ui.handwriting,
        "history_enabled": c.history.enabled,
        "engines": c.engines.iter().map(|e| json!({"name": e.name, "kind": e.kind, "enabled": e.enabled})).collect::<Vec<_>>(),
        "providers": c.providers.iter().map(|p| json!({
            "name": p.name, "kind": p.kind, "model": p.model, "local": c.provider_is_local(p), "hermes": p.hermes,
            // A cloud endpoint with no key yet: Settings says where to add one.
            "needs_key": p.kind == ProviderKind::Openai && !p.local && crate::config::resolve_secret(&p.api_key, &p.api_key_env).is_none(),
        })).collect::<Vec<_>>(),
        "default_provider": c.ai.default_provider,
        "hermes": c.hermes.iter().map(|h| json!({"name": h.name, "ephemeral": h.ephemeral, "mock": h.kind == HermesKind::Mock})).collect::<Vec<_>>(),
        "default_instance": c.agent.default_instance,
        "tunnels": c.tunnels.iter().map(|t| json!({"name": t.name, "kind": t.kind})).collect::<Vec<_>>(),
        "default_route": c.egress.default_route,
        "incognito": c.incognito,
        // Where incognito searches go when you don't pick (the VPN, usually).
        "incognito_route": c.incognito_route(),
        "gateway_running": st.gateway.is_some(),
        "mcp_enabled": c.mcp.enabled,
    }))
}

/// Non-streaming search (results only). Handy for scripts:
/// `curl -H 'X-Gumshoe: 1' -d '{"query":"x","mode":"results"}' …/api/search`
pub async fn search(
    State(st): State<SharedState>,
    role: Option<Extension<Role>>,
    Json(mut req): Json<AnswerRequest>,
) -> Response {
    req.mode = Mode::Results;
    let cfg = st.config();
    let role = role_of(role);
    if let Err(msg) = apply_visitor_rules(&cfg, role, &mut req) {
        return error(StatusCode::FORBIDDEN, msg);
    }
    let mut plan = match policy::plan(&cfg, &req) {
        Ok(p) => p,
        Err(msg) => return error(StatusCode::BAD_REQUEST, msg),
    };
    // Visitors' searches are recorded only if they share the history
    // (auth.visitor_history). Plan::record is the gate.
    plan.record &= role == Role::Admin || cfg.auth.visitor_history;
    let route = match st.egress.route(&cfg, &plan.route_name).await {
        Ok(r) => r,
        Err(e) => return error(StatusCode::BAD_GATEWAY, format!("route {}: {e}", plan.route_name)),
    };
    let direct = match st.egress.client_for(&ProxyTarget::Direct).await {
        Ok(c) => c,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, format!("direct egress: {e}")),
    };
    if plan.record {
        let _ = st.store.record_search(&plan.query, plan.mode);
    }
    let strict = plan.incognito && cfg.incognito.require_tunnel;
    let local = search::LocalEngines::for_route(&route, &direct, strict);
    let outcome = search::search_all(&cfg.engines, &cfg.search, &route.client, local, &plan.query).await;
    Json(json!({"route": route.name, "notices": plan.notices, "outcome": outcome})).into_response()
}

/// Streaming search + answer as Server-Sent Events (see `ai::AnswerEvent`).
pub async fn answer(
    State(st): State<SharedState>,
    role: Option<Extension<Role>>,
    Json(mut req): Json<AnswerRequest>,
) -> Response {
    let cfg = st.config();
    let role = role_of(role);
    if let Err(msg) = apply_visitor_rules(&cfg, role, &mut req) {
        return error(StatusCode::FORBIDDEN, msg);
    }
    let mut plan = match policy::plan(&cfg, &req) {
        Ok(p) => p,
        Err(msg) => return error(StatusCode::BAD_REQUEST, msg),
    };
    // Visitors' searches are recorded only if they share the history
    // (auth.visitor_history). Plan::record is the gate.
    plan.record &= role == Role::Admin || cfg.auth.visitor_history;
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    let state = st.clone();
    tokio::spawn(async move {
        let deps = Deps {
            cfg: &cfg,
            egress: &state.egress,
            gateway: state.gateway.as_ref(),
            soul: &state.soul,
            store: Some(&state.store),
        };
        ai::run(deps, plan, tx).await;
    });
    let stream = ReceiverStream::new(rx).map(|ev| Event::default().json_data(ev));
    let mut resp = Sse::new(stream).keep_alive(KeepAlive::default()).into_response();
    // Tell nginx not to buffer the stream.
    resp.headers_mut().insert("x-accel-buffering", HeaderValue::from_static("no"));
    resp
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    q: Option<String>,
    limit: Option<u32>,
}

pub async fn history(State(st): State<SharedState>, Query(q): Query<HistoryQuery>) -> Response {
    match st.store.history(q.limit.unwrap_or(100).min(1000), q.q.as_deref().filter(|s| !s.is_empty())) {
        Ok(h) => Json(h).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub async fn delete_history(State(st): State<SharedState>, Path(id): Path<i64>) -> Response {
    match st.store.delete_history(id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => error(StatusCode::NOT_FOUND, "no such entry"),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub async fn clear_history(State(st): State<SharedState>) -> Response {
    match st.store.clear_history() {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub async fn saved_list(State(st): State<SharedState>) -> Response {
    match st.store.saved(500) {
        Ok(s) => Json(s).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub async fn saved_get(State(st): State<SharedState>, Path(id): Path<i64>) -> Response {
    match st.store.get_saved(id) {
        Ok(Some(s)) => Json(s).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "no such answer"),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Body of POST /api/saved. `incognito: true` is refused: the UI hides the
/// Save button in incognito, and the API double-checks.
#[derive(Deserialize)]
pub struct SaveBody {
    #[serde(flatten)]
    req: SaveRequest,
    #[serde(default)]
    incognito: bool,
}

pub async fn save(State(st): State<SharedState>, Json(body): Json<SaveBody>) -> Response {
    if body.incognito {
        return error(StatusCode::FORBIDDEN, "incognito answers cannot be saved");
    }
    match st.store.save_answer(&body.req) {
        Ok(id) => (StatusCode::CREATED, Json(json!({"id": id}))).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub async fn saved_delete(State(st): State<SharedState>, Path(id): Path<i64>) -> Response {
    match st.store.delete_saved(id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => error(StatusCode::NOT_FOUND, "no such answer"),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Full config with secrets redacted.
pub async fn settings_get(State(st): State<SharedState>) -> Json<Config> {
    Json(st.config().redacted())
}

pub async fn settings_put(State(st): State<SharedState>, Json(cfg): Json<Config>) -> Response {
    match st.update_config(cfg).await {
        Ok(sync) => Json(json!({"ok": true, "soul_sync": sync})).into_response(),
        Err(e) => error(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

pub async fn soul_get(State(st): State<SharedState>) -> Json<Value> {
    let cfg = st.config();
    Json(json!({
        "content": st.soul.get(),
        "custom": st.soul.is_custom(),
        "bundled": BUNDLED_SOUL,
        "instances": cfg.hermes.iter().map(|h| json!({"name": h.name, "soul_mode": h.soul_mode})).collect::<Vec<_>>(),
    }))
}

#[derive(Deserialize)]
pub struct SoulBody {
    content: String,
}

pub async fn soul_put(State(st): State<SharedState>, Json(body): Json<SoulBody>) -> Response {
    if let Err(e) = st.soul.set(&body.content) {
        return error(StatusCode::BAD_REQUEST, e.to_string());
    }
    Json(json!({"ok": true, "sync": st.soul.sync_files(&st.config())})).into_response()
}

pub async fn soul_reset(State(st): State<SharedState>) -> Response {
    if let Err(e) = st.soul.reset() {
        return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    Json(json!({"ok": true, "content": st.soul.get(), "sync": st.soul.sync_files(&st.config())})).into_response()
}

#[derive(Deserialize)]
pub struct TunnelUpload {
    name: String,
    /// Contents of the wg-quick `.conf` file.
    config: String,
}

fn valid_tunnel_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name != "direct"
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Upload (or replace) a WireGuard config. The sanitised config is stored
/// with mode 0600 in `<data_dir>/tunnels/`; the private key never comes back.
pub async fn tunnel_upload(State(st): State<SharedState>, Json(body): Json<TunnelUpload>) -> Response {
    if !valid_tunnel_name(&body.name) {
        return error(StatusCode::BAD_REQUEST, "Tunnel names may use letters, digits, - and _ (max 40).");
    }
    let (clean, summary) = match wireguard::sanitize(&body.config) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, format!("Not a usable WireGuard config: {e}")),
    };
    let mut cfg = st.config();
    let rel = std::path::PathBuf::from(format!("tunnels/{}.conf", body.name));
    let abs = cfg.data_path(&rel);
    let write = || -> anyhow::Result<()> {
        std::fs::create_dir_all(abs.parent().unwrap())?;
        std::fs::write(&abs, &clean)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&abs, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    };
    if let Err(e) = write() {
        return error(StatusCode::INTERNAL_SERVER_ERROR, format!("saving config: {e}"));
    }
    cfg.tunnels.retain(|t| t.name != body.name);
    cfg.tunnels.push(TunnelConfig {
        name: body.name.clone(),
        kind: TunnelKind::Wireguard,
        config_file: Some(rel),
        url: None,
    });
    match st.update_config(cfg.redacted()).await {
        Ok(_) => Json(json!({"ok": true, "summary": summary})).into_response(),
        Err(e) => error(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

pub async fn tunnel_delete(State(st): State<SharedState>, Path(name): Path<String>) -> Response {
    let mut cfg = st.config();
    let Some(t) = cfg.tunnel(&name).cloned() else { return error(StatusCode::NOT_FOUND, "no such tunnel") };
    cfg.tunnels.retain(|x| x.name != name);
    if cfg.egress.default_route == name {
        cfg.egress.default_route = "direct".into();
    }
    if cfg.incognito.default_tunnel.as_deref() == Some(name.as_str()) {
        cfg.incognito.default_tunnel = None;
    }
    st.egress.wireproxy.stop(&name).await;
    // Only delete files we manage (inside <data_dir>/tunnels/).
    if let Some(file) = t.config_file {
        let abs = cfg.data_path(&file);
        if abs.starts_with(cfg.server.data_dir.join("tunnels")) {
            let _ = std::fs::remove_file(abs);
        }
    }
    match st.update_config(cfg.redacted()).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => error(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

/// Bring the route up and report the public IP seen through it.
pub async fn tunnel_test(State(st): State<SharedState>, Path(name): Path<String>) -> Response {
    let cfg = st.config();
    let route = match st.egress.route(&cfg, &name).await {
        Ok(r) => r,
        Err(e) => return error(StatusCode::BAD_GATEWAY, e.to_string()),
    };
    match egress::check_ip(&route, &cfg.egress.ip_check_url).await {
        Ok(ip) => Json(json!({"route": route.name, "ip": ip})).into_response(),
        Err(e) => error(StatusCode::BAD_GATEWAY, format!("tunnel is up but the IP check failed: {e}")),
    }
}

/// Live status: the header pill and Settings → Status poll this.
/// Cheap (no model calls); `POST /api/doctor` runs the full checks.
pub async fn status(State(st): State<SharedState>, role: Option<Extension<Role>>) -> Json<Value> {
    let cfg = st.config();
    let guest = role_of(role) == Role::Visitor;
    let gateway = match st.gateway.as_ref().map(|g| g.current()) {
        None => json!({"state": "disabled"}),
        Some(GatewayRoute::Closed) => json!({"state": "closed"}),
        Some(GatewayRoute::Open { route_name, .. }) => json!({"state": "open", "route": route_name}),
    };
    let hermes = match st.egress.client_for(&ProxyTarget::Direct).await {
        Ok(client) => {
            futures::future::join_all(cfg.hermes.iter().map(|h| crate::doctor::probe_hermes(&client, h))).await
        }
        Err(_) => Vec::new(),
    };
    // Who answers Quick/Deep searches right now (normal and incognito).
    let ai = cfg.ai.default_provider.as_deref().and_then(|n| cfg.provider(n)).map(|p| {
        let model = if p.kind == ProviderKind::Hermes {
            p.hermes
                .as_deref()
                .and_then(|n| cfg.hermes_instance(n))
                .and_then(|h| h.managed.as_ref())
                .and_then(|m| crate::hermes::managed::provider_for(&cfg, m).ok())
                .map(|mp| json!({"name": mp.name, "model": mp.model, "local": mp.local}))
        } else {
            Some(json!({"name": p.name, "model": p.model, "local": p.local}))
        };
        json!({
            "provider": p.name,
            "kind": p.kind,
            "instance": p.hermes,
            "incognito_instance": cfg.hermes.iter().find(|h| h.ephemeral).map(|h| h.name.clone()),
            "model": model,
        })
    });
    if guest {
        // Visitors: enough for the status light; no URLs, error details or tunnel state.
        let hermes: Vec<Value> = hermes
            .iter()
            .map(|h| {
                json!({"name": h.name, "ephemeral": h.ephemeral, "reachable": h.reachable,
                       "key_ok": h.key_ok, "model": h.model, "model_loaded": h.model_loaded, "detail": ""})
            })
            .collect();
        return Json(json!({"ai": ai, "hermes": hermes}));
    }
    Json(json!({
        "ai": ai,
        "agent_instance": cfg.agent.default_instance,
        "tunnels_active": st.egress.wireproxy.active().await,
        "gateway": gateway,
        "hermes": hermes,
    }))
}

/// Run `gumshoe doctor` from the UI (Settings → Status → Run checks). Slow:
/// it asks the model and each Hermes agent to do real work.
pub async fn doctor(State(st): State<SharedState>) -> Json<Value> {
    let checks = crate::doctor::run(&st, true).await;
    Json(json!({"checks": checks}))
}

#[derive(Deserialize)]
pub struct UnlockBody {
    password: String,
}

/// Unlock Settings with the password (`auth.protect = "settings"`): a
/// session cookie valid for `auth.unlock_minutes`. Same cookie as /login.
pub async fn unlock(State(st): State<SharedState>, Json(body): Json<UnlockBody>) -> Response {
    let cfg = st.config();
    if cfg.auth.mode != crate::config::AuthMode::Password {
        return error(StatusCode::BAD_REQUEST, "Sign in through your reverse proxy to change settings.");
    }
    let Some(hash) = crate::auth::password_hash(&cfg) else {
        return error(StatusCode::BAD_REQUEST, "No password is set. Run ./install.sh --password '...' on the server.");
    };
    if !crate::auth::verify_password(&body.password, &hash) {
        // Slow down guessing, as on the login page.
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        // 403, not 401: the page treats 401 as "go to the login page".
        return error(StatusCode::FORBIDDEN, "Wrong password.");
    }
    let ttl = crate::auth::session_ttl(&cfg);
    let token = st.sessions.create(ttl);
    let mut resp = Json(json!({"ok": true, "minutes": ttl.as_secs() / 60})).into_response();
    if let Ok(v) = HeaderValue::from_str(&crate::auth::session_cookie(&cfg, &token, ttl.as_secs())) {
        resp.headers_mut().insert(axum::http::header::SET_COOKIE, v);
    }
    resp
}

/// Lock Settings again (ends the session). Harmless when not unlocked.
pub async fn lock(State(st): State<SharedState>, headers: axum::http::HeaderMap) -> Response {
    if let Some(t) = crate::auth::cookie(&headers, crate::auth::COOKIE) {
        st.sessions.remove(&t);
    }
    let mut resp = Json(json!({"ok": true})).into_response();
    if let Ok(v) = HeaderValue::from_str(&crate::auth::session_cookie(&st.config(), "", 0)) {
        resp.headers_mut().insert(axum::http::header::SET_COOKIE, v);
    }
    resp
}

/// Model ids an endpoint offers, for the model dropdowns in Settings. Takes
/// the provider as it is in the form (it may not be saved yet). Admin-only:
/// not on the visitor allowlist.
pub async fn models(State(st): State<SharedState>, Json(mut p): Json<crate::config::ProviderConfig>) -> Response {
    let cfg = st.config();
    // The form shows a stored key as a placeholder. Use the stored key, but
    // only for the server it was stored for: an edited URL must not receive
    // it (invariant 9: secrets don't leave for places you didn't send them).
    if p.api_key.as_deref() == Some(crate::config::REDACTED) {
        // Same scheme, host and port.
        let origin = |u: &str| url::Url::parse(u).ok().map(|u| u.origin()).filter(|o| o.is_tuple());
        p.api_key = cfg
            .provider(&p.name)
            .filter(|saved| origin(&saved.base_url).is_some() && origin(&saved.base_url) == origin(&p.base_url))
            .and_then(|saved| saved.api_key.clone());
    }
    match p.kind {
        ProviderKind::Mock => return Json(json!({"models": [p.model]})).into_response(),
        ProviderKind::Hermes => return error(StatusCode::BAD_REQUEST, "Hermes has no model list of its own"),
        ProviderKind::Openai => {}
    }
    let http = if p.use_egress {
        match st.egress.route(&cfg, &cfg.egress.default_route).await {
            Ok(r) => r.client,
            Err(e) => return error(StatusCode::BAD_GATEWAY, format!("route {}: {e}", cfg.egress.default_route)),
        }
    } else {
        match st.egress.client_for(&ProxyTarget::Direct).await {
            Ok(c) => c,
            Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, format!("direct egress: {e}")),
        }
    };
    let key = crate::config::resolve_secret(&p.api_key, &p.api_key_env);
    match crate::llm::list_models(&http, &p.base_url, key.as_deref()).await {
        Ok(models) => Json(json!({"models": models})).into_response(),
        Err(e) => error(StatusCode::BAD_GATEWAY, e.to_string()),
    }
}
