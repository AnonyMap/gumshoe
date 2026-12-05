//! Fetching web pages for Deep dive and the MCP `fetch_page` tool.
//!
//! ## SSRF guard
//! URLs come from search results — and, via MCP, from an LLM agent that may
//! have read a prompt-injected page. Without a guard, "fetch
//! http://192.168.1.1/admin" or "http://hermes:8642/..." would let the web
//! reach your LAN through Gumshoe. [`guard_url`] therefore rejects:
//!   * non-http(s) schemes and non-default credentials in URLs;
//!   * `localhost`, single-label hostnames (`hermes`, `searxng`), `.local`,
//!     `.internal`, `.lan`, `.home.arpa`;
//!   * IP literals in loopback/private/link-local/CGNAT/ULA ranges;
//!   * on the DIRECT route only: hostnames that RESOLVE to such addresses.
//!     (Through a tunnel we must not resolve locally — that would leak the
//!     lookup — and the tunnel's far end has no route to your LAN anyway.)
//!
//! Redirects are followed manually (with a no-redirect client) so every hop
//! is checked BEFORE it is requested.

use std::net::IpAddr;
use std::time::Duration;

use futures::StreamExt;

use crate::egress::{ProxyTarget, RouteHandle};
use crate::search::mock;
use crate::text::{extract_readable, truncate_chars};

/// Max bytes downloaded per page (protects memory on huge pages).
const MAX_BYTES: usize = 3 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;

#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub url: String,
    pub title: String,
    pub text: String,
}

/// Fetch a page and return its readable text, truncated to `max_chars`.
pub async fn fetch_page(route: &RouteHandle, url: &str, max_chars: usize) -> anyhow::Result<Page> {
    // Demo URLs are served from memory: no network needed for the showcase.
    if let Some(html) = mock::page_for(url) {
        let (title, text) = extract_readable(&html);
        return Ok(Page { url: url.to_string(), title, text: truncate_chars(&text, max_chars) });
    }

    let mut current = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        guard_url(&current, &route.target).await?;
        let resp = route
            .fetch_client
            .get(&current)
            .timeout(Duration::from_secs(20))
            .header("Accept", "text/html,application/xhtml+xml,text/plain;q=0.9")
            .send()
            .await?;
        let status = resp.status();
        if status.is_redirection() {
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| anyhow::anyhow!("redirect without Location"))?;
            // Relative redirects resolve against the current URL; the next
            // loop iteration guards the new URL before requesting it.
            current = url::Url::parse(&current)?.join(location)?.to_string();
            continue;
        }
        if !status.is_success() {
            anyhow::bail!("HTTP {status}");
        }
        let ctype = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !(ctype.is_empty() || ctype.contains("html") || ctype.contains("text/plain") || ctype.contains("xml")) {
            anyhow::bail!("unsupported content type {ctype}");
        }
        let mut body = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            body.extend_from_slice(&chunk);
            if body.len() >= MAX_BYTES {
                break;
            }
        }
        let raw = String::from_utf8_lossy(&body);
        let (title, text) =
            if ctype.contains("text/plain") { (String::new(), raw.to_string()) } else { extract_readable(&raw) };
        return Ok(Page { url: current, title, text: truncate_chars(&text, max_chars) });
    }
    anyhow::bail!("too many redirects")
}

/// Reject URLs that could reach private infrastructure (see module docs).
pub async fn guard_url(raw: &str, target: &ProxyTarget) -> anyhow::Result<()> {
    let url = url::Url::parse(raw).map_err(|_| anyhow::anyhow!("invalid URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        anyhow::bail!("only http(s) URLs can be fetched");
    }
    if !url.username().is_empty() || url.password().is_some() {
        anyhow::bail!("URLs with credentials are not fetched");
    }
    let host = match url.host() {
        Some(url::Host::Domain(d)) => d.to_ascii_lowercase(),
        Some(url::Host::Ipv4(ip)) => return check_ip(IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => return check_ip(IpAddr::V6(ip)),
        None => anyhow::bail!("URL has no host"),
    };
    let host = host.trim_end_matches('.');
    let internal_suffixes = [".local", ".internal", ".lan", ".home.arpa", ".localhost"];
    if host == "localhost" || !host.contains('.') || internal_suffixes.iter().any(|s| host.ends_with(s)) {
        anyhow::bail!("refusing to fetch internal host {host}");
    }
    if *target == ProxyTarget::Direct {
        let port = url.port_or_known_default().unwrap_or(80);
        let addrs = tokio::net::lookup_host((host, port)).await?;
        for addr in addrs {
            check_ip(addr.ip())?;
        }
    }
    Ok(())
}

fn check_ip(ip: IpAddr) -> anyhow::Result<()> {
    if is_internal(ip) {
        anyhow::bail!("refusing to fetch internal address {ip}");
    }
    Ok(())
}

/// Loopback, private, link-local, CGNAT, ULA, unspecified, multicast, etc.
pub fn is_internal(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || o[0] == 0
                || (o[0] == 100 && (64..=127).contains(&o[1])) // CGNAT 100.64/10 (Tailscale!)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0) // IETF protocol assignments
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // benchmarking
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_internal(IpAddr::V4(v4));
            }
            let seg = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg[0] & 0xfe00) == 0xfc00 // ULA fc00::/7
                || (seg[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn guard_blocks_internal_targets() {
        let direct = ProxyTarget::Direct;
        for bad in [
            "http://localhost:8642/v1",
            "http://127.0.0.1/",
            "http://192.168.1.1/admin",
            "http://10.0.0.5/",
            "http://100.101.102.103/", // tailscale
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://hermes:8642/",
            "http://printer.local/",
            "file:///etc/passwd",
            "http://user:pw@example.com/",
        ] {
            assert!(guard_url(bad, &direct).await.is_err(), "{bad} should be blocked");
        }
    }

    #[tokio::test]
    async fn through_a_tunnel_hostnames_are_not_resolved_locally() {
        // A public-looking name passes without any DNS lookup when tunnelled.
        let socks = ProxyTarget::Socks5 { addr: "127.0.0.1:1".into(), auth: None };
        assert!(guard_url("https://definitely-not-resolvable.example/x", &socks).await.is_ok());
        // …but literal private IPs are still refused.
        assert!(guard_url("http://10.1.2.3/", &socks).await.is_err());
    }

    #[tokio::test]
    async fn demo_pages_need_no_network() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let route = RouteHandle {
            name: "direct".into(),
            target: ProxyTarget::Direct,
            client: client.clone(),
            fetch_client: client,
        };
        let page = fetch_page(&route, "https://docs.gumshoe-demo.example/rust", 10_000).await.unwrap();
        assert!(page.title.contains("rust"));
        assert!(page.text.contains("starting small"));
        assert!(!page.text.contains("Home · About"), "nav stripped");
    }
}
