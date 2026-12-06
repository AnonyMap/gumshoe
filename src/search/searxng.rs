//! SearXNG (https://docs.searxng.org) via its JSON API.
//!
//! Your instance must allow JSON output: in SearXNG's `settings.yml` add
//! `json` to `search.formats`. A 403 from `/search?format=json` almost always
//! means that setting is missing, so we say so in the error.

use serde::Deserialize;

use super::{RawResult, SearchQuery};
use crate::config::EngineConfig;
use crate::text::{collapse_ws, strip_tags};

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    results: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    #[serde(default)]
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    content: Option<String>,
}

pub async fn search(
    engine: &EngineConfig,
    client: &reqwest::Client,
    q: &SearchQuery,
) -> anyhow::Result<Vec<RawResult>> {
    let base = engine
        .base_url
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("searxng engine needs base_url"))?
        .trim_end_matches('/');
    let mut params =
        vec![("q", q.text.clone()), ("format", "json".to_string()), ("safesearch", q.safe_search.min(2).to_string())];
    if let Some(region) = q.region.as_deref() {
        // SearXNG wants a language like `en-US`; `us-en` (DuckDuckGo style)
        // is flipped so one `region` setting works for both.
        params.push(("language", searx_language(region)));
    }
    // POST: SearXNG accepts form-encoded POSTs, which keeps queries out of
    // its access log and any proxy in between.
    let resp = client.post(format!("{base}/search")).form(&params).send().await?;
    let status = resp.status();
    if status == reqwest::StatusCode::FORBIDDEN {
        anyhow::bail!("HTTP 403 — enable `json` under search.formats in SearXNG settings.yml");
    }
    if !status.is_success() {
        anyhow::bail!("HTTP {status}");
    }
    let body: Response = resp.json().await?;
    Ok(body
        .results
        .into_iter()
        .filter(|i| !i.url.is_empty())
        .map(|i| RawResult {
            title: collapse_ws(&i.title),
            url: i.url,
            snippet: i.content.map(|c| strip_tags(&c)).unwrap_or_default(),
        })
        .collect())
}

/// `us-en` → `en-US`; anything already in `xx-YY` or `xx` form passes through.
fn searx_language(region: &str) -> String {
    match region.split_once('-') {
        Some((a, b))
            if a.len() == 2
                && b.len() == 2
                && a.chars().all(|c| c.is_ascii_lowercase())
                && b.chars().all(|c| c.is_ascii_lowercase()) =>
        {
            format!("{}-{}", b, a.to_ascii_uppercase())
        }
        _ => region.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EngineKind;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn engine(base: &str) -> EngineConfig {
        EngineConfig {
            name: "searx".into(),
            kind: EngineKind::Searxng,
            enabled: true,
            weight: 1.0,
            base_url: Some(base.into()),
            api_key: None,
            api_key_env: None,
            self_routed: false,
        }
    }

    #[test]
    fn language_mapping() {
        assert_eq!(searx_language("us-en"), "en-US");
        assert_eq!(searx_language("en-US"), "en-US");
        assert_eq!(searx_language("all"), "all");
    }

    #[tokio::test]
    async fn parses_json_results() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search"))
            .and(body_string_contains("format=json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [
                    {"url": "https://a.org", "title": "A", "content": "<b>alpha</b> text", "engine": "bing"},
                    {"url": "", "title": "broken"}
                ]
            })))
            .mount(&server)
            .await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let q = SearchQuery { text: "x".into(), region: None, safe_search: 1 };
        let out = search(&engine(&server.uri()), &client, &q).await.unwrap();
        assert_eq!(
            out,
            vec![RawResult { title: "A".into(), url: "https://a.org".into(), snippet: "alpha text".into() }]
        );
    }

    #[tokio::test]
    async fn forbidden_explains_the_json_setting() {
        let server = MockServer::start().await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(403)).mount(&server).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let q = SearchQuery { text: "x".into(), region: None, safe_search: 1 };
        let err = search(&engine(&server.uri()), &client, &q).await.unwrap_err();
        assert!(err.to_string().contains("search.formats"));
    }
}
