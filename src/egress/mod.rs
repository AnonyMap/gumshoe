//! Egress control: decides HOW every outbound request leaves Gumshoe.
//!
//! A *route* is either `"direct"` or the name of a configured tunnel:
//!
//! | tunnel kind | how traffic flows                                         |
//! |-------------|-----------------------------------------------------------|
//! | `wireguard` | local `wireproxy` child process → SOCKS5 on 127.0.0.1     |
//! | `socks5`    | your SOCKS5 proxy (DNS resolved remotely: `socks5h`)      |
//! | `http`      | your HTTP CONNECT proxy                                   |
//!
//! Invariants (relied on by incognito mode, tested below):
//!   1. Clients never use ambient `HTTP(S)_PROXY` env vars — routing is
//!      always explicit. (reqwest is compiled without `system-proxy`, and we
//!      call `no_proxy()` before adding our own proxy.)
//!   2. SOCKS5 always resolves DNS at the proxy, so lookups do not leak.
//!   3. Clients send no Referer and keep no cookies, so engines/pages cannot
//!      correlate requests across searches.
//!   4. If a tunnel cannot be brought up the request FAILS; we never fall back
//!      to direct.

pub mod dial;
pub mod gateway;
pub mod wireguard;
pub mod wireproxy;

use std::collections::HashMap;
use std::time::Duration;

use tokio::sync::Mutex;

use crate::config::{Config, TunnelKind};

/// Where a connection should go next. `Socks5.addr` is `host:port`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ProxyTarget {
    Direct,
    Socks5 { addr: String, auth: Option<(String, String)> },
    Http { url: String },
}

impl ProxyTarget {
    /// URL form for reqwest. SOCKS uses `socks5h://` so DNS goes through the
    /// proxy (invariant 2).
    fn reqwest_proxy_url(&self) -> Option<String> {
        match self {
            ProxyTarget::Direct => None,
            ProxyTarget::Socks5 { addr, auth: None } => Some(format!("socks5h://{addr}")),
            ProxyTarget::Socks5 { addr, auth: Some((u, p)) } => {
                Some(format!("socks5h://{}:{}@{addr}", urlencoding::encode(u), urlencoding::encode(p)))
            }
            ProxyTarget::Http { url } => Some(url.clone()),
        }
    }
}

/// A resolved route ready to use.
#[derive(Clone)]
pub struct RouteHandle {
    /// `"direct"` or the tunnel name (safe to show in the UI).
    pub name: String,
    pub target: ProxyTarget,
    /// HTTP client that sends everything through `target`.
    pub client: reqwest::Client,
    /// Same route but never follows redirects, so page fetching can check
    /// every hop against the SSRF guard (`ai::fetch`).
    pub fetch_client: reqwest::Client,
}

/// Owns wireproxy processes and caches one reqwest client per target.
pub struct EgressManager {
    pub wireproxy: wireproxy::WireproxyManager,
    /// Keyed by (target, follows_redirects).
    clients: Mutex<HashMap<(ProxyTarget, bool), reqwest::Client>>,
    user_agent: String,
}

impl EgressManager {
    pub fn new(cfg: &Config) -> Self {
        Self {
            wireproxy: wireproxy::WireproxyManager::new(
                cfg.egress.wireproxy_bin.clone(),
                cfg.server.data_dir.join("run"),
            ),
            clients: Mutex::new(HashMap::new()),
            user_agent: cfg.egress.user_agent.clone(),
        }
    }

    /// Resolve a route name to a concrete target, starting wireproxy if the
    /// route is a WireGuard tunnel. Errors if the tunnel is unknown or cannot
    /// start (invariant 4: no silent fallback to direct).
    pub async fn target_for(&self, cfg: &Config, route: &str) -> anyhow::Result<ProxyTarget> {
        if route.is_empty() || route == "direct" {
            return Ok(ProxyTarget::Direct);
        }
        let tunnel = cfg.tunnel(route).ok_or_else(|| anyhow::anyhow!("unknown tunnel {route:?}"))?;
        match tunnel.kind {
            TunnelKind::Wireguard => {
                let file = tunnel.config_file.as_ref().ok_or_else(|| anyhow::anyhow!("tunnel has no config_file"))?;
                let addr = self.wireproxy.ensure(&tunnel.name, &cfg.data_path(file)).await?;
                Ok(ProxyTarget::Socks5 { addr: addr.to_string(), auth: None })
            }
            TunnelKind::Socks5 => parse_socks_url(tunnel.url.as_deref().unwrap_or("")),
            TunnelKind::Http => {
                let url = tunnel.url.clone().unwrap_or_default();
                let parsed = url::Url::parse(&url)?;
                if !matches!(parsed.scheme(), "http" | "https") {
                    anyhow::bail!("http tunnel URL must start with http:// or https://");
                }
                Ok(ProxyTarget::Http { url })
            }
        }
    }

    /// Resolve a route and return a client bound to it.
    pub async fn route(&self, cfg: &Config, route: &str) -> anyhow::Result<RouteHandle> {
        let target = self.target_for(cfg, route).await?;
        let client = self.cached(&target, true).await?;
        let fetch_client = self.cached(&target, false).await?;
        let name = if route.is_empty() { "direct".to_string() } else { route.to_string() };
        Ok(RouteHandle { name, target, client, fetch_client })
    }

    /// Cached reqwest client for a target (following redirects).
    pub async fn client_for(&self, target: &ProxyTarget) -> anyhow::Result<reqwest::Client> {
        self.cached(target, true).await
    }

    async fn cached(&self, target: &ProxyTarget, follow: bool) -> anyhow::Result<reqwest::Client> {
        let mut clients = self.clients.lock().await;
        let key = (target.clone(), follow);
        if let Some(c) = clients.get(&key) {
            return Ok(c.clone());
        }
        let client = build_client(target, &self.user_agent, follow)?;
        clients.insert(key, client.clone());
        Ok(client)
    }

    /// Forget cached clients and stop tunnels (after a settings change).
    pub async fn reset(&self) {
        self.clients.lock().await.clear();
        self.wireproxy.stop_all().await;
    }
}

/// Build a reqwest client that honours invariants 1–3.
pub fn build_client(target: &ProxyTarget, user_agent: &str, follow_redirects: bool) -> anyhow::Result<reqwest::Client> {
    let redirect =
        if follow_redirects { reqwest::redirect::Policy::limited(5) } else { reqwest::redirect::Policy::none() };
    let mut b = reqwest::Client::builder()
        .no_proxy() // invariant 1: ignore ambient proxy env vars
        .user_agent(user_agent)
        .referer(false) // invariant 3
        .connect_timeout(Duration::from_secs(15))
        .redirect(redirect);
    if let Some(url) = target.reqwest_proxy_url() {
        b = b.proxy(reqwest::Proxy::all(url)?);
    }
    Ok(b.build()?)
}

/// True when a URL points at something only reachable from this machine or
/// its networks: loopback, `localhost`, private / shared (CGNAT, Tailscale) /
/// link-local IPs, IPv6 ULA and link-local, single-label DNS names (container
/// DNS, e.g. `searxng`) and local-only suffixes (`host.containers.internal`,
/// `nas.local`, `box.lan`, `*.home.arpa`). A VPN exit cannot reach these, so
/// engine traffic to them uses the direct route (see `search::LocalEngines`).
/// Hostnames are classified by name only: no DNS lookup (invariant 5).
pub fn is_local_url(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    let v4_local = |ip: std::net::Ipv4Addr| {
        let [a, b, ..] = ip.octets();
        ip.is_loopback() || ip.is_private() || ip.is_link_local() || (a == 100 && (64..128).contains(&b))
    };
    match u.host() {
        Some(url::Host::Ipv4(ip)) => v4_local(ip),
        Some(url::Host::Ipv6(ip)) => {
            if let Some(v4) = ip.to_ipv4_mapped() {
                return v4_local(v4);
            }
            let first = ip.segments()[0];
            ip.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            const LOCAL_SUFFIXES: [&str; 5] = [".localhost", ".internal", ".local", ".lan", ".home.arpa"];
            name == "localhost" || !name.contains('.') || LOCAL_SUFFIXES.iter().any(|s| name.ends_with(s))
        }
        None => false,
    }
}

/// `socks5://user:pass@host:port` (or `socks5h://`) → [`ProxyTarget::Socks5`].
pub fn parse_socks_url(raw: &str) -> anyhow::Result<ProxyTarget> {
    let parsed = url::Url::parse(raw).map_err(|e| anyhow::anyhow!("bad SOCKS URL: {e}"))?;
    if !matches!(parsed.scheme(), "socks5" | "socks5h") {
        anyhow::bail!("SOCKS URL must start with socks5:// (got {}://)", parsed.scheme());
    }
    let host = parsed.host_str().ok_or_else(|| anyhow::anyhow!("SOCKS URL has no host"))?;
    let port = parsed.port().unwrap_or(1080);
    let auth = (!parsed.username().is_empty()).then(|| {
        (
            urlencoding::decode(parsed.username()).map(|c| c.into_owned()).unwrap_or_default(),
            urlencoding::decode(parsed.password().unwrap_or("")).map(|c| c.into_owned()).unwrap_or_default(),
        )
    });
    // IPv6 hosts come back bracketed from host_str? No — host_str() returns
    // them bracketed, which is the form `host:port` dialling needs.
    Ok(ProxyTarget::Socks5 { addr: format!("{host}:{port}"), auth })
}

/// Report the public IP seen through a route (Settings → Tunnels → Test).
pub async fn check_ip(route: &RouteHandle, ip_check_url: &str) -> anyhow::Result<String> {
    let body = route
        .client
        .get(ip_check_url)
        .timeout(Duration::from_secs(20))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    // ipify-style `{"ip": "..."}` or a bare IP.
    let ip = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("ip").and_then(|ip| ip.as_str()).map(str::to_string))
        .unwrap_or_else(|| body.trim().to_string());
    Ok(crate::text::truncate_chars(&ip, 64))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn is_local_url_classifies_hosts() {
        assert!(is_local_url("http://searxng:8080/search"));
        assert!(is_local_url("http://localhost:8080/v1"));
        assert!(is_local_url("http://127.0.0.1:8080"));
        assert!(is_local_url("http://192.168.88.22:3000"));
        assert!(is_local_url("http://10.0.0.5"));
        assert!(is_local_url("http://[::1]:8080"));
        assert!(is_local_url("http://host.containers.internal:8888"));
        assert!(is_local_url("http://nas.local/searxng"));
        assert!(is_local_url("http://search.home.arpa"));
        assert!(is_local_url("http://100.101.102.103:8080")); // Tailscale / CGNAT
        assert!(is_local_url("http://[fe80::1]:8080"));
        assert!(is_local_url("http://[fd00::5]"));
        assert!(is_local_url("http://[::ffff:192.168.1.2]"));
        assert!(!is_local_url("http://[::ffff:8.8.8.8]"));
        assert!(!is_local_url("http://100.200.1.1")); // outside 100.64.0.0/10
        assert!(!is_local_url("https://searx.example.org"));
        assert!(!is_local_url("not a url"));
        assert!(!is_local_url("https://api.deepinfra.com/v1/openai"));
        assert!(!is_local_url("https://html.duckduckgo.com/html"));
        assert!(!is_local_url("https://api.search.brave.com/res/v1/web/search"));
    }

    use std::sync::{Arc, Mutex as StdMutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    /// Minimal SOCKS5 server (no auth, CONNECT only) that records the
    /// destinations it was asked for, then splices the connection.
    pub async fn spawn_socks5() -> (String, Arc<StdMutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let seen = Arc::new(StdMutex::new(Vec::new()));
        let seen2 = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut c, _)) = listener.accept().await else { return };
                let seen = seen2.clone();
                tokio::spawn(async move {
                    let mut hdr = [0u8; 2];
                    c.read_exact(&mut hdr).await.ok()?;
                    let mut methods = vec![0u8; hdr[1] as usize];
                    c.read_exact(&mut methods).await.ok()?;
                    c.write_all(&[5, 0]).await.ok()?;
                    let mut req = [0u8; 4];
                    c.read_exact(&mut req).await.ok()?;
                    let host = match req[3] {
                        1 => {
                            let mut ip = [0u8; 4];
                            c.read_exact(&mut ip).await.ok()?;
                            std::net::Ipv4Addr::from(ip).to_string()
                        }
                        3 => {
                            let mut len = [0u8; 1];
                            c.read_exact(&mut len).await.ok()?;
                            let mut name = vec![0u8; len[0] as usize];
                            c.read_exact(&mut name).await.ok()?;
                            String::from_utf8(name).ok()?
                        }
                        _ => return None,
                    };
                    let mut port = [0u8; 2];
                    c.read_exact(&mut port).await.ok()?;
                    let port = u16::from_be_bytes(port);
                    seen.lock().unwrap().push(format!("{host}:{port}"));
                    let mut up = TcpStream::connect((host.as_str(), port)).await.ok()?;
                    c.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.ok()?;
                    tokio::io::copy_bidirectional(&mut c, &mut up).await.ok();
                    Some(())
                });
            }
        });
        (addr, seen)
    }

    #[test]
    fn socks_urls_parse_and_force_remote_dns() {
        let t = parse_socks_url("socks5://alice:p%40ss@10.0.0.2:9050").unwrap();
        assert_eq!(
            t,
            ProxyTarget::Socks5 { addr: "10.0.0.2:9050".into(), auth: Some(("alice".into(), "p@ss".into())) }
        );
        assert!(t.reqwest_proxy_url().unwrap().starts_with("socks5h://"));
        assert!(parse_socks_url("http://x:1").is_err());
    }

    #[tokio::test]
    async fn unknown_tunnel_fails_instead_of_falling_back() {
        let cfg = Config::default();
        let mgr = EgressManager::new(&cfg);
        assert!(mgr.route(&cfg, "nope").await.is_err());
        assert_eq!(mgr.route(&cfg, "direct").await.unwrap().target, ProxyTarget::Direct);
    }

    #[tokio::test]
    async fn socks_route_carries_traffic_and_hostname() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{\"ip\":\"203.0.113.9\"}"))
            .mount(&server)
            .await;
        let (socks_addr, seen) = spawn_socks5().await;

        let mut cfg = Config::default();
        cfg.tunnels.push(crate::config::TunnelConfig {
            name: "s".into(),
            kind: TunnelKind::Socks5,
            config_file: None,
            url: Some(format!("socks5://{socks_addr}")),
        });
        let mgr = EgressManager::new(&cfg);
        let route = mgr.route(&cfg, "s").await.unwrap();
        // Use the hostname `localhost` so we can verify it reached the proxy
        // unresolved (remote DNS, invariant 2).
        let port = server.address().port();
        let ip = check_ip(&route, &format!("http://localhost:{port}/")).await.unwrap();
        assert_eq!(ip, "203.0.113.9");
        assert_eq!(seen.lock().unwrap().as_slice(), [format!("localhost:{port}")]);
    }
}
