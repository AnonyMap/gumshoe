//! Hermes Agent integration ("Agent" mode).
//!
//! Gumshoe talks to Hermes's OpenAI-compatible API server
//! (`POST <base_url>/chat/completions`, `Authorization: Bearer <API_SERVER_KEY>`),
//! streaming the answer and turning `event: hermes.tool.progress` SSE events
//! into visible agent steps.
//!
//! Requests are stateless: Gumshoe sends the full message list and no
//! `X-Hermes-Session-Id`, so every search is a fresh conversation.
//!
//! Traffic to Hermes itself always goes DIRECT (Hermes is on your network);
//! the agent's own outbound traffic is governed separately — for the
//! ephemeral instance, by the incognito gateway (`egress::gateway`).

pub mod container;
pub mod managed;
pub mod soul;

use std::time::Duration;

use futures::StreamExt;
use serde_json::json;

use crate::ai::{AnswerEvent, Deps, Tx, prompts, send};
use crate::config::{HermesConfig, HermesKind, SoulMode, resolve_secret};
use crate::egress::ProxyTarget;
use crate::llm::mock::{self, MockTask};
use crate::llm::{ChatEndpoint, ChatMessage, LlmEvent};
use crate::search::SearchResult;

/// Model id sent when the instance has no override. Hermes ignores bare model
/// names unless configured otherwise; this keeps strict OpenAI parsers happy.
const DEFAULT_MODEL: &str = "hermes-agent";

/// Build the messages for one agent run.
pub fn build_messages(inst: &HermesConfig, soul: &str, query: &str, seed: &[SearchResult]) -> Vec<ChatMessage> {
    let mut messages = Vec::new();
    if inst.soul_mode == SoulMode::System {
        messages.push(ChatMessage::system(soul));
    }
    let seed = inst.seed_results.then_some(&seed[..seed.len().min(8)]);
    messages.push(ChatMessage::user(prompts::agent_user_prompt(query, seed)));
    messages
}

/// Request body extras: which model Hermes should use for this request.
///
/// * an explicit `model` (+ optional `provider`) override on the instance wins;
/// * managed instances get the alias of their selected model endpoint, which
///   the generated config defines under `model_routes` (switches instantly);
/// * otherwise the virtual model `hermes-agent` (= Hermes's own default).
pub fn extra_body(inst: &HermesConfig) -> serde_json::Map<String, serde_json::Value> {
    let mut extra = serde_json::Map::new();
    let model = inst
        .model
        .clone()
        .filter(|m| !m.is_empty())
        .or_else(|| inst.managed.as_ref().and_then(|m| m.provider.clone()))
        .unwrap_or_else(|| DEFAULT_MODEL.into());
    extra.insert("model".into(), json!(model));
    if let Some(p) = inst.provider.as_ref().filter(|p| !p.is_empty()) {
        extra.insert("provider".into(), json!(p));
    }
    extra
}

/// Human-readable name for "who answered", e.g.
/// `Hermes (gumshoe-hermes) using local-llama`.
pub fn label(inst: &HermesConfig) -> String {
    let model =
        inst.model.clone().filter(|m| !m.is_empty()).or_else(|| inst.managed.as_ref().and_then(|m| m.provider.clone()));
    match (inst.kind, model) {
        (HermesKind::Mock, _) => format!("Hermes ({}, demo)", inst.name),
        (_, Some(m)) => format!("Hermes ({}) using {m}", inst.name),
        (_, None) => format!("Hermes ({})", inst.name),
    }
}

/// Run one agent search, streaming steps and answer text to `tx`.
pub async fn run_agent(
    deps: &Deps<'_>,
    inst: &HermesConfig,
    query: &str,
    seed: &[SearchResult],
    tx: &Tx,
) -> anyhow::Result<()> {
    let messages = build_messages(inst, &deps.soul.get(), query, seed);
    send(tx, AnswerEvent::Status { message: format!("Hermes ({}) is researching…", inst.name) }).await?;

    if inst.kind == HermesKind::Mock {
        return run_mock(query, seed, messages, tx).await;
    }

    let endpoint = ChatEndpoint {
        http: deps.egress.client_for(&ProxyTarget::Direct).await?,
        base_url: inst.base_url.clone(),
        api_key: resolve_secret(&inst.api_key, &inst.api_key_env),
        timeout: Duration::from_secs(deps.cfg.agent.timeout_secs.max(30)),
        extra_body: extra_body(inst),
    };
    let mut stream = Box::pin(endpoint.stream(messages));
    while let Some(ev) = stream.next().await {
        match ev.map_err(|e| anyhow::anyhow!("Hermes ({}): {e}", inst.name))? {
            LlmEvent::Delta(text) => send(tx, AnswerEvent::Delta { text }).await?,
            LlmEvent::Reasoning(text) => send(tx, AnswerEvent::Reasoning { text }).await?,
            LlmEvent::Tool(tool, detail) => send(tx, AnswerEvent::Step { tool, detail }).await?,
        }
    }
    Ok(())
}

/// Demo-mode agent: shows the same kind of tool steps a real run would.
async fn run_mock(query: &str, seed: &[SearchResult], messages: Vec<ChatMessage>, tx: &Tx) -> anyhow::Result<()> {
    let pause = || tokio::time::sleep(Duration::from_millis(350));
    send(
        tx,
        AnswerEvent::Reasoning {
            text: format!("I'll search for \"{query}\", open the most relevant pages, then summarise."),
        },
    )
    .await?;
    pause().await;
    send(tx, AnswerEvent::Step { tool: "mcp__gumshoe__web_search".into(), detail: query.to_string() }).await?;
    pause().await;
    for r in seed.iter().take(3) {
        send(tx, AnswerEvent::Step { tool: "mcp__gumshoe__fetch_page".into(), detail: r.url.clone() }).await?;
        pause().await;
    }
    let mut s = Box::pin(mock::stream_text(mock::respond(MockTask::Agent, &messages)));
    while let Some(Ok(LlmEvent::Delta(text))) = s.next().await {
        send(tx, AnswerEvent::Delta { text }).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::egress::EgressManager;
    use crate::hermes::soul::SoulStore;
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn inst(base: &str, soul_mode: SoulMode) -> HermesConfig {
        HermesConfig {
            name: "h".into(),
            base_url: format!("{base}/v1"),
            api_key: Some("hk".into()),
            api_key_env: None,
            kind: HermesKind::Hermes,
            ephemeral: false,
            soul_mode,
            soul_path: None,
            model: Some("nous/hermes-4".into()),
            provider: Some("openrouter".into()),
            seed_results: true,
            restart: None,
            managed: None,
        }
    }

    #[test]
    fn soul_is_a_system_message_only_in_system_mode() {
        let seed = vec![SearchResult {
            title: "T".into(),
            url: "https://t".into(),
            snippet: "s".into(),
            engines: vec![],
            score: 1.0,
        }];
        let m = build_messages(&inst("http://x", SoulMode::System), "SOUL", "q", &seed);
        assert_eq!(m[0], ChatMessage::system("SOUL"));
        assert!(m[1].content.contains("Question: q") && m[1].content.contains("https://t"));
        let m = build_messages(&inst("http://x", SoulMode::File), "SOUL", "q", &seed);
        assert_eq!(m.len(), 1);
    }

    #[tokio::test]
    async fn streams_steps_and_answer_from_hermes() {
        let server = MockServer::start().await;
        let sse = concat!(
            "event: hermes.tool.progress\ndata: {\"tool\":\"mcp__gumshoe__web_search\",\"preview\":\"q\"}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Answer.\"}}]}\n\n",
            "data: [DONE]\n\n"
        );
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(header("authorization", "Bearer hk"))
            .and(body_partial_json(json!({"model": "nous/hermes-4", "provider": "openrouter", "stream": true})))
            .respond_with(ResponseTemplate::new(200).set_body_string(sse))
            .expect(1)
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::demo(dir.path().to_path_buf());
        let egress = EgressManager::new(&cfg);
        let soul = SoulStore::new(dir.path());
        let deps = Deps { cfg: &cfg, egress: &egress, gateway: None, soul: &soul, store: None };
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        run_agent(&deps, &inst(&server.uri(), SoulMode::System), "q", &[], &tx).await.unwrap();
        drop(tx);
        let mut events = Vec::new();
        while let Some(e) = rx.recv().await {
            events.push(e);
        }
        assert!(events.contains(&AnswerEvent::Step { tool: "mcp__gumshoe__web_search".into(), detail: "q".into() }));
        assert!(events.contains(&AnswerEvent::Delta { text: "Answer.".into() }));
    }
}
