//! HTTP layer: routes, pages, static assets and security headers.
//!
//! The UI is a single static page (`assets/index.html` + `app.js` +
//! `style.css`) compiled into the binary with `include_str!`, so the
//! container needs no asset directory. All dynamic data comes from the JSON
//! API in [`api`].

pub mod api;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Form, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{delete, get, post};
use serde::Deserialize;
use std::time::Duration;

use crate::auth;
use crate::config::AuthMode;
use crate::mcp;
use crate::state::SharedState;

const INDEX_HTML: &str = include_str!("assets/index.html");
const APP_JS: &str = include_str!("assets/app.js");
const THEME_JS: &str = include_str!("assets/theme.js");
const STYLE_CSS: &str = include_str!("assets/style.css");
const LOGO_SVG: &str = include_str!("assets/logo.svg");
const LOGIN_HTML: &str = include_str!("assets/login.html");

/// Build the full application router.
pub fn router(state: SharedState) -> Router {
    let api = Router::new()
        .route("/api/meta", get(api::meta))
        .route("/api/search", post(api::search))
        .route("/api/answer", post(api::answer))
        .route("/api/history", get(api::history).delete(api::clear_history))
        .route("/api/history/{id}", delete(api::delete_history))
        .route("/api/saved", get(api::saved_list).post(api::save))
        .route("/api/saved/{id}", get(api::saved_get).delete(api::saved_delete))
        .route("/api/settings", get(api::settings_get).put(api::settings_put))
        .route("/api/soul", get(api::soul_get).put(api::soul_put))
        .route("/api/soul/reset", post(api::soul_reset))
        .route("/api/tunnels/wireguard", post(api::tunnel_upload))
        .route("/api/tunnels/{name}", delete(api::tunnel_delete))
        .route("/api/tunnels/{name}/test", post(api::tunnel_test))
        .route("/api/status", get(api::status))
        .route("/api/doctor", post(api::doctor));

    Router::new()
        // `/`, `/search?q=` (browser search-bar integration) and `/incognito`
        // all serve the same page; the script reads the path.
        .route("/", get(index))
        .route("/search", get(index))
        .route("/incognito", get(index))
        .route("/login", get(login_page).post(login_submit))
        .route("/logout", post(logout))
        .route("/healthz", get(|| async { "ok" }))
        .route("/opensearch.xml", get(opensearch))
        .route("/assets/{file}", get(asset))
        .route("/mcp", post(mcp::handle).get(mcp::method_not_allowed).delete(mcp::method_not_allowed))
        .merge(api)
        .layer(middleware::from_fn_with_state(state.clone(), auth::require_auth))
        .layer(middleware::from_fn(security_headers))
        // 1 MiB is plenty for configs, SOUL.md and saved answers.
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .with_state(state)
}

/// Headers on every response.
///
/// * `Cache-Control: no-store` (except static assets) so neither the browser
///   nor a proxy keeps copies of results or answers.
/// * `Referrer-Policy: no-referrer` so clicking a result never tells the
///   destination what you searched for or where you came from.
/// * A strict CSP: only our own script/style, no inline code, no framing.
async fn security_headers(req: Request, next: Next) -> Response {
    let is_asset = req.uri().path().starts_with("/assets/");
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    let set = |h: &mut HeaderMap, k: &'static str, v: &'static str| {
        h.insert(k, HeaderValue::from_static(v));
    };
    set(h, "cache-control", if is_asset { "public, max-age=300" } else { "no-store" });
    set(h, "referrer-policy", "no-referrer");
    set(h, "x-content-type-options", "nosniff");
    set(h, "x-frame-options", "DENY");
    set(h, "permissions-policy", "camera=(), microphone=(), geolocation=(), interest-cohort=()");
    set(
        h,
        "content-security-policy",
        "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; \
         frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
    );
    resp
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn asset(Path(file): Path<String>) -> Response {
    let (body, ctype) = match file.as_str() {
        "app.js" => (APP_JS, "text/javascript; charset=utf-8"),
        "theme.js" => (THEME_JS, "text/javascript; charset=utf-8"),
        "style.css" => (STYLE_CSS, "text/css; charset=utf-8"),
        "logo.svg" => (LOGO_SVG, "image/svg+xml"),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    ([(header::CONTENT_TYPE, ctype)], body).into_response()
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

fn render_login(cfg: &crate::config::Config, error: Option<&str>) -> Html<String> {
    let msg = error.map(|e| format!("<p class=\"login-error\">{}</p>", escape_html(e))).unwrap_or_default();
    // Guest mode: signing in is optional, so offer the way back.
    let guest =
        if cfg.auth.guests { "<p class=\"login-guest\"><a href=\"/\">Search without signing in</a></p>" } else { "" };
    Html(LOGIN_HTML.replace("{{error}}", &msg).replace("{{guest}}", guest))
}

async fn login_page(State(state): State<SharedState>) -> Response {
    let cfg = state.config();
    if cfg.auth.mode != AuthMode::Password {
        return Redirect::to("/").into_response();
    }
    if auth::password_hash(&cfg).is_none() {
        return render_login(
            &cfg,
            Some(
            "No password is set. Run `gumshoe hash-password`, put the result in GUMSHOE_PASSWORD_HASH, and restart.",
        ),
        )
        .into_response();
    }
    render_login(&cfg, None).into_response()
}

#[derive(Deserialize)]
struct LoginForm {
    password: String,
}

async fn login_submit(State(state): State<SharedState>, Form(form): Form<LoginForm>) -> Response {
    let cfg = state.config();
    if cfg.auth.mode != AuthMode::Password {
        return Redirect::to("/").into_response();
    }
    let ok = auth::password_hash(&cfg).is_some_and(|h| auth::verify_password(&form.password, &h));
    if !ok {
        // Slow down guessing. Single-user app: a fixed delay is enough.
        tokio::time::sleep(Duration::from_secs(1)).await;
        return (StatusCode::UNAUTHORIZED, render_login(&cfg, Some("Wrong password."))).into_response();
    }
    let ttl = Duration::from_secs(cfg.auth.session_ttl_hours.max(1) * 3600);
    let token = state.sessions.create(ttl);
    let mut resp = Redirect::to("/").into_response();
    if let Ok(v) = HeaderValue::from_str(&auth::session_cookie(&cfg, &token, ttl.as_secs())) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    resp
}

async fn logout(State(state): State<SharedState>, headers: HeaderMap) -> Response {
    if let Some(t) = auth::cookie(&headers, auth::COOKIE) {
        state.sessions.remove(&t);
    }
    let mut resp = Redirect::to("/login").into_response();
    if let Ok(v) = HeaderValue::from_str(&auth::session_cookie(&state.config(), "", 0)) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    resp
}

/// OpenSearch description so browsers can add Gumshoe as a search engine.
/// Uses `server.public_url`, falling back to the request's Host header.
/// (Only normal mode is offered: a GET URL puts the query in browser history
/// and proxy logs, which incognito must avoid.)
async fn opensearch(State(state): State<SharedState>, headers: HeaderMap) -> Response {
    let base = state.config().server.public_url.unwrap_or_else(|| {
        let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("localhost:8080");
        format!("http://{host}")
    });
    let base = escape_html(base.trim_end_matches('/'));
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<OpenSearchDescription xmlns="http://a9.com/-/spec/opensearch/1.1/">
  <ShortName>Gumshoe</ShortName>
  <Description>Private metasearch with AI answers</Description>
  <InputEncoding>UTF-8</InputEncoding>
  <Image width="64" height="64" type="image/svg+xml">{base}/assets/logo.svg</Image>
  <Url type="text/html" method="get" template="{base}/search?q={{searchTerms}}"/>
</OpenSearchDescription>"#
    );
    ([(header::CONTENT_TYPE, "application/opensearchdescription+xml")], xml).into_response()
}
