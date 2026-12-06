//! The search/answer pipeline. Given a policy-checked [`Plan`], [`run`]
//! streams [`AnswerEvent`]s to the browser:
//!
//! ```text
//! notices → route → results ─┬─ Results mode: done
//!                            ├─ Quick: sources → answer deltas
//!                            ├─ Deep:  sources → fetch pages → per-source
//!                            │         summaries → synthesis deltas
//!                            └─ Agent: (gateway lease) → Hermes steps +
//!                                      answer deltas → (wipe ephemeral)
//! ```
//!
//! Events go through a bounded channel. If the browser disconnects, sends
//! fail and the pipeline stops early — except the ephemeral-Hermes wipe,
//! which always runs (see [`run`]).

pub mod fetch;
pub mod prompts;

use std::sync::Arc;
use std::time::Duration;

use futures::{Stream, StreamExt};
use serde::Serialize;
use tokio::sync::mpsc;

use crate::config::{Config, ProviderConfig, ProviderKind};
use crate::egress::gateway::Gateway;
use crate::egress::{EgressManager, ProxyTarget, RouteHandle};
use crate::hermes::{self, soul::SoulStore};
use crate::llm::mock::{self, MockTask};
use crate::llm::{ChatEndpoint, ChatMessage, LlmEvent};
use crate::policy::{Mode, Plan};
use crate::search::{self, SearchOutcome, SearchResult};
use crate::store::{SourceRef, Store};

/// Everything the browser receives, as `data:` lines of an SSE stream.
/// Serialised as `{"type": "<snake_case variant>", ...fields}`.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AnswerEvent {
    /// Progress text ("Reading 5 pages…").
    Status {
        message: String,
    },
    /// Policy warnings (e.g. "your question goes to a cloud model directly").
    Notice {
        message: String,
    },
    /// The egress route in use, by name.
    Route {
        name: String,
        incognito: bool,
    },
    /// Merged search results.
    Results {
        outcome: SearchOutcome,
    },
    /// The numbered sources the answer will cite.
    Sources {
        sources: Vec<SourceRef>,
    },
    /// Deep mode: one per-source summary. `fetched=false` means the page
    /// could not be read and the search snippet was used instead.
    SourceSummary {
        index: usize,
        summary: String,
        fetched: bool,
    },
    /// Agent tool activity.
    Step {
        tool: String,
        detail: String,
    },
    /// What is writing the answer, e.g. "Hermes (gumshoe-hermes) using local-llama".
    Backend {
        label: String,
    },
    /// Query fan-out: the extra searches run alongside the question.
    Queries {
        queries: Vec<String>,
    },
    /// Model reasoning text (collapsed in the UI).
    Reasoning {
        text: String,
    },
    /// Answer text.
    Delta {
        text: String,
    },
    Done,
    Error {
        message: String,
    },
}

pub type Tx = mpsc::Sender<AnswerEvent>;

/// Borrowed application services the pipeline needs.
pub struct Deps<'a> {
    pub cfg: &'a Config,
    pub egress: &'a EgressManager,
    pub gateway: Option<&'a Arc<Gateway>>,
    pub soul: &'a SoulStore,
    pub store: Option<&'a Store>,
}

/// The browser went away; stop working.
#[derive(Debug)]
struct ClientGone;
impl std::fmt::Display for ClientGone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("client disconnected")
    }
}
impl std::error::Error for ClientGone {}

pub(crate) async fn send(tx: &Tx, ev: AnswerEvent) -> anyhow::Result<()> {
    tx.send(ev).await.map_err(|_| ClientGone.into())
}

/// Run a plan to completion, streaming events into `tx`.
pub async fn run(deps: Deps<'_>, plan: Plan, tx: Tx) {
    // Incognito agent runs on an ephemeral Hermes hold the gateway lease for
    // the whole run (and the wipe afterwards), so the next incognito run
    // always starts on a fresh instance.
    let ephemeral_inst = plan.instance.clone().filter(|i| i.ephemeral);
    let mut lease = None;

    let result = async {
        for n in &plan.notices {
            send(&tx, AnswerEvent::Notice { message: n.clone() }).await?;
        }
        if plan.record
            && let Some(store) = deps.store
            && let Err(e) = store.record_search(&plan.query, plan.mode)
        {
            tracing::warn!("could not record history: {e}");
        }
        if plan.mode != Mode::Results {
            send(&tx, AnswerEvent::Status { message: "Connecting…".into() }).await?;
        }
        let route = deps.egress.route(deps.cfg, &plan.route_name).await?;
        send(&tx, AnswerEvent::Route { name: route.name.clone(), incognito: plan.incognito }).await?;

        if let (Some(_), Some(gw)) = (&ephemeral_inst, deps.gateway) {
            lease = Some(gw.lease(&route.name, route.target.clone()).await);
        }

        // Research: Local Deep Research does its own searching (through
        // Gumshoe's /searxng endpoint) and writes the whole report.
        if plan.mode == Mode::Research {
            return crate::research::run(&deps, &plan.query, &tx).await;
        }

        let needs_search = match (&plan.mode, &plan.instance) {
            (Mode::Agent, Some(inst)) => inst.seed_results,
            _ => true,
        };
        // Quick/Deep: resolve who answers first; the same backend plans the
        // fan-out searches.
        let backend = match plan.mode {
            Mode::Quick | Mode::Deep => {
                let provider = plan.provider.as_ref().expect("policy sets provider");
                let b = Backend::resolve(&deps, &route, provider, plan.instance.as_ref()).await?;
                send(&tx, AnswerEvent::Backend { label: b.label.clone() }).await?;
                Some(b)
            }
            _ => None,
        };
        let outcome = if needs_search {
            let fan_out = match plan.mode {
                Mode::Deep => deps.cfg.ai.fan_out_deep,
                Mode::Quick => deps.cfg.ai.fan_out_quick,
                _ => false,
            };
            let mut queries = vec![plan.query.clone()];
            if let (true, Some(b)) = (fan_out && deps.cfg.ai.fan_out_queries > 0, &backend) {
                send(&tx, AnswerEvent::Status { message: "Planning searches…".into() }).await?;
                let extra = plan_searches(b, &plan.query, deps.cfg.ai.fan_out_queries).await;
                if !extra.is_empty() {
                    send(&tx, AnswerEvent::Queries { queries: extra.clone() }).await?;
                }
                queries.extend(extra);
            }
            send(&tx, AnswerEvent::Status { message: "Searching…".into() }).await?;
            // Engines on this server need the direct client (see LocalEngines).
            let direct = deps.egress.client_for(&ProxyTarget::Direct).await?;
            let strict = plan.incognito && deps.cfg.incognito.require_tunnel;
            let local = search::LocalEngines::for_route(&route, &direct, strict);
            let o = search::search_many(&deps.cfg.engines, &deps.cfg.search, &route.client, local, &queries).await;
            for message in &o.notices {
                send(&tx, AnswerEvent::Notice { message: message.clone() }).await?;
            }
            send(&tx, AnswerEvent::Results { outcome: o.clone() }).await?;
            o
        } else {
            SearchOutcome::default()
        };

        match (plan.mode, &backend) {
            (Mode::Quick, Some(b)) => quick(&deps, b, &plan.query, &outcome, &tx).await?,
            (Mode::Deep, Some(b)) => deep(&deps, &route, b, &plan.query, &outcome, &tx).await?,
            (Mode::Agent, _) => {
                let inst = plan.instance.as_ref().expect("policy sets instance");
                send(&tx, AnswerEvent::Backend { label: hermes::label(inst) }).await?;
                hermes::run_agent(&deps, inst, &plan.query, &outcome.results, &tx).await?;
            }
            _ => {}
        }
        anyhow::Ok(())
    }
    .await;

    // The wipe runs even if the browser disconnected mid-answer.
    if let Some(inst) = &ephemeral_inst
        && let Some(restart) = &inst.restart
    {
        let _ = tx.send(AnswerEvent::Status { message: "Wiping the incognito agent…".into() }).await;
        let wipe = async {
            hermes::container::restart(&restart.socket, &restart.container).await?;
            let client = deps.egress.client_for(&ProxyTarget::Direct).await?;
            hermes::container::wait_healthy(&client, &inst.base_url, Duration::from_secs(90)).await
        };
        if let Err(e) = wipe.await {
            tracing::error!(instance = %inst.name, "ephemeral Hermes wipe failed: {e}");
            let _ = tx.send(AnswerEvent::Notice { message: format!("Could not wipe the incognito agent: {e}") }).await;
        }
    }
    drop(lease);

    match result {
        Ok(()) => {
            let _ = tx.send(AnswerEvent::Done).await;
        }
        Err(e) if e.is::<ClientGone>() => {}
        Err(e) => {
            let _ = tx.send(AnswerEvent::Error { message: e.to_string() }).await;
        }
    }
}

fn source_refs(results: &[SearchResult]) -> Vec<SourceRef> {
    results
        .iter()
        .enumerate()
        .map(|(i, r)| SourceRef { index: i + 1, title: r.title.clone(), url: r.url.clone() })
        .collect()
}

/// Query fan-out: ask the answering model for extra searches. Any failure
/// just means no extra searches (the question itself is always searched).
async fn plan_searches(backend: &Backend, question: &str, n: usize) -> Vec<String> {
    let messages = vec![
        ChatMessage::system(backend.system(&prompts::fanout_system(n))),
        ChatMessage::user(prompts::fanout_user_prompt(question)),
    ];
    match backend.complete(MockTask::FanOut, messages).await {
        Ok(reply) => prompts::parse_fanout(&reply, question, n),
        Err(e) => {
            // invariant 2: the error, never the question.
            tracing::warn!(error = %e, "query fan-out failed; searching the question only");
            Vec::new()
        }
    }
}

async fn quick(
    deps: &Deps<'_>,
    backend: &Backend,
    query: &str,
    outcome: &SearchOutcome,
    tx: &Tx,
) -> anyhow::Result<()> {
    let top: Vec<SearchResult> = outcome.results.iter().take(deps.cfg.ai.quick_max_sources.max(1)).cloned().collect();
    if top.is_empty() {
        send(tx, AnswerEvent::Notice { message: "No search results to answer from.".into() }).await?;
        return Ok(());
    }
    send(tx, AnswerEvent::Sources { sources: source_refs(&top) }).await?;
    send(tx, AnswerEvent::Status { message: format!("Asking {}…", backend.label) }).await?;
    let messages = vec![
        ChatMessage::system(backend.system(prompts::QUICK_SYSTEM)),
        ChatMessage::user(prompts::quick_user_prompt(query, &top)),
    ];
    backend.stream_to(MockTask::Quick, messages, tx).await
}

async fn deep(
    deps: &Deps<'_>,
    route: &RouteHandle,
    backend: &Backend,
    query: &str,
    outcome: &SearchOutcome,
    tx: &Tx,
) -> anyhow::Result<()> {
    let ai = &deps.cfg.ai;
    let top: Vec<SearchResult> = outcome.results.iter().take(ai.deep_max_sources.max(1)).cloned().collect();
    if top.is_empty() {
        send(tx, AnswerEvent::Notice { message: "No search results to research.".into() }).await?;
        return Ok(());
    }
    send(tx, AnswerEvent::Sources { sources: source_refs(&top) }).await?;
    send(tx, AnswerEvent::Status { message: format!("Reading {} pages…", top.len()) }).await?;

    // Fetch all pages concurrently (network-bound), through the route.
    let pages =
        futures::future::join_all(top.iter().map(|r| fetch::fetch_page(route, &r.url, ai.page_char_limit))).await;

    send(tx, AnswerEvent::Status { message: format!("Summarising with {}…", backend.label) }).await?;
    // Summaries are GPU-bound: limit concurrency (summary_concurrency).
    // Owned items (not `&SearchResult`) keep the future `Send` + `'static`-free
    // of higher-ranked lifetimes, which the spawned handler task requires.
    let jobs = top.iter().cloned().zip(pages).enumerate().map(|(i, (result, page))| async move {
        let (summary, fetched) = match page {
            Ok(page) if page.text.len() > 200 => {
                let messages = vec![
                    ChatMessage::system(backend.system(prompts::SUMMARY_SYSTEM)),
                    ChatMessage::user(prompts::summary_user_prompt(query, &result.title, &result.url, &page.text)),
                ];
                match backend.complete(MockTask::Summary, messages).await {
                    Ok(s) => (s, true),
                    Err(e) => (format!("(summary failed: {e}) {}", result.snippet), false),
                }
            }
            // Too little text (JS-only page, paywall) or fetch error: use the snippet.
            _ => (result.snippet.clone(), false),
        };
        (i, summary, fetched)
    });
    let mut summaries = vec![String::new(); top.len()];
    let mut stream = futures::stream::iter(jobs).buffer_unordered(ai.summary_concurrency.max(1));
    while let Some((i, summary, fetched)) = stream.next().await {
        send(tx, AnswerEvent::SourceSummary { index: i + 1, summary: summary.clone(), fetched }).await?;
        summaries[i] = summary;
    }
    drop(stream);

    send(tx, AnswerEvent::Status { message: "Writing the answer…".into() }).await?;
    let triples: Vec<(String, String, String)> =
        top.iter().zip(summaries).map(|(r, s)| (r.title.clone(), r.url.clone(), s)).collect();
    let messages = vec![
        ChatMessage::system(backend.system(prompts::DEEP_SYSTEM)),
        ChatMessage::user(prompts::deep_user_prompt(query, &triples)),
    ];
    backend.stream_to(MockTask::Deep, messages, tx).await
}

/// Who writes a Quick answer or Deep dive, resolved once per search.
pub(crate) struct Backend {
    /// Shown to the user ("Answered by …").
    pub label: String,
    /// `None` = the built-in mock (demo mode).
    endpoint: Option<ChatEndpoint>,
    /// Answers come from a Hermes agent: tell it to answer from the material
    /// given rather than run its own tools.
    via_hermes: bool,
}

impl Backend {
    /// * `kind = "openai"`: that endpoint. LLM traffic uses the search route
    ///   only if the provider opts in (`use_egress`); local inference must not
    ///   go out through a VPN exit.
    /// * `kind = "hermes"`: the Hermes instance chosen by policy (the throwaway
    ///   one in incognito), which uses its own model.
    /// * `kind = "mock"` or a mock Hermes: canned demo answers.
    async fn resolve(
        deps: &Deps<'_>,
        route: &RouteHandle,
        p: &ProviderConfig,
        inst: Option<&crate::config::HermesConfig>,
    ) -> anyhow::Result<Self> {
        let direct = || deps.egress.client_for(&ProxyTarget::Direct);
        match p.kind {
            ProviderKind::Mock => {
                Ok(Self { label: format!("{} (demo model)", p.name), endpoint: None, via_hermes: false })
            }
            ProviderKind::Openai => {
                let http = if p.use_egress { route.client.clone() } else { direct().await? };
                let endpoint =
                    ChatEndpoint::for_provider(p, http, Duration::from_secs(deps.cfg.ai.request_timeout_secs));
                Ok(Self { label: format!("{} ({})", p.name, p.model), endpoint: Some(endpoint), via_hermes: false })
            }
            ProviderKind::Hermes => {
                let inst = inst.ok_or_else(|| anyhow::anyhow!("no Hermes instance for provider {:?}", p.name))?;
                let label = hermes::label(inst);
                if inst.kind == crate::config::HermesKind::Mock {
                    return Ok(Self { label, endpoint: None, via_hermes: true });
                }
                let endpoint = ChatEndpoint {
                    http: direct().await?,
                    base_url: inst.base_url.clone(),
                    api_key: crate::config::resolve_secret(&inst.api_key, &inst.api_key_env),
                    // Agent turns are slower than raw completions.
                    timeout: Duration::from_secs(deps.cfg.ai.request_timeout_secs.max(deps.cfg.agent.timeout_secs)),
                    extra_body: hermes::extra_body(inst),
                };
                Ok(Self { label, endpoint: Some(endpoint), via_hermes: true })
            }
        }
    }

    fn system(&self, base: &str) -> String {
        if self.via_hermes {
            format!("{base}\n\nEverything you need is in the user's message. Answer directly; do not call any tools.")
        } else {
            base.to_string()
        }
    }

    async fn complete(&self, task: MockTask, messages: Vec<ChatMessage>) -> anyhow::Result<String> {
        match &self.endpoint {
            None => Ok(mock::respond(task, &messages)),
            Some(ep) => ep.complete(&messages).await,
        }
    }

    /// Stream a completion to the browser as Delta/Reasoning/Step events.
    async fn stream_to(&self, task: MockTask, messages: Vec<ChatMessage>, tx: &Tx) -> anyhow::Result<()> {
        let mut stream: std::pin::Pin<Box<dyn Stream<Item = anyhow::Result<LlmEvent>> + Send>> = match &self.endpoint {
            None => Box::pin(mock::stream_text(mock::respond(task, &messages))),
            Some(ep) => Box::pin(ep.stream(messages)),
        };
        while let Some(ev) = stream.next().await {
            // Say who failed and where to look; "connection refused" alone
            // doesn't tell anyone that the Hermes container is down.
            let ev = ev.map_err(|e| {
                anyhow::anyhow!("{} did not answer: {e}. Settings → Status shows what is wrong.", self.label)
            })?;
            match ev {
                LlmEvent::Delta(text) => send(tx, AnswerEvent::Delta { text }).await?,
                LlmEvent::Reasoning(text) => send(tx, AnswerEvent::Reasoning { text }).await?,
                LlmEvent::Tool(tool, detail) => send(tx, AnswerEvent::Step { tool, detail }).await?,
            }
        }
        Ok(())
    }
}
