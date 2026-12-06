//! DuckDuckGo via its no-JavaScript HTML endpoint.
//!
//! DuckDuckGo has no official API for web results (its "Instant Answer" API
//! only returns abstracts), so this scrapes `https://html.duckduckgo.com/html/`
//! — the same page text-mode browsers use. Consequences worth knowing:
//!
//! * The markup can change without notice. The selectors live in one place
//!   (`parse_results`) and are covered by a fixture test.
//! * DuckDuckGo rate-limits aggressively and VPN exit IPs often get a bot
//!   check ("anomaly" page). We detect that and report a clear error instead
//!   of returning zero results silently.

use scraper::{Html, Selector};

use super::{RawResult, SearchQuery};
use crate::config::EngineConfig;
use crate::text::collapse_ws;

const DEFAULT_BASE: &str = "https://html.duckduckgo.com";

pub async fn search(
    engine: &EngineConfig,
    client: &reqwest::Client,
    q: &SearchQuery,
) -> anyhow::Result<Vec<RawResult>> {
    let base = engine.base_url.as_deref().unwrap_or(DEFAULT_BASE).trim_end_matches('/');
    // `kp` = safe search: 1 strict, -1 moderate, -2 off.
    let kp = match q.safe_search {
        0 => "-2",
        2 => "1",
        _ => "-1",
    };
    let mut form = vec![("q", q.text.as_str()), ("kp", kp), ("b", "")];
    if let Some(region) = q.region.as_deref() {
        form.push(("kl", region));
    }
    // POST keeps the query out of any intermediary's URL logs. (Clients built
    // by `crate::egress` never send a Referer header.)
    let resp = client.post(format!("{base}/html/")).form(&form).send().await?;
    let status = resp.status();
    let body = resp.text().await?;
    if !status.is_success() {
        anyhow::bail!("HTTP {status}");
    }
    if looks_like_bot_check(&body) {
        anyhow::bail!("DuckDuckGo returned a bot check (common from VPN exits); try another engine or tunnel");
    }
    Ok(parse_results(&body))
}

/// DuckDuckGo's anomaly / challenge page.
fn looks_like_bot_check(body: &str) -> bool {
    body.contains("anomaly-modal") || body.contains("challenge-form") || body.contains("/anomaly.js")
}

/// Parse the HTML results page. Ads (`.result--ad`) and DuckDuckGo-internal
/// links are skipped; redirect links (`/l/?uddg=...`) are unwrapped to the
/// real destination so we never route clicks through DuckDuckGo.
pub fn parse_results(html: &str) -> Vec<RawResult> {
    let doc = Html::parse_document(html);
    let result_sel = Selector::parse("div.result, div.web-result").expect("static selector");
    let link_sel = Selector::parse("a.result__a").expect("static selector");
    let snippet_sel = Selector::parse(".result__snippet").expect("static selector");

    let mut out = Vec::new();
    for node in doc.select(&result_sel) {
        let classes = node.value().attr("class").unwrap_or("");
        if classes.contains("result--ad") {
            continue;
        }
        let Some(link) = node.select(&link_sel).next() else { continue };
        let Some(href) = link.value().attr("href") else { continue };
        let Some(url) = unwrap_redirect(href) else { continue };
        let title = collapse_ws(&link.text().collect::<String>());
        let snippet =
            node.select(&snippet_sel).next().map(|s| collapse_ws(&s.text().collect::<String>())).unwrap_or_default();
        if !title.is_empty() && !out.iter().any(|r: &RawResult| r.url == url) {
            out.push(RawResult { title, url, snippet });
        }
    }
    out
}

/// Turn DuckDuckGo hrefs into real destination URLs.
///
/// * `//duckduckgo.com/l/?uddg=<percent-encoded url>&rut=...` → decoded `uddg`
/// * `https://example.com/...` → unchanged
/// * ad clicks (`/y.js`) and other DuckDuckGo-internal links → `None`
pub fn unwrap_redirect(href: &str) -> Option<String> {
    let absolute = if href.starts_with("//") { format!("https:{href}") } else { href.to_string() };
    let parsed = url::Url::parse(&absolute).ok()?;
    let host = parsed.host_str().unwrap_or("");
    if host.ends_with("duckduckgo.com") {
        if parsed.path().starts_with("/l/") {
            return parsed
                .query_pairs()
                .find(|(k, _)| k == "uddg")
                .map(|(_, v)| v.into_owned())
                .filter(|u| u.starts_with("http://") || u.starts_with("https://"));
        }
        return None;
    }
    (parsed.scheme() == "http" || parsed.scheme() == "https").then_some(absolute)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EngineKind;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// Trimmed-down copy of the real markup (structure and class names as
    /// served by html.duckduckgo.com).
    const FIXTURE: &str = r##"<html><body><div class="serp__results"><div id="links" class="results">
      <div class="result results_links results_links_deep result--ad">
        <h2 class="result__title"><a class="result__a" href="https://duckduckgo.com/y.js?ad_provider=x">Buy now</a></h2>
        <a class="result__snippet" href="#">An ad</a>
      </div>
      <div class="result results_links results_links_deep web-result">
        <h2 class="result__title"><a rel="nofollow" class="result__a"
          href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.rust-lang.org%2F&amp;rut=abc">Rust Programming <b>Language</b></a></h2>
        <a class="result__snippet" href="//duckduckgo.com/l/?uddg=x">A language empowering everyone to build <b>reliable</b> software.</a>
      </div>
      <div class="result results_links results_links_deep web-result">
        <h2 class="result__title"><a class="result__a" href="https://doc.rust-lang.org/book/">The Rust Book</a></h2>
        <a class="result__snippet">The official book.</a>
      </div>
    </div></div></body></html>"##;

    #[test]
    fn parses_results_unwraps_redirects_and_skips_ads() {
        let results = parse_results(FIXTURE);
        assert_eq!(results.len(), 2, "ad must be skipped: {results:?}");
        assert_eq!(results[0].url, "https://www.rust-lang.org/");
        assert_eq!(results[0].title, "Rust Programming Language");
        assert_eq!(results[0].snippet, "A language empowering everyone to build reliable software.");
        assert_eq!(results[1].url, "https://doc.rust-lang.org/book/");
    }

    #[test]
    fn unwrap_redirect_rejects_internal_and_non_http() {
        assert_eq!(unwrap_redirect("//duckduckgo.com/y.js?x=1"), None);
        assert_eq!(unwrap_redirect("//duckduckgo.com/l/?uddg=javascript%3Aalert(1)"), None);
        assert_eq!(unwrap_redirect("ftp://x.org"), None);
    }

    fn engine(base: &str) -> EngineConfig {
        EngineConfig {
            name: "ddg".into(),
            kind: EngineKind::Duckduckgo,
            enabled: true,
            weight: 1.0,
            base_url: Some(base.to_string()),
            api_key: None,
            api_key_env: None,
            self_routed: false,
        }
    }

    fn query() -> SearchQuery {
        SearchQuery { text: "rust lang".into(), region: Some("us-en".into()), safe_search: 0 }
    }

    #[tokio::test]
    async fn sends_query_in_post_body_with_settings() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/html/"))
            .and(body_string_contains("q=rust+lang"))
            .and(body_string_contains("kp=-2"))
            .and(body_string_contains("kl=us-en"))
            .respond_with(ResponseTemplate::new(200).set_body_string(FIXTURE))
            .expect(1)
            .mount(&server)
            .await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let results = search(&engine(&server.uri()), &client, &query()).await.unwrap();
        assert_eq!(results.len(), 2);
    }

    #[tokio::test]
    async fn bot_check_is_reported_as_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<div class=\"anomaly-modal\"></div>"))
            .mount(&server)
            .await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let err = search(&engine(&server.uri()), &client, &query()).await.unwrap_err();
        assert!(err.to_string().contains("bot check"));
    }
}
