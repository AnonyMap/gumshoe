//! Authentication for the web UI and API.
//!
//! Modes (`[auth] mode`):
//!   * `password` – single user, argon2 hash, in-memory session tokens in an
//!     `HttpOnly; SameSite=Strict` cookie (sessions end on restart, by design)
//!   * `proxy`    – trust a header set by your reverse proxy after it
//!     authenticated the user (Authelia/Authentik forward-auth)
//!   * `none`     – open (LAN/demo)
//!
//! CSRF: the session cookie is `SameSite=Strict`, and every state-changing
//! `/api` request must carry `X-Gumshoe: 1` — a custom header that browsers
//! never attach cross-site without a CORS preflight (which we don't allow).
//!
//! Exempt routes: `/login`, `/healthz`, `/assets/*`, `/opensearch.xml`, and
//! `/mcp` (which has its own bearer tokens).
//!
//! Roles: with `auth.protect = "settings"` (the default) anyone who reaches
//! Gumshoe is a **visitor** and uses it normally — search, answers and (if
//! `visitor_history`) history and saved answers — with no password. The
//! password unlocks the **admin** role for `unlock_minutes`: Settings,
//! SOUL.md, tunnels, Hermes, doctor. Visitor access is an allowlist
//! ([`visitor_allowed`]), so a new route is admin-only unless added there on
//! purpose. Visitors can't pick a different AI than the admin chose.
//! (Hermes itself can't be reprogrammed from a chat either: the managed
//! config has no file, terminal, memory or skills tools — `hermes/managed.rs`.)
//! With `protect = "everything"`, nothing works before signing in.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};

use crate::config::{AuthMode, Config, resolve_secret};
use crate::state::SharedState;

pub const COOKIE: &str = "gumshoe_session";

/// In-memory login sessions: token → expiry.
#[derive(Default)]
pub struct Sessions {
    inner: Mutex<HashMap<String, Instant>>,
}

impl Sessions {
    pub fn create(&self, ttl: Duration) -> String {
        let token = random_token();
        let mut map = self.inner.lock().unwrap();
        let now = Instant::now();
        map.retain(|_, exp| *exp > now); // opportunistic cleanup
        map.insert(token.clone(), now + ttl);
        token
    }

    pub fn valid(&self, token: &str) -> bool {
        let map = self.inner.lock().unwrap();
        map.get(token).is_some_and(|exp| *exp > Instant::now())
    }

    pub fn remove(&self, token: &str) {
        self.inner.lock().unwrap().remove(token);
    }
}

/// 256 bits of OS randomness, hex-encoded.
pub fn random_token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("OS random number generator unavailable");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn hash_password(password: &str) -> anyhow::Result<String> {
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).map_err(|e| anyhow::anyhow!("OS RNG: {e}"))?;
    let salt = SaltString::encode_b64(&raw).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(Argon2::default().hash_password(password.as_bytes(), &salt).map_err(|e| anyhow::anyhow!("{e}"))?.to_string())
}

pub fn verify_password(password: &str, phc: &str) -> bool {
    PasswordHash::new(phc).is_ok_and(|h| Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
}

pub fn password_hash(cfg: &Config) -> Option<String> {
    resolve_secret(&cfg.auth.password_hash, &cfg.auth.password_hash_env)
}

/// How long a password session lasts: an unlock (protect = settings) is
/// short, a full sign-in (protect = everything) long.
pub fn session_ttl(cfg: &Config) -> Duration {
    match cfg.auth.protect {
        crate::config::Protect::Settings => Duration::from_secs(cfg.auth.unlock_minutes.max(1) * 60),
        crate::config::Protect::Everything => Duration::from_secs(cfg.auth.session_ttl_hours.max(1) * 3600),
    }
}

/// Read one cookie value from the request headers.
pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

/// `Set-Cookie` value for a new session (or an expired one to log out).
pub fn session_cookie(cfg: &Config, token: &str, max_age_secs: u64) -> String {
    let secure = cfg.server.public_url.as_deref().is_some_and(|u| u.starts_with("https://"));
    format!(
        "{COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age_secs}{}",
        if secure { "; Secure" } else { "" }
    )
}

fn exempt(path: &str) -> bool {
    path == "/login"
        || path == "/healthz"
        || path == "/opensearch.xml"
        || path == "/mcp"
        // Token in the path, checked by the handler (research.rs).
        || path.starts_with("/searxng/")
        || path.starts_with("/assets/")
}

/// Who is making a request. Handlers read it from request extensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Signed in / unlocked (or `auth.mode = "none"`): everything.
    Admin,
    /// Not signed in, `protect = "settings"`: normal use only.
    Visitor,
}

/// Admin if authenticated; visitor if the password only protects settings;
/// otherwise nobody (sign in first).
pub fn role(state: &SharedState, cfg: &Config, headers: &HeaderMap) -> Option<Role> {
    if is_authenticated(state, cfg, headers) {
        Some(Role::Admin)
    } else if cfg.auth.protect == crate::config::Protect::Settings {
        Some(Role::Visitor)
    } else {
        None
    }
}

/// The complete list of what visitors may do. Everything else is admin-only.
pub fn visitor_allowed(cfg: &Config, method: &Method, path: &str) -> bool {
    let history = cfg.auth.visitor_history
        && (path == "/api/history"
            || path == "/api/saved"
            || path.starts_with("/api/history/")
            || path.starts_with("/api/saved/"));
    match *method {
        Method::GET | Method::HEAD => {
            matches!(path, "/" | "/search" | "/incognito" | "/api/meta" | "/api/status") || history
        }
        Method::POST => matches!(path, "/api/search" | "/api/answer" | "/api/unlock" | "/api/lock") || history,
        Method::DELETE => history,
        _ => false,
    }
}

/// Is this request authenticated under the configured mode?
pub fn is_authenticated(state: &SharedState, cfg: &Config, headers: &HeaderMap) -> bool {
    match cfg.auth.mode {
        AuthMode::None => true,
        AuthMode::Proxy => headers
            .get(cfg.auth.proxy_user_header.as_str())
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| !v.trim().is_empty()),
        AuthMode::Password => cookie(headers, COOKIE).is_some_and(|t| state.sessions.valid(&t)),
    }
}

/// axum middleware enforcing authentication and the CSRF header.
pub async fn require_auth(State(state): State<SharedState>, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    if exempt(&path) {
        return next.run(req).await;
    }
    let cfg = state.config();
    let is_api = path.starts_with("/api/");

    let role = role(&state, &cfg, req.headers());
    if role == Some(Role::Visitor) && !visitor_allowed(&cfg, req.method(), &path) {
        return if is_api {
            (
                StatusCode::FORBIDDEN,
                axum::Json(serde_json::json!({"error": "Locked: unlock Settings with the password first."})),
            )
                .into_response()
        } else {
            Redirect::to("/").into_response()
        };
    }
    let Some(role) = role else {
        return if is_api {
            (StatusCode::UNAUTHORIZED, axum::Json(serde_json::json!({"error": "not logged in"}))).into_response()
        } else if cfg.auth.mode == AuthMode::Proxy {
            (StatusCode::UNAUTHORIZED, "Missing authentication header from reverse proxy").into_response()
        } else {
            Redirect::to("/login").into_response()
        };
    };

    let mutating = !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if is_api && mutating && req.headers().get("x-gumshoe").and_then(|v| v.to_str().ok()) != Some("1") {
        return (
            StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({"error": "missing X-Gumshoe header (CSRF protection)"})),
        )
            .into_response();
    }
    let mut req = req;
    req.extensions_mut().insert(role);
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_and_verify() {
        let h = hash_password("correct horse").unwrap();
        assert!(h.starts_with("$argon2"));
        assert!(verify_password("correct horse", &h));
        assert!(!verify_password("wrong", &h));
        assert!(!verify_password("x", "not-a-hash"));
    }

    #[test]
    fn sessions_expire() {
        let s = Sessions::default();
        let t = s.create(Duration::from_secs(60));
        assert_eq!(t.len(), 64);
        assert!(s.valid(&t));
        s.remove(&t);
        assert!(!s.valid(&t));
        let t = s.create(Duration::ZERO);
        assert!(!s.valid(&t));
    }

    #[test]
    fn cookie_parsing_and_flags() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, "a=1; gumshoe_session=abc; b=2".parse().unwrap());
        assert_eq!(cookie(&h, COOKIE).as_deref(), Some("abc"));
        let mut cfg = Config::default();
        assert!(!session_cookie(&cfg, "t", 1).contains("Secure"));
        cfg.server.public_url = Some("https://s.example".into());
        let c = session_cookie(&cfg, "t", 1);
        assert!(c.contains("Secure") && c.contains("HttpOnly") && c.contains("SameSite=Strict"));
    }
}
