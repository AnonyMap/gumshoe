//! Incognito egress gateway.
//!
//! ## Why this exists
//! Gumshoe can route its *own* requests through a tunnel, but in agent mode
//! the Hermes container makes requests too (its web tools, page fetches,
//! cloud model calls). To route those through the tunnel chosen for an
//! incognito search, the ephemeral Hermes container is started with
//!
//! ```text
//! HTTP_PROXY=HTTPS_PROXY=http://hermes:<token>@gumshoe:8089
//! ```
//!
//! and placed on an `internal` container network with no other way out.
//! This module is that proxy.
//!
//! ## Behaviour
//! * While an incognito agent run holds a [`Lease`], connections are forwarded
//!   through that run's tunnel ([`ProxyTarget`]).
//! * With no lease the gateway is **closed**: every request gets `403`. So an
//!   idle ephemeral Hermes cannot talk to the internet at all (fail closed).
//! * `direct_hosts` (e.g. your local llama.cpp server) are always dialled
//!   directly — local inference must never go out through a VPN exit. Every
//!   model endpoint marked local is added automatically.
//! * Leases are exclusive: incognito agent runs are serialised so two runs can
//!   never share (or swap) a tunnel mid-flight.
//! * Nothing about destinations is logged.
//!
//! Supports `CONNECT host:port` (HTTPS) and absolute-form plain HTTP
//! (`GET http://host/path`), which is what Python HTTP clients send.

use std::sync::{Arc, RwLock};

use base64::Engine;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, OwnedMutexGuard};

use super::ProxyTarget;
use super::dial::dial;

/// Current state of the gateway.
#[derive(Debug, Clone, PartialEq)]
pub enum GatewayRoute {
    Closed,
    Open { route_name: String, target: ProxyTarget },
}

pub struct Gateway {
    route: RwLock<GatewayRoute>,
    /// Serialises incognito agent runs (see module docs).
    run_lock: Arc<Mutex<()>>,
    token: Option<String>,
    /// Lower-cased `host:port` or bare `host` entries. Updated when settings
    /// change (a newly added local model must be reachable at once).
    direct_hosts: RwLock<Vec<String>>,
}

/// Held for the duration of one incognito agent run. Dropping it closes the
/// gateway again, even if the run panicked or the client disconnected.
pub struct Lease {
    gateway: Arc<Gateway>,
    _guard: OwnedMutexGuard<()>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        *self.gateway.route.write().unwrap() = GatewayRoute::Closed;
    }
}

impl Gateway {
    pub fn new(token: Option<String>, direct_hosts: Vec<String>) -> Arc<Self> {
        Arc::new(Self {
            route: RwLock::new(GatewayRoute::Closed),
            run_lock: Arc::new(Mutex::new(())),
            token: token.filter(|t| !t.is_empty()),
            direct_hosts: RwLock::new(direct_hosts.into_iter().map(|h| h.to_ascii_lowercase()).collect()),
        })
    }

    /// Replace the always-direct hosts (see `Config::gateway_direct_hosts`).
    pub fn set_direct_hosts(&self, hosts: Vec<String>) {
        *self.direct_hosts.write().unwrap() = hosts.into_iter().map(|h| h.to_ascii_lowercase()).collect();
    }

    /// Open the gateway for one run. Waits if another incognito run is active.
    pub async fn lease(self: &Arc<Self>, route_name: &str, target: ProxyTarget) -> Lease {
        let guard = self.run_lock.clone().lock_owned().await;
        *self.route.write().unwrap() = GatewayRoute::Open { route_name: route_name.to_string(), target };
        Lease { gateway: self.clone(), _guard: guard }
    }

    pub fn current(&self) -> GatewayRoute {
        self.route.read().unwrap().clone()
    }

    fn is_direct(&self, host: &str, port: u16) -> bool {
        let host = host.to_ascii_lowercase();
        let with_port = format!("{host}:{port}");
        self.direct_hosts.read().unwrap().iter().any(|d| *d == host || *d == with_port)
    }

    /// Check `Proxy-Authorization: Basic base64(anything:<token>)`.
    fn authorized(&self, headers: &[(String, String)]) -> bool {
        let Some(token) = &self.token else { return true };
        headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("proxy-authorization"))
            .filter_map(|(_, v)| v.strip_prefix("Basic ").or_else(|| v.strip_prefix("basic ")))
            .filter_map(|b64| base64::engine::general_purpose::STANDARD.decode(b64.trim()).ok())
            .filter_map(|raw| String::from_utf8(raw).ok())
            .any(|creds| {
                let password = creds.split_once(':').map(|(_, p)| p).unwrap_or("");
                constant_time_eq(password.as_bytes(), token.as_bytes())
            })
    }
}

/// Accept loop. Runs until the listener errors.
pub async fn serve(listener: TcpListener, gateway: Arc<Gateway>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else { continue };
        let gw = gateway.clone();
        tokio::spawn(async move {
            if let Err(e) = handle(stream, gw).await {
                // Deliberately no destination in the log line.
                tracing::debug!("gateway connection ended: {e}");
            }
        });
    }
}

/// Parsed request head plus any bytes that arrived after it.
struct Head {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    rest: Vec<u8>,
}

async fn read_head(stream: &mut TcpStream) -> anyhow::Result<Head> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    let end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > 32 * 1024 {
            anyhow::bail!("request head too large");
        }
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            anyhow::bail!("client closed before sending a request");
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let rest = buf[end + 4..].to_vec();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let headers =
        lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect();
    Ok(Head { method, target, headers, rest })
}

async fn respond(stream: &mut TcpStream, status: &str, extra: &str, body: &str) -> anyhow::Result<()> {
    let msg = format!(
        "HTTP/1.1 {status}\r\n{extra}Content-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(msg.as_bytes()).await?;
    Ok(())
}

async fn handle(mut client: TcpStream, gw: Arc<Gateway>) -> anyhow::Result<()> {
    let head = read_head(&mut client).await?;

    if !gw.authorized(&head.headers) {
        return respond(
            &mut client,
            "407 Proxy Authentication Required",
            "Proxy-Authenticate: Basic realm=\"gumshoe\"\r\n",
            "proxy auth required\n",
        )
        .await;
    }

    // Work out the destination.
    let is_connect = head.method.eq_ignore_ascii_case("CONNECT");
    let (host, port, origin_form) = if is_connect {
        let (h, p) = split_host_port(&head.target, 443)?;
        (h, p, None)
    } else {
        let url = match url::Url::parse(&head.target) {
            Ok(u) if u.scheme() == "http" => u,
            _ => return respond(&mut client, "400 Bad Request", "", "only CONNECT or absolute http:// URLs\n").await,
        };
        let host = url.host_str().unwrap_or("").to_string();
        let port = url.port_or_known_default().unwrap_or(80);
        let mut path = url.path().to_string();
        if let Some(q) = url.query() {
            path.push('?');
            path.push_str(q);
        }
        (host, port, Some(path))
    };

    // Pick the route: direct_hosts bypass, otherwise the active lease.
    let target = if gw.is_direct(&host, port) {
        ProxyTarget::Direct
    } else {
        match gw.current() {
            GatewayRoute::Open { target, .. } => target,
            GatewayRoute::Closed => {
                return respond(
                    &mut client,
                    "403 Forbidden",
                    "",
                    "gumshoe gateway is closed: no incognito search in progress\n",
                )
                .await;
            }
        }
    };

    let mut upstream = match dial(&target, &host, port).await {
        Ok(s) => s,
        Err(e) => return respond(&mut client, "502 Bad Gateway", "", &format!("upstream connect failed: {e}\n")).await,
    };

    match origin_form {
        None => {
            client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
        }
        Some(path) => {
            // Re-issue the request in origin form, stripping hop-by-hop and
            // proxy headers (they must not reach the destination).
            let mut out = format!("{} {} HTTP/1.1\r\n", head.method, path);
            for (k, v) in &head.headers {
                let lk = k.to_ascii_lowercase();
                if matches!(lk.as_str(), "proxy-authorization" | "proxy-connection" | "connection" | "keep-alive") {
                    continue;
                }
                out.push_str(&format!("{k}: {v}\r\n"));
            }
            out.push_str("Connection: close\r\n\r\n");
            upstream.write_all(out.as_bytes()).await?;
        }
    }
    if !head.rest.is_empty() {
        upstream.write_all(&head.rest).await?;
    }
    tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
    Ok(())
}

fn split_host_port(authority: &str, default_port: u16) -> anyhow::Result<(String, u16)> {
    // [v6]:port
    if let Some(rest) = authority.strip_prefix('[') {
        let (h, p) = rest.split_once(']').ok_or_else(|| anyhow::anyhow!("bad authority"))?;
        let port = p.strip_prefix(':').map(str::parse).transpose()?.unwrap_or(default_port);
        return Ok((h.to_string(), port));
    }
    match authority.rsplit_once(':') {
        Some((h, p)) => Ok((h.to_string(), p.parse()?)),
        None => Ok((authority.to_string(), default_port)),
    }
}

/// Compare secrets without an early exit on the first differing byte.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::egress::tests::spawn_socks5;

    /// Echo server: replies with whatever it receives.
    async fn spawn_echo() -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = l.accept().await else { return };
                tokio::spawn(async move {
                    let (mut r, mut w) = s.split();
                    let _ = tokio::io::copy(&mut r, &mut w).await;
                });
            }
        });
        port
    }

    async fn spawn_gateway(gw: Arc<Gateway>) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(serve(l, gw));
        port
    }

    fn basic(token: &str) -> String {
        format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("hermes:{token}")))
    }

    async fn connect_via(gw_port: u16, dest: &str, auth: Option<&str>) -> (String, TcpStream) {
        let mut s = TcpStream::connect(("127.0.0.1", gw_port)).await.unwrap();
        let auth = auth.map(|a| format!("Proxy-Authorization: {a}\r\n")).unwrap_or_default();
        s.write_all(format!("CONNECT {dest} HTTP/1.1\r\nHost: {dest}\r\n{auth}\r\n").as_bytes()).await.unwrap();
        let mut buf = vec![0u8; 512];
        let n = s.read(&mut buf).await.unwrap();
        (String::from_utf8_lossy(&buf[..n]).into_owned(), s)
    }

    #[tokio::test]
    async fn closed_gateway_refuses_everything() {
        let gw = Gateway::new(None, vec![]);
        let port = spawn_gateway(gw).await;
        let (resp, _) = connect_via(port, "example.com:443", None).await;
        assert!(resp.starts_with("HTTP/1.1 403"), "{resp}");
    }

    #[tokio::test]
    async fn missing_or_wrong_token_gets_407() {
        let gw = Gateway::new(Some("s3cret".into()), vec![]);
        let port = spawn_gateway(gw).await;
        assert!(connect_via(port, "x:1", None).await.0.starts_with("HTTP/1.1 407"));
        assert!(connect_via(port, "x:1", Some(&basic("wrong"))).await.0.starts_with("HTTP/1.1 407"));
    }

    #[tokio::test]
    async fn lease_routes_through_tunnel_and_closes_on_drop() {
        let echo = spawn_echo().await;
        let (socks, seen) = spawn_socks5().await;
        let gw = Gateway::new(Some("s3cret".into()), vec![]);
        let port = spawn_gateway(gw.clone()).await;

        let lease = gw.lease("vpn", ProxyTarget::Socks5 { addr: socks, auth: None }).await;
        let dest = format!("localhost:{echo}");
        let (resp, mut s) = connect_via(port, &dest, Some(&basic("s3cret"))).await;
        assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
        s.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        s.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping");
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            std::slice::from_ref(&dest),
            "went through the tunnel, hostname unresolved"
        );

        drop(lease);
        assert_eq!(gw.current(), GatewayRoute::Closed);
        let (resp, _) = connect_via(port, &dest, Some(&basic("s3cret"))).await;
        assert!(resp.starts_with("HTTP/1.1 403"), "closed again after the run: {resp}");
    }

    #[tokio::test]
    async fn direct_hosts_bypass_even_when_closed() {
        let echo = spawn_echo().await;
        let gw = Gateway::new(None, vec![format!("127.0.0.1:{echo}")]);
        let port = spawn_gateway(gw).await;
        let (resp, _) = connect_via(port, &format!("127.0.0.1:{echo}"), None).await;
        assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
    }

    #[tokio::test]
    async fn plain_http_is_forwarded_in_origin_form() {
        use wiremock::matchers::{header_exists, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok-models"))
            .mount(&server)
            .await;
        // Proxy auth header must be stripped before reaching the origin.
        Mock::given(header_exists("proxy-authorization"))
            .respond_with(ResponseTemplate::new(500))
            .with_priority(1)
            .mount(&server)
            .await;
        let gw = Gateway::new(Some("t".into()), vec![]);
        let _lease = gw.lease("direct", ProxyTarget::Direct).await;
        let port = spawn_gateway(gw.clone()).await;
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let req = format!(
            "GET {}/v1/models HTTP/1.1\r\nHost: {}\r\nProxy-Authorization: {}\r\n\r\n",
            server.uri(),
            server.address(),
            basic("t")
        );
        s.write_all(req.as_bytes()).await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
        assert!(out.ends_with("ok-models"));
    }

    #[tokio::test]
    async fn leases_are_exclusive() {
        let gw = Gateway::new(None, vec![]);
        let first = gw.lease("a", ProxyTarget::Direct).await;
        let gw2 = gw.clone();
        let waiter = tokio::spawn(async move {
            let _second = gw2.lease("b", ProxyTarget::Direct).await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!waiter.is_finished(), "second run must wait for the first");
        drop(first);
        waiter.await.unwrap();
    }

    #[test]
    fn authority_parsing() {
        assert_eq!(split_host_port("a.com:8443", 443).unwrap(), ("a.com".into(), 8443));
        assert_eq!(split_host_port("[::1]:80", 443).unwrap(), ("::1".into(), 80));
        assert_eq!(split_host_port("a.com", 443).unwrap(), ("a.com".into(), 443));
    }
}
