//! OpenAI-compatible chat-completions client (streaming and non-streaming).
//!
//! The same wire format serves three backends:
//!   * LLM providers for Quick/Deep modes (llama.cpp, vLLM, Ollama, OpenRouter…)
//!   * Hermes Agent's API server (`/v1/chat/completions`), which adds
//!     `event: hermes.tool.progress` SSE events for tool activity
//!   * the built-in mock (demo mode), see [`mock`]
//!
//! Callers get a stream of [`LlmEvent`]s and never touch SSE details.

pub mod mock;
pub mod sse;

use std::time::Duration;

use futures::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::{ProviderConfig, resolve_secret};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn system(c: impl Into<String>) -> Self {
        Self { role: "system".into(), content: c.into() }
    }
    pub fn user(c: impl Into<String>) -> Self {
        Self { role: "user".into(), content: c.into() }
    }
}

/// One thing that happened in a streamed completion.
#[derive(Debug, Clone, PartialEq)]
pub enum LlmEvent {
    /// Visible answer text.
    Delta(String),
    /// Model "thinking" text (`reasoning_content`), shown collapsed in the UI.
    Reasoning(String),
    /// Hermes tool activity: (tool name, short detail).
    Tool(String, String),
}

/// Everything needed to call one chat-completions endpoint.
#[derive(Clone)]
pub struct ChatEndpoint {
    pub http: reqwest::Client,
    /// Base URL including `/v1`.
    pub base_url: String,
    pub api_key: Option<String>,
    pub timeout: Duration,
    /// Extra JSON fields merged into the request body (model, provider, …).
    pub extra_body: serde_json::Map<String, Value>,
}

impl ChatEndpoint {
    pub fn for_provider(p: &ProviderConfig, http: reqwest::Client, timeout: Duration) -> Self {
        let mut extra = serde_json::Map::new();
        extra.insert("model".into(), json!(p.model));
        if let Some(t) = p.temperature {
            extra.insert("temperature".into(), json!(t));
        }
        Self {
            http,
            base_url: p.base_url.clone(),
            api_key: resolve_secret(&p.api_key, &p.api_key_env),
            timeout,
            extra_body: extra,
        }
    }

    fn request(&self, messages: &[ChatMessage], stream: bool) -> reqwest::RequestBuilder {
        let mut body = serde_json::Map::new();
        body.insert("messages".into(), json!(messages));
        body.insert("stream".into(), json!(stream));
        for (k, v) in &self.extra_body {
            body.insert(k.clone(), v.clone());
        }
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let mut req = self.http.post(url).timeout(self.timeout).json(&Value::Object(body));
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key);
        }
        req
    }

    /// Non-streaming completion; returns the message text.
    pub async fn complete(&self, messages: &[ChatMessage]) -> anyhow::Result<String> {
        let resp = self.request(messages, false).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("LLM HTTP {status}: {}", crate::text::truncate_chars(&body, 300));
        }
        let v: Value = resp.json().await?;
        v.pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .map(strip_think_tags)
            .ok_or_else(|| anyhow::anyhow!("LLM response had no choices[0].message.content"))
    }

    /// Streaming completion.
    pub fn stream(&self, messages: Vec<ChatMessage>) -> impl Stream<Item = anyhow::Result<LlmEvent>> + Send + 'static {
        let req = self.request(&messages, true);
        async_stream::try_stream! {
            let resp = req.send().await?;
            let status = resp.status();
            if !status.is_success() {
                let body = resp.text().await.unwrap_or_default();
                Err(anyhow::anyhow!("HTTP {status}: {}", crate::text::truncate_chars(&body, 300)))?;
                return;
            }
            let mut parser = sse::SseParser::new();
            let mut bytes = resp.bytes_stream();
            let mut think = ThinkFilter::default();
            'outer: while let Some(chunk) = bytes.next().await {
                let chunk = chunk?;
                for ev in parser.feed(&chunk) {
                    if ev.data.trim() == "[DONE]" {
                        break 'outer;
                    }
                    for out in interpret(&ev, &mut think)? {
                        yield out;
                    }
                }
            }
            if let Some(ev) = parser.finish()
                && ev.data.trim() != "[DONE]" {
                    for out in interpret(&ev, &mut think)? {
                        yield out;
                    }
                }
            for out in think.finish() {
                yield out;
            }
        }
    }
}

/// Turn one SSE event into zero or more [`LlmEvent`]s.
/// Errors reported inside the stream (`{"error": {...}}`) become `Err`.
fn interpret(ev: &sse::SseEvent, think: &mut ThinkFilter) -> anyhow::Result<Vec<LlmEvent>> {
    let Ok(v) = serde_json::from_str::<Value>(&ev.data) else { return Ok(Vec::new()) };
    match ev.event.as_deref() {
        Some("hermes.tool.progress") => {
            // Hermes sends one frame with status "running" when a tool starts
            // and one with "completed" when it ends; show each tool once.
            if v.get("status").and_then(Value::as_str) == Some("completed") {
                return Ok(Vec::new());
            }
            let (tool, detail) = tool_progress(&v);
            Ok(vec![LlmEvent::Tool(tool, detail)])
        }
        Some(e) if e != "message" => Ok(Vec::new()), // unknown named events are ignored
        _ => {
            if let Some(err) = v.get("error") {
                let msg = err.get("message").and_then(Value::as_str).unwrap_or("stream error");
                anyhow::bail!("{msg}");
            }
            let delta = v.pointer("/choices/0/delta");
            let mut out = Vec::new();
            if let Some(r) =
                delta.and_then(|d| d.get("reasoning_content").or_else(|| d.get("reasoning"))).and_then(Value::as_str)
                && !r.is_empty()
            {
                out.push(LlmEvent::Reasoning(r.to_string()));
            }
            if let Some(c) = delta.and_then(|d| d.get("content")).and_then(Value::as_str) {
                out.extend(think.push(c));
            }
            Ok(out)
        }
    }
}

/// Extract (tool, detail) from a `hermes.tool.progress` payload. The exact
/// field names have varied between Hermes versions, so try several.
pub fn tool_progress(v: &Value) -> (String, String) {
    let pick = |keys: &[&str]| keys.iter().find_map(|k| v.get(*k).and_then(Value::as_str)).map(str::to_string);
    let tool = pick(&["tool", "name", "tool_name", "function"]).unwrap_or_else(|| "tool".into());
    let detail = pick(&["preview", "message", "label", "status", "detail"])
        .or_else(|| v.get("args").or_else(|| v.get("arguments")).map(|a| a.to_string()))
        .unwrap_or_default();
    (tool, crate::text::truncate_chars(&detail, 300))
}

/// Many local reasoning models (Qwen3, DeepSeek-R1 …) emit `<think>…</think>`
/// inline in `content`. Route that to [`LlmEvent::Reasoning`] so the answer
/// text stays clean. Works across chunk boundaries.
#[derive(Default)]
struct ThinkFilter {
    inside: bool,
    pending: String,
}

impl ThinkFilter {
    fn push(&mut self, text: &str) -> Vec<LlmEvent> {
        self.pending.push_str(text);
        let mut out = Vec::new();
        loop {
            let tag = if self.inside { "</think>" } else { "<think>" };
            if let Some(pos) = self.pending.find(tag) {
                let before: String = self.pending.drain(..pos).collect();
                self.pending.drain(..tag.len());
                emit(&mut out, self.inside, before);
                self.inside = !self.inside;
                continue;
            }
            // Keep a possible partial tag at the end for the next chunk.
            let keep = partial_suffix(&self.pending, tag);
            let cut = self.pending.len() - keep;
            let ready: String = self.pending.drain(..cut).collect();
            emit(&mut out, self.inside, ready);
            break;
        }
        out
    }
}

impl ThinkFilter {
    /// Flush text held back as a possible partial tag at end of stream.
    fn finish(&mut self) -> Vec<LlmEvent> {
        let mut out = Vec::new();
        emit(&mut out, self.inside, std::mem::take(&mut self.pending));
        out
    }
}

fn emit(out: &mut Vec<LlmEvent>, inside: bool, text: String) {
    if text.is_empty() {
        return;
    }
    out.push(if inside { LlmEvent::Reasoning(text) } else { LlmEvent::Delta(text) });
}

/// Length of the longest suffix of `s` that is a proper prefix of `tag`.
fn partial_suffix(s: &str, tag: &str) -> usize {
    (1..tag.len())
        .rev()
        .find(|&n| s.len() >= n && s.is_char_boundary(s.len() - n) && tag.starts_with(&s[s.len() - n..]))
        .unwrap_or(0)
}

/// Non-streaming variant of the think filter.
fn strip_think_tags(s: &str) -> String {
    let mut f = ThinkFilter::default();
    let mut out: String =
        f.push(s).into_iter().filter_map(|e| if let LlmEvent::Delta(t) = e { Some(t) } else { None }).collect();
    if !f.inside {
        out.push_str(&f.pending);
    }
    out.trim().to_string()
}

/// Where an OpenAI-compatible server lists its models: `{base_url}/models`
/// first, then the same request one and two path levels up. Most servers
/// answer the first (llama.cpp, vLLM, Ollama, OpenRouter); DeepInfra's chat
/// API lives at `/v1/openai` but lists models at `/v1/models`.
fn model_list_urls(base_url: &str) -> Vec<String> {
    let Ok(mut u) = url::Url::parse(base_url.trim_end_matches('/')) else { return Vec::new() };
    u.set_query(None);
    let mut segments: Vec<String> =
        u.path_segments().map(|s| s.filter(|x| !x.is_empty()).map(String::from).collect()).unwrap_or_default();
    let mut urls = Vec::new();
    for _ in 0..3 {
        let mut candidate = u.clone();
        let path = segments.iter().chain(std::iter::once(&"models".to_string())).cloned().collect::<Vec<_>>();
        candidate.set_path(&path.join("/"));
        urls.push(candidate.to_string());
        // Keep at least one segment (".../v1/models"): never list the site root.
        if segments.len() <= 1 {
            break;
        }
        segments.pop();
    }
    urls
}

/// List the model ids an OpenAI-compatible endpoint offers (for the model
/// dropdown in Settings). Sorted, de-duplicated. `http` must come from
/// `egress::build_client` (invariant 3).
pub async fn list_models(http: &reqwest::Client, base_url: &str, api_key: Option<&str>) -> anyhow::Result<Vec<String>> {
    #[derive(Deserialize)]
    struct Listing {
        data: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        id: String,
    }
    let urls = model_list_urls(base_url);
    if urls.is_empty() {
        anyhow::bail!("{base_url:?} is not a valid URL");
    }
    let mut last = String::new();
    let mut answered = false;
    for url in urls {
        let mut req = http.get(&url).timeout(Duration::from_secs(15));
        if let Some(k) = api_key {
            req = req.bearer_auth(k);
        }
        let resp = req.send().await;
        answered |= resp.is_ok();
        match resp {
            Ok(r) if r.status().is_success() => match r.json::<Listing>().await {
                Ok(l) => {
                    let mut ids: Vec<String> = l.data.into_iter().map(|e| e.id).filter(|i| !i.is_empty()).collect();
                    ids.sort_unstable_by_key(|i| i.to_lowercase());
                    ids.dedup();
                    return Ok(ids);
                }
                Err(e) => last = format!("{url}: not a model list ({e})"),
            },
            // A wrong key won't get better one level up: say so now.
            Ok(r)
                if r.status() == reqwest::StatusCode::UNAUTHORIZED || r.status() == reqwest::StatusCode::FORBIDDEN =>
            {
                anyhow::bail!("{url}: HTTP {}: check the API key", r.status());
            }
            Ok(r) => last = format!("{url}: HTTP {}", r.status()),
            Err(e) => last = format!("{url}: {e}"),
        }
    }
    if !answered {
        anyhow::bail!("can't reach {base_url}: is the server running? ({last})");
    }
    anyhow::bail!("this endpoint doesn't list its models ({last}); type the model name instead")
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn endpoint(base: &str) -> ChatEndpoint {
        let mut extra = serde_json::Map::new();
        extra.insert("model".into(), json!("m1"));
        ChatEndpoint {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            base_url: format!("{base}/v1"),
            api_key: Some("k".into()),
            timeout: Duration::from_secs(5),
            extra_body: extra,
        }
    }

    #[tokio::test]
    async fn complete_sends_model_and_key() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(header("authorization", "Bearer k"))
            .and(body_partial_json(json!({"model": "m1", "stream": false})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"message": {"content": "<think>hmm</think>Hello there"}}]
            })))
            .mount(&server)
            .await;
        let out = endpoint(&server.uri()).complete(&[ChatMessage::user("hi")]).await.unwrap();
        assert_eq!(out, "Hello there");
    }

    #[tokio::test]
    async fn stream_yields_deltas_reasoning_and_tools() {
        let server = MockServer::start().await;
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"plan\"}}]}\n\n",
            "event: hermes.tool.progress\ndata: {\"tool\":\"web_search\",\"preview\":\"rust sse\"}\n\n",
            // Real Hermes also announces completion; that must not add a step.
            "event: hermes.tool.progress\ndata: {\"tool\":\"web_search\",\"status\":\"completed\"}\n\n",
            ": keepalive\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
            "data: [DONE]\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"IGNORED\"}}]}\n\n",
        );
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200).insert_header("content-type", "text/event-stream").set_body_string(body),
            )
            .mount(&server)
            .await;
        let events: Vec<_> =
            endpoint(&server.uri()).stream(vec![ChatMessage::user("x")]).map(|e| e.unwrap()).collect().await;
        assert_eq!(
            events,
            vec![
                LlmEvent::Reasoning("plan".into()),
                LlmEvent::Tool("web_search".into(), "rust sse".into()),
                LlmEvent::Delta("Hel".into()),
                LlmEvent::Delta("lo".into()),
            ]
        );
    }

    #[tokio::test]
    async fn http_errors_surface() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(401).set_body_string("bad key"))
            .mount(&server)
            .await;
        let ep = endpoint(&server.uri());
        assert!(ep.complete(&[ChatMessage::user("x")]).await.unwrap_err().to_string().contains("401"));
        let first = Box::pin(ep.stream(vec![ChatMessage::user("x")])).next().await.unwrap();
        assert!(first.unwrap_err().to_string().contains("bad key"));
    }

    #[test]
    fn think_tags_split_across_chunks() {
        let mut f = ThinkFilter::default();
        let mut evs = Vec::new();
        for chunk in ["A <th", "ink>sec", "ret</thi", "nk> B"] {
            evs.extend(f.push(chunk));
        }
        let visible: String =
            evs.iter().filter_map(|e| if let LlmEvent::Delta(t) = e { Some(t.as_str()) } else { None }).collect();
        let hidden: String =
            evs.iter().filter_map(|e| if let LlmEvent::Reasoning(t) = e { Some(t.as_str()) } else { None }).collect();
        assert_eq!(visible, "A  B");
        assert_eq!(hidden, "secret");
    }

    #[test]
    fn tool_progress_tolerates_field_variants() {
        assert_eq!(
            tool_progress(&json!({"name": "fetch", "args": {"url": "u"}})),
            ("fetch".into(), "{\"url\":\"u\"}".into())
        );
        assert_eq!(tool_progress(&json!({})).0, "tool");
    }

    #[test]
    fn model_list_urls_walk_up_the_path() {
        assert_eq!(
            model_list_urls("https://api.deepinfra.com/v1/openai"),
            vec!["https://api.deepinfra.com/v1/openai/models", "https://api.deepinfra.com/v1/models"]
        );
        assert_eq!(model_list_urls("http://llama:8081/v1/"), vec!["http://llama:8081/v1/models"]);
        assert!(model_list_urls("not a url").is_empty());
    }

    #[tokio::test]
    async fn lists_models_with_key_and_falls_back_one_level_up() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        // Like DeepInfra: chat at /v1/openai, model list at /v1/models.
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(header("authorization", "Bearer k-123"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [
                {"id": "zai-org/GLM-4.6"}, {"id": "Qwen/Qwen3-235B"}, {"id": "Qwen/Qwen3-235B"}, {"id": "meta-llama/Llama-3.3-70B"}
            ]})))
            .mount(&server)
            .await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let ids = list_models(&http, &format!("{}/v1/openai", server.uri()), Some("k-123")).await.unwrap();
        assert_eq!(ids, vec!["meta-llama/Llama-3.3-70B", "Qwen/Qwen3-235B", "zai-org/GLM-4.6"]);
        // Wrong key: a clear error, not a walk up the path.
        Mock::given(method("GET"))
            .and(header("authorization", "Bearer wrong"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let err =
            list_models(&http, &format!("{}/v1/openai", server.uri()), Some("wrong")).await.unwrap_err().to_string();
        assert!(err.contains("/v1/openai/models") && err.contains("API key"), "{err}");
    }
}
