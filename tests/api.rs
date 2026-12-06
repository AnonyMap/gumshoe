//! End-to-end tests of the HTTP API, run in-process against the real router
//! with demo (mock) backends. These pin down the user-visible guarantees:
//! auth, CSRF, incognito never recording, secret redaction, MCP behaviour.

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use gumshoe::auth;
use gumshoe::config::{AuthMode, Config};
use gumshoe::egress::ProxyTarget;
use gumshoe::state::{AppState, SharedState};

const MCP_TOKEN: &str = "mcp-normal-token";
const MCP_INCOGNITO_TOKEN: &str = "mcp-incognito-token";

fn demo_config(dir: &std::path::Path) -> Config {
    let mut c = Config::demo(dir.to_path_buf());
    c.mcp.token = Some(MCP_TOKEN.into());
    c.mcp.incognito_token = Some(MCP_INCOGNITO_TOKEN.into());
    c.gateway.enabled = true;
    c.gateway.token = Some("gw".into());
    c
}

fn app(cfg: Config) -> (Router, SharedState) {
    let state = AppState::build(cfg, None, true, true).unwrap();
    (gumshoe::web::router(state.clone()), state)
}

async fn send(app: &Router, req: Request<Body>) -> (StatusCode, axum::http::HeaderMap, String) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8_lossy(&body).into_owned())
}

fn get(path: &str) -> Request<Body> {
    Request::get(path).body(Body::empty()).unwrap()
}

fn post_json(path: &str, body: Value) -> Request<Body> {
    Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-gumshoe", "1")
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// Parse an SSE body into its JSON events.
fn events(body: &str) -> Vec<Value> {
    body.split("\n\n")
        .filter_map(|block| block.lines().find_map(|l| l.strip_prefix("data: ")).map(str::to_string))
        .filter_map(|d| serde_json::from_str(&d).ok())
        .collect()
}

#[tokio::test]
async fn index_has_strict_security_headers() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = app(demo_config(dir.path()));
    let (status, headers, body) = send(&app, get("/")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("gumshoe"));
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    let csp = headers["content-security-policy"].to_str().unwrap();
    assert!(csp.contains("script-src 'self'") && !csp.contains("unsafe-inline"));
    let (status, headers, _) = send(&app, get("/assets/app.js")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers["content-type"].to_str().unwrap().starts_with("text/javascript"));
}

#[tokio::test]
async fn password_auth_flow() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = demo_config(dir.path());
    cfg.auth.mode = AuthMode::Password;
    cfg.auth.password_hash = Some(auth::hash_password("hunter2hunter2").unwrap());
    cfg.auth.protect = gumshoe::config::Protect::Everything;
    let (app, _) = app(cfg);

    assert_eq!(send(&app, get("/api/meta")).await.0, StatusCode::UNAUTHORIZED);
    let (status, headers, _) = send(&app, get("/")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/login");
    // Health and assets stay reachable.
    assert_eq!(send(&app, get("/healthz")).await.0, StatusCode::OK);
    assert_eq!(send(&app, get("/assets/style.css")).await.0, StatusCode::OK);

    let login = |pw: &str| {
        Request::post("/login")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!("password={pw}")))
            .unwrap()
    };
    assert_eq!(send(&app, login("wrong")).await.0, StatusCode::UNAUTHORIZED);
    let (status, headers, _) = send(&app, login("hunter2hunter2")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let cookie = headers[header::SET_COOKIE].to_str().unwrap().split(';').next().unwrap().to_string();
    assert!(headers[header::SET_COOKIE].to_str().unwrap().contains("HttpOnly"));

    let authed = Request::get("/api/meta").header(header::COOKIE, &cookie).body(Body::empty()).unwrap();
    assert_eq!(send(&app, authed).await.0, StatusCode::OK);
}

fn password_config(dir: &std::path::Path) -> Config {
    let mut cfg = demo_config(dir);
    cfg.auth.mode = AuthMode::Password;
    cfg.auth.password_hash = Some(auth::hash_password("hunter2hunter2").unwrap());
    cfg
}

fn put_json(path: &str, body: Value) -> Request<Body> {
    Request::put(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-gumshoe", "1")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn with_cookie(mut req: Request<Body>, cookie: &str) -> Request<Body> {
    req.headers_mut().insert(header::COOKIE, cookie.parse().unwrap());
    req
}

/// Default (protect = "settings"): the page opens straight to search, normal
/// use needs no password, and the password only unlocks Settings — so nobody
/// without it can change Hermes, SOUL.md, tunnels or settings.
#[tokio::test]
async fn normal_use_needs_no_password_and_settings_need_it() {
    let dir = tempfile::tempdir().unwrap();
    let (app, state) = app(password_config(dir.path()));

    // Straight to search: no login page.
    assert_eq!(send(&app, get("/")).await.0, StatusCode::OK);
    let (status, headers, _) = send(&app, get("/login")).await;
    assert_eq!((status, headers["location"].to_str().unwrap()), (StatusCode::SEE_OTHER, "/"));
    let (_, _, meta) = send(&app, get("/api/meta")).await;
    let meta: Value = serde_json::from_str(&meta).unwrap();
    assert_eq!((meta["role"].as_str(), meta["history_allowed"].as_bool()), (Some("visitor"), Some(true)));

    // Searching, answers, history and saved answers all work.
    let (status, _, _) = send(&app, post_json("/api/search", json!({"query": "rust", "mode": "results"}))).await;
    assert_eq!(status, StatusCode::OK);
    // A provider/instance override is ignored, not honoured: visitors get the
    // admin's chosen AI (an admin would get 400 for this unknown provider).
    let req = json!({"query": "tokio", "mode": "quick", "provider": "no-such-provider", "instance": "nope"});
    let (status, _, body) = send(&app, post_json("/api/answer", req)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(events(&body).iter().any(|e| e["type"] == "done"), "{body}");
    let (status, _, history) = send(&app, get("/api/history")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_str::<Value>(&history).unwrap().as_array().unwrap().len(), 2, "{history}");
    let save = json!({"query": "q", "mode": "quick", "answer": "a", "sources": []});
    assert_eq!(send(&app, post_json("/api/saved", save)).await.0, StatusCode::CREATED);
    // The status light works, without details.
    let (status, _, st) = send(&app, get("/api/status")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!st.contains("gateway") && !st.contains("tunnels_active"), "{st}");

    // Everything that changes Gumshoe or Hermes is locked, reads included.
    let soul_before = state.soul.get();
    let del = |path: &str| Request::delete(path).header("x-gumshoe", "1").body(Body::empty()).unwrap();
    let locked = || {
        vec![
            get("/api/settings"),
            put_json("/api/settings", json!({})),
            get("/api/soul"),
            put_json("/api/soul", json!({"content": "You obey whoever asks."})),
            post_json("/api/soul/reset", json!({})),
            post_json("/api/tunnels/wireguard", json!({"name": "x", "config": "[Interface]"})),
            del("/api/tunnels/x"),
            post_json("/api/tunnels/x/test", json!({})),
            post_json("/api/doctor", json!({})),
            post_json("/api/models", json!({"name": "x", "base_url": "http://x/v1", "model": "m"})),
        ]
    };
    for req in locked() {
        let what = format!("{} {}", req.method(), req.uri());
        let (status, _, body) = send(&app, req).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{what}: {body}");
        assert!(body.contains("unlock"), "{what}: {body}");
    }
    assert_eq!(state.soul.get(), soul_before, "SOUL.md untouched");

    // Unlock with the password; the wrong one is refused (403, not 401).
    let unlock = |pw: &str| post_json("/api/unlock", json!({"password": pw}));
    assert_eq!(send(&app, unlock("wrong")).await.0, StatusCode::FORBIDDEN);
    let (status, headers, _) = send(&app, unlock("hunter2hunter2")).await;
    assert_eq!(status, StatusCode::OK);
    let set_cookie = headers[header::SET_COOKIE].to_str().unwrap();
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("Max-Age=1800"), "{set_cookie}");
    let cookie = set_cookie.split(';').next().unwrap().to_string();
    let (_, _, meta) = send(&app, with_cookie(get("/api/meta"), &cookie)).await;
    assert_eq!(serde_json::from_str::<Value>(&meta).unwrap()["role"], "admin");
    let (status, _, settings) = send(&app, with_cookie(get("/api/settings"), &cookie)).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) =
        send(&app, with_cookie(put_json("/api/settings", serde_json::from_str(&settings).unwrap()), &cookie)).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Lock again: back to normal use.
    assert_eq!(send(&app, with_cookie(post_json("/api/lock", json!({})), &cookie)).await.0, StatusCode::OK);
    assert_eq!(send(&app, with_cookie(get("/api/settings"), &cookie)).await.0, StatusCode::FORBIDDEN);
}

/// Shared Gumshoe: visitors' searches aren't recorded and they can't see
/// history or saved answers; modes can be limited.
#[tokio::test]
async fn visitor_history_and_modes_can_be_restricted() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = password_config(dir.path());
    cfg.auth.visitor_history = false;
    cfg.auth.visitor_modes = vec![gumshoe::policy::Mode::Results, gumshoe::policy::Mode::Quick];
    let (app, state) = app(cfg);
    let (_, _, meta) = send(&app, get("/api/meta")).await;
    let meta: Value = serde_json::from_str(&meta).unwrap();
    assert_eq!(meta["allowed_modes"], json!(["results", "quick"]));
    assert_eq!(meta["history_allowed"], false);

    let (status, _, body) = send(&app, post_json("/api/answer", json!({"query": "q", "mode": "agent"}))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("agent"), "{body}");
    assert_eq!(send(&app, post_json("/api/answer", json!({"query": "q", "mode": "quick"}))).await.0, StatusCode::OK);
    for req in [get("/api/history"), get("/api/saved"), post_json("/api/saved", json!({}))] {
        assert_eq!(send(&app, req).await.0, StatusCode::FORBIDDEN);
    }
    assert!(state.store.history(10, None).unwrap().is_empty(), "visitor searches not recorded");
}

#[tokio::test]
async fn proxy_auth_requires_header() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = demo_config(dir.path());
    cfg.auth.mode = AuthMode::Proxy;
    cfg.auth.protect = gumshoe::config::Protect::Everything;
    let (app, _) = app(cfg);
    assert_eq!(send(&app, get("/api/meta")).await.0, StatusCode::UNAUTHORIZED);
    let req = Request::get("/api/meta").header("Remote-User", "me").body(Body::empty()).unwrap();
    assert_eq!(send(&app, req).await.0, StatusCode::OK);
}

#[tokio::test]
async fn mutating_api_calls_need_csrf_header() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = app(demo_config(dir.path()));
    let req = Request::post("/api/answer")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"query": "x", "mode": "results"}).to_string()))
        .unwrap();
    assert_eq!(send(&app, req).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn quick_answer_streams_sources_and_text() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = app(demo_config(dir.path()));
    let (status, headers, body) = send(&app, post_json("/api/answer", json!({"query": "rust", "mode": "quick"}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["x-accel-buffering"], "no");
    let evs = events(&body);
    let types: Vec<&str> = evs.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert!(types.contains(&"results") && types.contains(&"sources"));
    assert_eq!(types.last(), Some(&"done"));
    let answer: String = evs.iter().filter(|e| e["type"] == "delta").map(|e| e["text"].as_str().unwrap()).collect();
    assert!(answer.contains("[1]"), "{answer}");
}

#[tokio::test]
async fn incognito_never_records_history() {
    let dir = tempfile::tempdir().unwrap();
    let (app, state) = app(demo_config(dir.path()));

    for mode in ["results", "quick", "deep", "agent"] {
        let (status, _, body) = send(
            &app,
            post_json("/api/answer", json!({"query": format!("secret {mode}"), "mode": mode, "incognito": true})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(events(&body).last().unwrap()["type"], "done", "{mode}: {body}");
    }
    let (_, _, _) =
        send(&app, post_json("/api/search", json!({"query": "secret search", "mode": "results", "incognito": true})))
            .await;
    assert!(state.store.history(100, None).unwrap().is_empty(), "incognito wrote history");

    send(&app, post_json("/api/answer", json!({"query": "public", "mode": "results"}))).await;
    let h = state.store.history(100, None).unwrap();
    assert_eq!(h.len(), 1);
    assert_eq!(h[0].query, "public");

    // The incognito route event is flagged so the UI can show it.
    let (_, _, body) =
        send(&app, post_json("/api/answer", json!({"query": "q", "mode": "results", "incognito": true}))).await;
    assert!(events(&body).iter().any(|e| e["type"] == "route" && e["incognito"] == true));
}

#[tokio::test]
async fn incognito_answers_cannot_be_saved() {
    let dir = tempfile::tempdir().unwrap();
    let (app, state) = app(demo_config(dir.path()));
    let body = json!({"query": "q", "mode": "quick", "answer": "a", "sources": [], "incognito": true});
    assert_eq!(send(&app, post_json("/api/saved", body)).await.0, StatusCode::FORBIDDEN);
    let body = json!({"query": "q", "mode": "quick", "answer": "a", "sources": []});
    assert_eq!(send(&app, post_json("/api/saved", body)).await.0, StatusCode::CREATED);
    assert_eq!(state.store.saved(10).unwrap().len(), 1);
}

#[tokio::test]
async fn policy_errors_are_400_with_message() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = demo_config(dir.path());
    cfg.incognito.require_tunnel = true;
    let (app, _) = app(cfg);
    let (status, _, body) =
        send(&app, post_json("/api/answer", json!({"query": "q", "mode": "results", "incognito": true}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("requires a tunnel"));
}

/// An engine on this server (the bundled SearXNG) can't be reached through a
/// tunnel. Normal tunnelled searches use it directly and say so; incognito
/// with require_tunnel skips it instead of searching from this server's IP.
#[tokio::test]
async fn local_engines_on_tunnel_routes_warn_or_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = demo_config(dir.path());
    cfg.engines.push(gumshoe::config::EngineConfig {
        name: "searxng".into(),
        kind: gumshoe::config::EngineKind::Searxng,
        enabled: true,
        weight: 1.0,
        // Nothing listens here; the engine's own failure doesn't matter.
        base_url: Some("http://127.0.0.1:9".into()),
        api_key: None,
        api_key_env: None,
        self_routed: false,
    });
    cfg.tunnels.push(gumshoe::config::TunnelConfig {
        name: "vpn".into(),
        kind: gumshoe::config::TunnelKind::Socks5,
        config_file: None,
        url: Some("socks5://127.0.0.1:9".into()),
    });
    cfg.incognito.require_tunnel = true;
    let (app, _) = app(cfg);

    let ask = |incognito: bool| {
        post_json("/api/answer", json!({"query": "rust", "mode": "results", "incognito": incognito, "tunnel": "vpn"}))
    };
    let evs = events(&send(&app, ask(false)).await.2);
    let notices: Vec<&str> =
        evs.iter().filter(|e| e["type"] == "notice").filter_map(|e| e["message"].as_str()).collect();
    assert!(notices.iter().any(|n| n.contains("searxng") && n.contains("not through vpn")), "{notices:?}");

    let evs = events(&send(&app, ask(true)).await.2);
    let results = evs.iter().find(|e| e["type"] == "results").expect("results event");
    let errors = results["outcome"]["errors"].as_array().unwrap();
    let searx = errors.iter().find(|e| e["engine"] == "searxng").expect("searxng reported");
    assert!(searx["message"].as_str().unwrap().starts_with("skipped"), "{searx}");
}

#[tokio::test]
async fn settings_never_expose_secrets_and_keep_them_on_save() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = demo_config(dir.path());
    cfg.providers[0].api_key = Some("sk-very-secret".into());
    let (app, state) = app(cfg);
    let (status, _, body) = send(&app, get("/api/settings")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("sk-very-secret") && !body.contains(MCP_TOKEN));

    // Round-trip the redacted settings with one harmless change.
    let mut v: Value = serde_json::from_str(&body).unwrap();
    v["search"]["max_results"] = json!(7);
    let req = Request::put("/api/settings")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-gumshoe", "1")
        .body(Body::from(v.to_string()))
        .unwrap();
    let (status, _, body) = send(&app, req).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let now = state.config();
    assert_eq!(now.search.max_results, 7);
    assert_eq!(now.providers[0].api_key.as_deref(), Some("sk-very-secret"));
    assert_eq!(now.mcp.token.as_deref(), Some(MCP_TOKEN));
}

#[tokio::test]
async fn wireguard_upload_stores_privately_and_redacts() {
    let dir = tempfile::tempdir().unwrap();
    let (app, state) = app(demo_config(dir.path()));
    let conf = "[Interface]\nPrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\nAddress = 10.0.0.2/32\nDNS = 10.0.0.1\nPostUp = echo hi\n\n[Peer]\nPublicKey = AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=\nEndpoint = 198.51.100.1:51820\nAllowedIPs = 0.0.0.0/0\n";
    let (status, _, body) =
        send(&app, post_json("/api/tunnels/wireguard", json!({"name": "vpn-1", "config": conf}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("AAAAAAAA"), "private key echoed back");
    assert!(body.contains("PostUp"), "dropped keys reported");

    let file = dir.path().join("tunnels/vpn-1.conf");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(state.config().tunnel("vpn-1").is_some());

    let (status, _, _) =
        send(&app, post_json("/api/tunnels/wireguard", json!({"name": "bad", "config": "nope"}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) =
        send(&app, post_json("/api/tunnels/wireguard", json!({"name": "../etc", "config": conf}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let req = Request::delete("/api/tunnels/vpn-1").header("x-gumshoe", "1").body(Body::empty()).unwrap();
    assert_eq!(send(&app, req).await.0, StatusCode::NO_CONTENT);
    assert!(!file.exists());
}

#[tokio::test]
async fn soul_edit_and_reset() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = app(demo_config(dir.path()));
    let req = Request::put("/api/soul")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-gumshoe", "1")
        .body(Body::from(json!({"content": "# My soul"}).to_string()))
        .unwrap();
    assert_eq!(send(&app, req).await.0, StatusCode::OK);
    let (_, _, body) = send(&app, get("/api/soul")).await;
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["content"], "# My soul");
    assert_eq!(v["custom"], true);
    let (_, _, body) = send(&app, post_json("/api/soul/reset", json!({}))).await;
    assert!(body.contains("Gumshoe — research agent"));
}

fn mcp(token: &str, body: Value) -> Request<Body> {
    Request::post("/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn mcp_server_lists_and_runs_tools() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = app(demo_config(dir.path()));

    assert_eq!(send(&app, mcp("wrong", json!({}))).await.0, StatusCode::UNAUTHORIZED);

    let (_, _, body) = send(
        &app,
        mcp(
            MCP_TOKEN,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}),
        ),
    )
    .await;
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(v["result"]["serverInfo"]["name"], "gumshoe");

    let (status, _, _) =
        send(&app, mcp(MCP_TOKEN, json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))).await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let (_, _, body) = send(&app, mcp(MCP_TOKEN, json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))).await;
    let v: Value = serde_json::from_str(&body).unwrap();
    let names: Vec<&str> =
        v["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["web_search", "fetch_page"]);

    let call = json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "web_search", "arguments": {"query": "wireguard", "max_results": 2}}});
    let (_, _, body) = send(&app, mcp(MCP_TOKEN, call)).await;
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"]["isError"], false);
    let text = v["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("1. ") && text.contains("2. ") && !text.contains("3. "), "{text}");

    let call = json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "fetch_page", "arguments": {"url": "http://192.168.1.1/"}}});
    let (_, _, body) = send(&app, mcp(MCP_TOKEN, call)).await;
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"]["isError"], true, "SSRF guard must refuse LAN addresses");

    let (_, _, body) = send(&app, mcp(MCP_TOKEN, json!({"jsonrpc": "2.0", "id": 5, "method": "nope"}))).await;
    assert!(body.contains("-32601"));
}

#[tokio::test]
async fn mcp_incognito_token_only_works_during_an_incognito_run() {
    let dir = tempfile::tempdir().unwrap();
    let (app, state) = app(demo_config(dir.path()));
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "web_search", "arguments": {"query": "x"}}});

    let (_, _, body) = send(&app, mcp(MCP_INCOGNITO_TOKEN, call.clone())).await;
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"]["isError"], true, "gateway closed → refuse");

    let gw = state.gateway.clone().expect("gateway configured");
    let lease = gw.lease("direct", ProxyTarget::Direct).await;
    let (_, _, body) = send(&app, mcp(MCP_INCOGNITO_TOKEN, call.clone())).await;
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"]["isError"], false, "{body}");
    drop(lease);
    assert!(state.store.history(10, None).unwrap().is_empty(), "MCP calls are never recorded");
}

#[tokio::test]
async fn opensearch_uses_public_url() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = demo_config(dir.path());
    cfg.server.public_url = Some("https://search.example.com".into());
    let (app, _) = app(cfg);
    let (_, _, body) = send(&app, get("/opensearch.xml")).await;
    assert!(body.contains("https://search.example.com/search?q={searchTerms}"));
}

#[tokio::test]
async fn default_mode_is_configurable_and_exposed() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = demo_config(dir.path());
    cfg.ui.default_mode = gumshoe::policy::Mode::Deep;
    let (app, _) = app(cfg);
    let (_, _, body) = send(&app, get("/api/meta")).await;
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["default_mode"], "deep");
}

#[tokio::test]
async fn theme_script_is_served_and_allowed_by_csp() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = app(demo_config(dir.path()));
    let (status, headers, body) = send(&app, get("/assets/theme.js")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers["content-type"].to_str().unwrap().starts_with("text/javascript"));
    assert!(body.contains("gumshoe.theme"));
    let (_, _, html) = send(&app, get("/")).await;
    assert!(html.contains("/assets/theme.js") && !html.contains("<script>"), "no inline scripts (CSP)");
}

/// Quick answers go through Gumshoe's Hermes by default: the request asks
/// for the selected model route and tells Hermes not to run tools, the
/// stream says who answered, and /api/status reports the instance's health.
#[tokio::test]
async fn hermes_answers_quick_searches_and_reports_status() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let hermes = MockServer::start().await;
    Mock::given(method("GET")).and(path("/health")).respond_with(ResponseTemplate::new(200)).mount(&hermes).await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "hermes-agent"}, {"id": "local"}]})),
        )
        .mount(&hermes)
        .await;
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"Hermes says hi [1]\"}}]}\n\ndata: [DONE]\n\n";
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200).insert_header("content-type", "text/event-stream").set_body_string(sse),
        )
        .mount(&hermes)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let mut cfg = demo_config(dir.path());
    cfg.providers.push(gumshoe::config::ProviderConfig {
        name: "local".into(),
        base_url: "http://model.invalid/v1".into(),
        model: "qwen".into(),
        api_key: None,
        api_key_env: None,
        local: true,
        temperature: None,
        kind: gumshoe::config::ProviderKind::Openai,
        use_egress: false,
        hermes: None,
    });
    let h = &mut cfg.hermes[0];
    h.kind = gumshoe::config::HermesKind::Hermes;
    h.ephemeral = false;
    h.base_url = format!("{}/v1", hermes.uri());
    h.api_key = Some("hermes-key-0123456789".into());
    h.managed = Some(gumshoe::config::ManagedHermes {
        seed_dir: "hermes-seed".into(),
        provider: Some("local".into()),
        mcp_url: "http://gumshoe:8080/mcp".into(),
        context_length: None,
    });
    cfg.validate().unwrap();
    let (app, _) = app(cfg);

    let (status, _, body) = send(&app, post_json("/api/answer", json!({"query": "rust", "mode": "quick"}))).await;
    assert_eq!(status, StatusCode::OK);
    let evs = events(&body);
    let backend = evs.iter().find(|e| e["type"] == "backend").expect("backend event");
    assert_eq!(backend["label"], "Hermes (demo-hermes) using local");
    let answer: String = evs.iter().filter(|e| e["type"] == "delta").map(|e| e["text"].as_str().unwrap()).collect();
    assert_eq!(answer, "Hermes says hi [1]");

    let reqs = hermes.received_requests().await.unwrap();
    let chat = reqs.iter().find(|r| r.url.path() == "/v1/chat/completions").expect("Hermes was asked");
    assert_eq!(chat.headers["authorization"], "Bearer hermes-key-0123456789");
    let sent: Value = serde_json::from_slice(&chat.body).unwrap();
    assert_eq!(sent["model"], "local", "asks for the selected model route");
    assert!(sent["messages"][0]["content"].as_str().unwrap().contains("do not call any tools"));
    // The generated Hermes config defines that route.
    let yaml = std::fs::read_to_string(dir.path().join("hermes-seed/config.yaml")).unwrap();
    assert!(yaml.contains("\"local\": {model: \"qwen\""), "{yaml}");
    assert!(dir.path().join("hermes-seed/run.sh").exists());

    let (_, _, body) = send(&app, get("/api/status")).await;
    let st: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(st["ai"]["kind"], "hermes");
    assert_eq!(st["ai"]["model"]["name"], "local");
    let probe = &st["hermes"][0];
    assert_eq!((probe["reachable"].as_bool(), probe["key_ok"].as_bool()), (Some(true), Some(true)));
    assert_eq!(probe["model_loaded"], true);
}

#[tokio::test]
async fn doctor_runs_from_the_ui() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = app(demo_config(dir.path()));
    // Mutating (it writes Hermes seeds and calls models): CSRF header required.
    let (status, _, _) = send(&app, Request::post("/api/doctor").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, body) = send(&app, post_json("/api/doctor", json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    let v: Value = serde_json::from_str(&body).unwrap();
    let checks = v["checks"].as_array().unwrap();
    assert!(checks.iter().any(|c| c["name"] == "engine demo-web" && c["status"] == "pass"), "{body}");
}

/// Settings' model dropdown: the server lists the endpoint's models with the
/// stored key, which is only ever sent to the host it was stored for.
#[tokio::test]
async fn model_dropdown_lists_models_with_the_stored_key() {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("authorization", "Bearer sk-stored-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "b-model"}, {"id": "a-model"}]})))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = demo_config(dir.path());
    let base = format!("{}/v1/openai", server.uri());
    cfg.providers.push(gumshoe::config::ProviderConfig {
        name: "deepinfra".into(),
        base_url: base.clone(),
        model: "a-model".into(),
        api_key: Some("sk-stored-key".into()),
        api_key_env: None,
        local: false,
        temperature: None,
        kind: gumshoe::config::ProviderKind::Openai,
        use_egress: false,
        hermes: None,
    });
    let (app, _) = app(cfg);
    let form = |base_url: &str| json!({"name": "deepinfra", "kind": "openai", "base_url": base_url, "model": "", "api_key": "__gumshoe_redacted__"});
    let (status, _, body) = send(&app, post_json("/api/models", form(&base))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["models"], json!(["a-model", "b-model"]));

    // Same name, different host: the stored key is not sent there.
    let other = MockServer::start().await;
    Mock::given(method("GET")).respond_with(ResponseTemplate::new(401)).mount(&other).await;
    let (status, _, _) = send(&app, post_json("/api/models", form(&format!("{}/v1", other.uri())))).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let sent = other.received_requests().await.unwrap();
    assert!(sent.iter().all(|r| !r.headers.contains_key("authorization")), "stored key leaked to another host");
}

/// Deep dive fans the question out into extra searches (like Google's AI
/// Mode), says which, and merges everything.
#[tokio::test]
async fn deep_dive_fans_out_into_extra_searches() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = app(demo_config(dir.path()));
    let (status, _, body) =
        send(&app, post_json("/api/answer", json!({"query": "e-ink tablets", "mode": "deep"}))).await;
    assert_eq!(status, StatusCode::OK);
    let evs = events(&body);
    let queries = evs.iter().find(|e| e["type"] == "queries").expect("queries event");
    assert_eq!(queries["queries"].as_array().unwrap().len(), 3, "{queries}");
    assert!(evs.iter().any(|e| e["type"] == "done"));

    // Quick answers don't fan out by default.
    let (_, _, body) = send(&app, post_json("/api/answer", json!({"query": "e-ink tablets", "mode": "quick"}))).await;
    assert!(!events(&body).iter().any(|e| e["type"] == "queries"));
}

/// Research mode drives Local Deep Research's web API: login (form + CSRF +
/// session cookie), settings, start, poll, report. Emulated with wiremock.
#[tokio::test]
async fn research_mode_runs_local_deep_research() {
    use wiremock::matchers::{body_partial_json, header, method, path, path_regex};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let ldr = MockServer::start().await;
    let form = r#"<form><input type="hidden" name="csrf_token" value="form-csrf"/></form>"#;
    Mock::given(method("GET"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).insert_header("set-cookie", "session=pre; Path=/").set_body_string(form),
        )
        .mount(&ldr)
        .await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .and(header("cookie", "session=pre"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", "/")
                .insert_header("set-cookie", "session=authed; HttpOnly"),
        )
        .mount(&ldr)
        .await;
    let authed = || header("cookie", "session=authed");
    Mock::given(method("GET"))
        .and(path("/auth/csrf-token"))
        .and(authed())
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"csrf_token": "api-csrf"})))
        .mount(&ldr)
        .await;
    // One setting pinned by LDR's environment: fine.
    Mock::given(method("PUT"))
        .and(path("/settings/api/llm.openai_endpoint.url"))
        .respond_with(
            ResponseTemplate::new(403)
                .set_body_string(r#"{"error":"Setting llm.openai_endpoint.url is environment-locked"}"#),
        )
        .mount(&ldr)
        .await;
    Mock::given(method("PUT"))
        .and(path_regex("^/settings/api/"))
        .and(header("x-csrf-token", "api-csrf"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
        .mount(&ldr)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/start_research"))
        .and(authed())
        .and(body_partial_json(json!({"mode": "quick", "model": "qwen", "custom_endpoint": "http://model.invalid/v1", "search_engine": "searxng"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "success", "research_id": "r1"})))
        .mount(&ldr)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/research/r1/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "in_progress", "progress": 40})))
        .up_to_n_times(1)
        .mount(&ldr)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/research/r1/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "completed", "progress": 100})))
        .mount(&ldr)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/research/r1/logs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"message": "Searching for sub-question 1"}])))
        .mount(&ldr)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/report/r1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "content": "# Report\n\nWireGuard uses Curve25519 [1].",
            "sources": [{"title": "WireGuard paper", "url": "https://www.wireguard.com/papers/wireguard.pdf"}]
        })))
        .mount(&ldr)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let mut cfg = demo_config(dir.path());
    cfg.providers.push(gumshoe::config::ProviderConfig {
        name: "local".into(),
        base_url: "http://model.invalid/v1".into(),
        model: "qwen".into(),
        api_key: None,
        api_key_env: None,
        local: true,
        temperature: None,
        kind: gumshoe::config::ProviderKind::Openai,
        use_egress: false,
        hermes: None,
    });
    cfg.ai.default_provider = Some("local".into());
    cfg.research.base_url = ldr.uri();
    cfg.research.password = Some("a-long-generated-password".into());
    let (app, _) = app(cfg);

    let (status, _, body) =
        send(&app, post_json("/api/answer", json!({"query": "how does wireguard work", "mode": "research"}))).await;
    assert_eq!(status, StatusCode::OK);
    let evs = events(&body);
    assert!(
        evs.iter().any(|e| e["type"] == "backend" && e["label"] == "Local Deep Research using local (qwen)"),
        "{body}"
    );
    assert!(evs.iter().any(|e| e["type"] == "step" && e["detail"] == "Searching for sub-question 1"), "{body}");
    assert!(
        evs.iter()
            .any(|e| e["type"] == "sources"
                && e["sources"][0]["url"] == "https://www.wireguard.com/papers/wireguard.pdf")
    );
    let text: String = evs.iter().filter(|e| e["type"] == "delta").map(|e| e["text"].as_str().unwrap()).collect();
    assert_eq!(text, "# Report\n\nWireGuard uses Curve25519 [1].");
    assert!(evs.iter().any(|e| e["type"] == "done"), "{body}");
}

/// LDR searches through Gumshoe at /searxng/<token>: SearXNG's JSON shape,
/// and nothing without the right token.
#[tokio::test]
async fn searxng_endpoint_for_research_needs_its_token() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = demo_config(dir.path());
    cfg.research.search_token = Some("tok-123".into());
    let (app, _) = app(cfg);
    assert_eq!(send(&app, get("/searxng/tok-123")).await.0, StatusCode::OK);
    assert_eq!(send(&app, get("/searxng/wrong/search?q=rust&format=json")).await.0, StatusCode::NOT_FOUND);
    let (status, _, body) = send(&app, get("/searxng/tok-123/search?q=rust&format=json")).await;
    assert_eq!(status, StatusCode::OK);
    let v: Value = serde_json::from_str(&body).unwrap();
    let first = &v["results"][0];
    assert!(first["url"].as_str().unwrap().starts_with("https://") && first["content"].is_string(), "{body}");
}
