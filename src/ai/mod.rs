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

        let needs_search = match (&plan.mode, &plan.instance) {
            (Mode::Agent, Some(inst)) => inst.seed_results,
            _ => true,
        };
        let outcome = if needs_search {
            send(&tx, AnswerEvent::Status { message: "Searching…".into() }).await?;
            // Engines on this server need the direct client (see LocalEngines).
            let direct = deps.egress.client_for(&ProxyTarget::Direct).await?;
            let strict = plan.incognito && deps.cfg.incognito.require_tunnel;
            let local = search::LocalEngines::for_route(&route, &direct, strict);
            let o = search::search_all(&deps.cfg.engines, &deps.cfg.search, &route.client, local, &plan.query).await;
            for message in &o.notices {
                send(&tx, AnswerEvent::Notice { message: message.clone() }).await?;
            }
            send(&tx, AnswerEvent::Results { outcome: o.clone() }).await?;
            o
        } else {
            SearchOutcome::default()
        };

        match plan.mode {
            Mode::Results => {}
            Mode::Quick => {
                quick(&deps, &route, plan.provider.as_ref().expect("policy sets provider"), &plan.query, &outcome, &tx)
                    .await?
            }
            Mode::Deep => {
                deep(&deps, &route, plan.provider.as_ref().expect("policy sets provider"), &plan.query, &outcome, &tx)
                    .await?
            }
            Mode::Agent => {
                let inst = plan.instance.as_ref().expect("policy sets instance");
                hermes::run_agent(&deps, inst, &plan.query, &outcome.results, &tx).await?;
            }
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

async fn quick(
    deps: &Deps<'_>,
    route: &RouteHandle,
    provider: &ProviderConfig,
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
    send(tx, AnswerEvent::Status { message: format!("Asking {}…", provider.name) }).await?;
    let messages =
        vec![ChatMessage::system(prompts::QUICK_SYSTEM), ChatMessage::user(prompts::quick_user_prompt(query, &top))];
    stream_answer(deps, route, provider, MockTask::Quick, messages, tx).await
}

async fn deep(
    deps: &Deps<'_>,
    route: &RouteHandle,
    provider: &ProviderConfig,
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

    send(tx, AnswerEvent::Status { message: format!("Summarising with {}…", provider.name) }).await?;
    // Summaries are GPU-bound: limit concurrency (summary_concurrency).
    // Owned items (not `&SearchResult`) keep the future `Send` + `'static`-free
    // of higher-ranked lifetimes, which the spawned handler task requires.
    let jobs = top.iter().cloned().zip(pages).enumerate().map(|(i, (result, page))| async move {
        let (summary, fetched) = match page {
            Ok(page) if page.text.len() > 200 => {
                let messages = vec![
                    ChatMessage::system(prompts::SUMMARY_SYSTEM),
                    ChatMessage::user(prompts::summary_user_prompt(query, &result.title, &result.url, &page.text)),
                ];
                match complete(deps, route, provider, MockTask::Summary, messages).await {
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
    let messages =
        vec![ChatMessage::system(prompts::DEEP_SYSTEM), ChatMessage::user(prompts::deep_user_prompt(query, &triples))];
    stream_answer(deps, route, provider, MockTask::Deep, messages, tx).await
}

/// The HTTP client used for LLM calls: the search route if the provider opts
/// in (`use_egress`), otherwise direct (local inference must not go through
/// a VPN exit).
async fn llm_endpoint(deps: &Deps<'_>, route: &RouteHandle, p: &ProviderConfig) -> anyhow::Result<ChatEndpoint> {
    let http = if p.use_egress { route.client.clone() } else { deps.egress.client_for(&ProxyTarget::Direct).await? };
    Ok(ChatEndpoint::for_provider(p, http, Duration::from_secs(deps.cfg.ai.request_timeout_secs)))
}

async fn llm_stream(
    deps: &Deps<'_>,
    route: &RouteHandle,
    p: &ProviderConfig,
    task: MockTask,
    messages: Vec<ChatMessage>,
) -> anyhow::Result<std::pin::Pin<Box<dyn Stream<Item = anyhow::Result<LlmEvent>> + Send>>> {
    Ok(match p.kind {
        ProviderKind::Mock => Box::pin(mock::stream_text(mock::respond(task, &messages))),
        ProviderKind::Openai => Box::pin(llm_endpoint(deps, route, p).await?.stream(messages)),
    })
}

async fn complete(
    deps: &Deps<'_>,
    route: &RouteHandle,
    p: &ProviderConfig,
    task: MockTask,
    messages: Vec<ChatMessage>,
) -> anyhow::Result<String> {
    match p.kind {
        ProviderKind::Mock => Ok(mock::respond(task, &messages)),
        ProviderKind::Openai => llm_endpoint(deps, route, p).await?.complete(&messages).await,
    }
}

/// Stream a completion to the browser as Delta/Reasoning events.
async fn stream_answer(
    deps: &Deps<'_>,
    route: &RouteHandle,
    p: &ProviderConfig,
    task: MockTask,
    messages: Vec<ChatMessage>,
    tx: &Tx,
) -> anyhow::Result<()> {
    let mut stream = llm_stream(deps, route, p, task, messages).await?;
    while let Some(ev) = stream.next().await {
        match ev? {
            LlmEvent::Delta(text) => send(tx, AnswerEvent::Delta { text }).await?,
            LlmEvent::Reasoning(text) => send(tx, AnswerEvent::Reasoning { text }).await?,
            LlmEvent::Tool(tool, detail) => send(tx, AnswerEvent::Step { tool, detail }).await?,
        }
    }
    Ok(())
}
