//! Brave Search API (https://brave.com/search/api/). Requires an API key,
//! configured as `api_key_env = "BRAVE_API_KEY"` (or inline `api_key`).

use serde::Deserialize;

use super::{RawResult, SearchQuery};
use crate::config::{EngineConfig, resolve_secret};
use crate::text::{collapse_ws, strip_tags};

const DEFAULT_BASE: &str = "https://api.search.brave.com";

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    web: Option<Web>,
}
#[derive(Deserialize)]
struct Web {
    #[serde(default)]
    results: Vec<Item>,
}
#[derive(Deserialize)]
struct Item {
    title: String,
    url: String,
    #[serde(default)]
    description: String,
}

pub async fn search(
    engine: &EngineConfig,
    client: &reqwest::Client,
    q: &SearchQuery,
) -> anyhow::Result<Vec<RawResult>> {
    let key = resolve_secret(&engine.api_key, &engine.api_key_env)
        .ok_or_else(|| anyhow::anyhow!("no API key (set api_key_env)"))?;
    let base = engine.base_url.as_deref().unwrap_or(DEFAULT_BASE).trim_end_matches('/');
    let safe = match q.safe_search {
        0 => "off",
        2 => "strict",
        _ => "moderate",
    };
    // Brave's API is GET-only. The query travels inside TLS to Brave, so the
    // only party that sees this URL is Brave itself.
    let resp = client
        .get(format!("{base}/res/v1/web/search"))
        .query(&[("q", q.text.as_str()), ("count", "20"), ("safesearch", safe)])
        .header("Accept", "application/json")
        .header("X-Subscription-Token", key)
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        anyhow::bail!("HTTP {status}");
    }
    let body: Response = resp.json().await?;
    Ok(body
        .web
        .map(|w| w.results)
        .unwrap_or_default()
        .into_iter()
        .map(|i| RawResult {
            title: collapse_ws(&strip_tags(&i.title)),
            url: i.url,
            snippet: strip_tags(&i.description),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EngineKind;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn sends_key_header_and_parses() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/res/v1/web/search"))
            .and(query_param("q", "hermes"))
            .and(header("X-Subscription-Token", "k123"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "web": {"results": [{"title": "<strong>Hermes</strong>", "url": "https://h.org", "description": "an <strong>agent</strong>"}]}
            })))
            .mount(&server)
            .await;
        let engine = EngineConfig {
            name: "brave".into(),
            kind: EngineKind::Brave,
            enabled: true,
            weight: 1.0,
            base_url: Some(server.uri()),
            api_key: Some("k123".into()),
            api_key_env: None,
            self_routed: false,
        };
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let q = SearchQuery { text: "hermes".into(), region: None, safe_search: 1 };
        let out = search(&engine, &client, &q).await.unwrap();
        assert_eq!(out[0].title, "Hermes");
        assert_eq!(out[0].snippet, "an agent");
    }

    #[tokio::test]
    async fn missing_key_is_a_clear_error() {
        let engine = EngineConfig {
            name: "brave".into(),
            kind: EngineKind::Brave,
            enabled: true,
            weight: 1.0,
            base_url: None,
            api_key: None,
            api_key_env: Some("GUMSHOE_TEST_DEFINITELY_UNSET".into()),
            self_routed: false,
        };
        let client = reqwest::Client::new();
        let q = SearchQuery { text: "x".into(), region: None, safe_search: 1 };
        assert!(search(&engine, &client, &q).await.unwrap_err().to_string().contains("API key"));
    }
}
