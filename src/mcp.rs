//! Gumshoe as an MCP server for Hermes (Streamable HTTP transport, JSON
//! responses only, stateless).
//!
//! Hermes config (`$HERMES_HOME/config.yaml`):
//! ```yaml
//! mcp_servers:
//!   gumshoe:
//!     url: "http://gumshoe:8080/mcp"
//!     headers:
//!       Authorization: "Bearer ${env:GUMSHOE_MCP_TOKEN}"
//! ```
//! Tools appear in Hermes as `mcp__gumshoe__web_search` and
//! `mcp__gumshoe__fetch_page`.
//!
//! Two tokens, two contexts:
//!   * `mcp.token`           – normal: searches use `egress.default_route`.
//!   * `mcp.incognito_token` – ephemeral Hermes: searches use the tunnel of
//!     the incognito run currently holding the gateway lease, and are refused
//!     when no incognito run is active. Nothing is ever recorded.
//!
//! Implemented methods: `initialize`, `notifications/*`, `ping`,
//! `tools/list`, `tools/call`. GET (server-initiated streams) → 405.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::ai::fetch;
use crate::config::{Config, resolve_secret};
use crate::egress::gateway::GatewayRoute;
use crate::egress::{ProxyTarget, RouteHandle};
use crate::search;
use crate::state::SharedState;

const SUPPORTED_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Context {
    Normal,
    Incognito,
}

/// POST /mcp
pub async fn handle(State(state): State<SharedState>, headers: HeaderMap, body: Bytes) -> Response {
    let cfg = state.config();
    if !cfg.mcp.enabled {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(ctx) = authenticate(&cfg, &headers) else {
        return (StatusCode::UNAUTHORIZED, [("WWW-Authenticate", "Bearer")], "invalid or missing MCP token")
            .into_response();
    };
    let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
        return axum::Json(rpc_error(Value::Null, -32700, "parse error")).into_response();
    };
    let reply = match msg {
        Value::Array(batch) => {
            let mut out = Vec::new();
            for m in batch {
                if let Some(r) = dispatch(&state, &cfg, ctx, m).await {
                    out.push(r);
                }
            }
            if out.is_empty() { None } else { Some(Value::Array(out)) }
        }
        single => dispatch(&state, &cfg, ctx, single).await,
    };
    match reply {
        Some(v) => axum::Json(v).into_response(),
        // Notifications/responses from the client get 202 with no body.
        None => StatusCode::ACCEPTED.into_response(),
    }
}

/// GET/DELETE /mcp — we never push server-initiated messages.
pub async fn method_not_allowed() -> Response {
    StatusCode::METHOD_NOT_ALLOWED.into_response()
}

fn authenticate(cfg: &Config, headers: &HeaderMap) -> Option<Context> {
    let presented = headers.get("authorization")?.to_str().ok()?.strip_prefix("Bearer ")?.trim();
    let eq = |secret: Option<String>| {
        secret.is_some_and(|s| crate::egress::gateway::constant_time_eq(s.as_bytes(), presented.as_bytes()))
    };
    if eq(resolve_secret(&cfg.mcp.token, &cfg.mcp.token_env)) {
        Some(Context::Normal)
    } else if eq(resolve_secret(&cfg.mcp.incognito_token, &cfg.mcp.incognito_token_env)) {
        Some(Context::Incognito)
    } else {
        None
    }
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

async fn dispatch(state: &SharedState, cfg: &Config, ctx: Context, msg: Value) -> Option<Value> {
    let method = msg.get("method").and_then(Value::as_str)?; // responses from client: ignore
    let id = msg.get("id").cloned()?; // no id = notification: no reply
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    Some(match method {
        "initialize" => {
            let requested = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
            let version = if SUPPORTED_VERSIONS.contains(&requested) { requested } else { SUPPORTED_VERSIONS[0] };
            rpc_result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "gumshoe", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": "Gumshoe searches the web through the user's own metasearch engines and network route. \
                        Use web_search first, then fetch_page on the most relevant results before answering."
                }),
            )
        }
        "ping" => rpc_result(id, json!({})),
        "tools/list" => rpc_result(id, json!({"tools": tool_definitions()})),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match call_tool(state, cfg, ctx, name, &args).await {
                Ok(text) => rpc_result(id, json!({"content": [{"type": "text", "text": text}], "isError": false})),
                Err(ToolError::InvalidParams(m)) => rpc_error(id, -32602, &m),
                Err(ToolError::Failed(m)) => {
                    rpc_result(id, json!({"content": [{"type": "text", "text": m}], "isError": true}))
                }
            }
        }
        _ => rpc_error(id, -32601, "method not found"),
    })
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "web_search",
            "description": "Search the web via Gumshoe's metasearch (several engines, merged and de-duplicated). Returns numbered results with title, URL and snippet.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Search query"},
                    "max_results": {"type": "integer", "minimum": 1, "maximum": 20, "default": 8}
                },
                "required": ["query"]
            }
        },
        {
            "name": "fetch_page",
            "description": "Fetch a public web page and return its readable text (navigation and scripts removed). Internal/private addresses are refused.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "http(s) URL"},
                    "max_chars": {"type": "integer", "minimum": 500, "maximum": 20000, "default": 8000}
                },
                "required": ["url"]
            }
        }
    ])
}

enum ToolError {
    InvalidParams(String),
    Failed(String),
}

/// The route for this call (see module docs).
async fn route_for(state: &SharedState, cfg: &Config, ctx: Context) -> Result<RouteHandle, ToolError> {
    let name = match ctx {
        Context::Normal => cfg.egress.default_route.clone(),
        Context::Incognito => match state.gateway.as_ref().map(|g| g.current()) {
            Some(GatewayRoute::Open { route_name, .. }) => route_name,
            _ => {
                return Err(ToolError::Failed(
                    "No incognito search is in progress; refusing to search outside one.".into(),
                ));
            }
        },
    };
    state.egress.route(cfg, &name).await.map_err(|e| ToolError::Failed(format!("route {name}: {e}")))
}

async fn call_tool(
    state: &SharedState,
    cfg: &Config,
    ctx: Context,
    name: &str,
    args: &Value,
) -> Result<String, ToolError> {
    match name {
        "web_search" => {
            let query = args.get("query").and_then(Value::as_str).filter(|q| !q.trim().is_empty());
            let query = query.ok_or_else(|| ToolError::InvalidParams("query is required".into()))?;
            let max = args.get("max_results").and_then(Value::as_u64).unwrap_or(8).clamp(1, 20) as usize;
            let route = route_for(state, cfg, ctx).await?;
            // Direct client for local engines (see search_all).
            let direct = match state.egress.client_for(&ProxyTarget::Direct).await {
                Ok(c) => c,
                Err(e) => return Err(ToolError::Failed(format!("direct egress: {e}"))),
            };
            // The ephemeral Hermes's searches follow the incognito rules.
            let strict = matches!(ctx, Context::Incognito) && cfg.incognito.require_tunnel;
            let local = search::LocalEngines::for_route(&route, &direct, strict);
            let outcome = search::search_all(&cfg.engines, &cfg.search, &route.client, local, query).await;
            if outcome.results.is_empty() {
                let why = outcome
                    .errors
                    .iter()
                    .map(|e| format!("{}: {}", e.engine, e.message))
                    .collect::<Vec<_>>()
                    .join("; ");
                return Err(ToolError::Failed(format!("No results. {why}")));
            }
            Ok(outcome
                .results
                .iter()
                .take(max)
                .enumerate()
                .map(|(i, r)| format!("{}. {}\n   {}\n   {}", i + 1, r.title, r.url, r.snippet))
                .collect::<Vec<_>>()
                .join("\n\n"))
        }
        "fetch_page" => {
            let url = args
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidParams("url is required".into()))?;
            let max = args.get("max_chars").and_then(Value::as_u64).unwrap_or(8000).clamp(500, 20_000) as usize;
            let route = route_for(state, cfg, ctx).await?;
            let page = fetch::fetch_page(&route, url, max)
                .await
                .map_err(|e| ToolError::Failed(format!("Could not fetch {url}: {e}")))?;
            Ok(format!("Title: {}\nURL: {}\n\n{}", page.title, page.url, page.text))
        }
        other => Err(ToolError::InvalidParams(format!("unknown tool {other:?}"))),
    }
}
