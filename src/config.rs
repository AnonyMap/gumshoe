//! Configuration model for Gumshoe.
//!
//! Everything Gumshoe does is driven by one TOML file (default
//! `/data/gumshoe.toml` in the container). The settings page in the web UI
//! reads and rewrites this same file, so the structs here are the single
//! source of truth for what is configurable.
//!
//! ## Secrets
//! Any field that holds a secret comes in two flavours:
//!   * `<name>`      – the secret inline in the TOML file, and
//!   * `<name>_env`  – the NAME of an environment variable holding the secret.
//!
//! The env-var form is recommended for containers. When the config is sent to
//! the browser (settings page) inline secrets are replaced by
//! [`REDACTED`]; when the browser sends the config back, any field still equal
//! to [`REDACTED`] keeps its previous value (see [`Config::restore_secrets`]).
//! The browser therefore never sees a stored secret.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Placeholder shown to the browser instead of an inline secret.
pub const REDACTED: &str = "__gumshoe_redacted__";

/// Root configuration object. Mirrors `gumshoe.example.toml` section by section.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub server: ServerConfig,
    pub auth: AuthConfig,
    pub history: HistoryConfig,
    pub search: SearchConfig,
    /// Search backends queried for every search. Order does not matter;
    /// results are merged with reciprocal-rank fusion (see `search::merge`).
    pub engines: Vec<EngineConfig>,
    /// OpenAI-compatible LLM endpoints used for "Quick answer" and
    /// "Deep dive" modes (llama.cpp, vLLM, Ollama, OpenRouter, ...).
    pub providers: Vec<ProviderConfig>,
    pub ai: AiConfig,
    /// Hermes Agent instances used for "Agent" mode.
    pub hermes: Vec<HermesConfig>,
    pub agent: AgentConfig,
    pub incognito: IncognitoConfig,
    pub egress: EgressConfig,
    /// Named egress routes: WireGuard configs or plain SOCKS5/HTTP proxies.
    pub tunnels: Vec<TunnelConfig>,
    pub gateway: GatewayConfig,
    pub mcp: McpConfig,
    pub ui: UiConfig,
    /// "Research" mode: long, iterative reports from Local Deep Research.
    pub research: ResearchConfig,
}

/// Local Deep Research (https://github.com/LearningCircuit/local-deep-research)
/// as Gumshoe's "Research" mode. It runs in its own container (compose
/// profile `research`), searches through Gumshoe (`/searxng/<token>`, so your
/// engines and route), and uses the same model endpoint as Hermes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ResearchConfig {
    pub enabled: bool,
    /// LDR's web/API address on the container network.
    pub base_url: String,
    /// Gumshoe's own LDR account (created on first use).
    pub username: String,
    pub password: Option<String>,
    pub password_env: Option<String>,
    /// Secret path segment of the search endpoint LDR uses
    /// (`/searxng/<token>`).
    pub search_token: Option<String>,
    pub search_token_env: Option<String>,
    /// `quick` (a summary in a few minutes) or `detailed` (a full report).
    pub depth: ResearchDepth,
    /// Let LDR open and read pages itself. Better reports, but page visits
    /// come from this server, not through your route. Off = LDR works from
    /// search snippets only, all of which come through Gumshoe.
    pub read_pages: bool,
    /// Give up after this long.
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ResearchDepth {
    #[default]
    Quick,
    Detailed,
}

impl Default for ResearchConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            base_url: "http://gumshoe-research:5000".into(),
            username: "gumshoe".into(),
            password: None,
            password_env: Some("GUMSHOE_RESEARCH_PASSWORD".into()),
            search_token: None,
            search_token_env: Some("GUMSHOE_RESEARCH_SEARCH_TOKEN".into()),
            depth: ResearchDepth::Quick,
            read_pages: true,
            timeout_secs: 30 * 60,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: ServerConfig::default(),
            auth: AuthConfig::default(),
            history: HistoryConfig::default(),
            search: SearchConfig::default(),
            engines: vec![EngineConfig {
                name: "duckduckgo".into(),
                kind: EngineKind::Duckduckgo,
                enabled: true,
                weight: 1.0,
                base_url: None,
                api_key: None,
                api_key_env: None,
                self_routed: false,
            }],
            providers: Vec::new(),
            ai: AiConfig::default(),
            hermes: Vec::new(),
            agent: AgentConfig::default(),
            incognito: IncognitoConfig::default(),
            egress: EgressConfig::default(),
            tunnels: Vec::new(),
            gateway: GatewayConfig::default(),
            mcp: McpConfig::default(),
            ui: UiConfig::default(),
            research: ResearchConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ServerConfig {
    /// Address the web UI / API listens on.
    pub bind: String,
    /// Public URL behind your reverse proxy, e.g. `https://search.example.com`.
    /// Used for the OpenSearch description and to decide whether cookies get
    /// the `Secure` flag (they do when this starts with `https://`).
    pub public_url: Option<String>,
    /// Directory for the SQLite database, uploaded WireGuard configs, the
    /// active SOUL.md and generated wireproxy configs.
    pub data_dir: PathBuf,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self { bind: "0.0.0.0:8080".into(), public_url: None, data_dir: PathBuf::from("/data") }
    }
}

/// How the web UI is protected.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    /// Built-in single-user login with an argon2 password hash.
    Password,
    /// Trust the reverse proxy (Authelia, Authentik, ...). Requests must carry
    /// `proxy_user_header`, which the proxy sets after authenticating.
    Proxy,
    /// No authentication. Only for a trusted LAN or demo mode.
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AuthConfig {
    pub mode: AuthMode,
    /// argon2 PHC string, generate with `gumshoe hash-password`.
    pub password_hash: Option<String>,
    /// Env var holding the argon2 PHC string (preferred in containers).
    pub password_hash_env: Option<String>,
    /// Header the reverse proxy sets in `proxy` mode.
    pub proxy_user_header: String,
    /// How long a login session lasts.
    pub session_ttl_hours: u64,
    /// What the password protects. `settings` (default): anyone who reaches
    /// Gumshoe uses it normally without a password; the password unlocks
    /// Settings (and SOUL.md, tunnels, Hermes) for a while. `everything`:
    /// nothing works before signing in. See `auth::visitor_allowed`.
    pub protect: Protect,
    /// Answer modes usable without the password (`results`, `quick`, `deep`,
    /// `agent`). Deep and Agent take the most GPU time.
    #[serde(alias = "guest_modes")]
    pub visitor_modes: Vec<crate::policy::Mode>,
    /// History and saved answers work without the password. Turn off when
    /// other people use your Gumshoe: their searches then aren't recorded,
    /// and they can't see yours.
    pub visitor_history: bool,
    /// How long Settings stay unlocked after entering the password (they
    /// also lock again when you close the Settings panel).
    pub unlock_minutes: u64,
}

/// See [`AuthConfig::protect`].
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Protect {
    #[default]
    Settings,
    Everything,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            mode: AuthMode::Password,
            password_hash: None,
            password_hash_env: Some("GUMSHOE_PASSWORD_HASH".into()),
            proxy_user_header: "Remote-User".into(),
            session_ttl_hours: 24 * 7,
            protect: Protect::Settings,
            visitor_history: true,
            unlock_minutes: 30,
            visitor_modes: vec![
                crate::policy::Mode::Results,
                crate::policy::Mode::Quick,
                crate::policy::Mode::Deep,
                crate::policy::Mode::Agent,
                crate::policy::Mode::Research,
            ],
        }
    }
}

/// Normal-mode persistence. Incognito never writes here regardless.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct HistoryConfig {
    /// Record searches in normal mode.
    pub enabled: bool,
    /// Oldest entries beyond this are pruned.
    pub max_entries: u32,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self { enabled: true, max_entries: 5000 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SearchConfig {
    /// Per-engine timeout; a slow engine is dropped, not waited on.
    pub timeout_secs: u64,
    /// Maximum merged results returned to the UI.
    pub max_results: usize,
    /// Region hint for engines that support it (DuckDuckGo `kl`, e.g. `us-en`).
    pub region: Option<String>,
    /// Safe-search: 0 off, 1 moderate, 2 strict.
    pub safe_search: u8,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self { timeout_secs: 8, max_results: 20, region: None, safe_search: 1 }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum EngineKind {
    /// Scrapes DuckDuckGo's HTML endpoint (no official web-results API exists).
    Duckduckgo,
    /// A SearXNG instance with `json` enabled in `search.formats`.
    Searxng,
    /// Brave Search API (needs an API key).
    Brave,
    /// Deterministic fake results for demo mode and tests.
    Mock,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EngineConfig {
    /// Unique display name.
    pub name: String,
    pub kind: EngineKind,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Multiplier applied in rank fusion; >1 boosts this engine.
    #[serde(default = "one")]
    pub weight: f64,
    /// Base URL (SearXNG only; optional override for others, used in tests).
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    /// For an engine on this machine or its container network (e.g. the
    /// bundled SearXNG): its own upstream traffic already leaves through your
    /// tunnel (SearXNG `outgoing.proxies`). Without this, Gumshoe warns when
    /// such an engine is used on a tunnel route (it searches from this
    /// server's IP) and skips it in incognito with `require_tunnel`.
    #[serde(default)]
    pub self_routed: bool,
}

/// An OpenAI-compatible chat-completions endpoint.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProviderConfig {
    pub name: String,
    /// Base URL INCLUDING `/v1`, e.g. `http://host.containers.internal:8080/v1`.
    /// Unused for `kind = "hermes"`.
    #[serde(default)]
    pub base_url: String,
    /// Model name at that endpoint. Unused for `kind = "hermes"`.
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    /// True if this endpoint runs on hardware you control. Incognito can be
    /// configured to only use local providers (`incognito.require_local_models`).
    #[serde(default)]
    pub local: bool,
    #[serde(default)]
    pub temperature: Option<f32>,
    /// `mock` produces canned answers for demo mode; `openai` is the real thing.
    #[serde(default)]
    pub kind: ProviderKind,
    /// Route LLM traffic through the search egress route too. Off by default
    /// because local endpoints are not reachable through a VPN exit.
    #[serde(default)]
    pub use_egress: bool,
    /// `kind = "hermes"` only: the `[[hermes]]` instance that answers. In
    /// incognito Gumshoe uses the throwaway (ephemeral) instance instead.
    #[serde(default)]
    pub hermes: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    /// Any OpenAI-compatible endpoint.
    #[default]
    Openai,
    /// Answers come from a Hermes instance (which uses its own model). This is
    /// the default: Gumshoe's AI goes through its personal Hermes.
    Hermes,
    /// Canned answers for demo mode and tests.
    Mock,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AiConfig {
    /// Provider used when the UI does not pick one.
    pub default_provider: Option<String>,
    /// Number of search results (snippets) given to the model in Quick mode.
    pub quick_max_sources: usize,
    /// Number of pages fetched and individually summarised in Deep mode.
    pub deep_max_sources: usize,
    /// Characters of extracted page text sent per source in Deep mode.
    pub page_char_limit: usize,
    /// Parallel per-source summaries in Deep mode (keep low for one local GPU).
    pub summary_concurrency: usize,
    pub request_timeout_secs: u64,
    /// Query fan-out (as in Google's AI Mode): the model first splits the
    /// question into extra searches, all run in parallel and merged. Deep
    /// dive: on by default. Quick answer: off by default (adds a model call).
    pub fan_out_deep: bool,
    pub fan_out_quick: bool,
    /// Extra searches per question (besides the question itself).
    pub fan_out_queries: usize,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            default_provider: None,
            quick_max_sources: 8,
            deep_max_sources: 5,
            page_char_limit: 6000,
            summary_concurrency: 2,
            request_timeout_secs: 180,
            fan_out_deep: true,
            fan_out_quick: false,
            fan_out_queries: 3,
        }
    }
}

/// How Gumshoe delivers SOUL.md to a Hermes instance.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum SoulMode {
    /// Write the active SOUL.md to `soul_path` (a file Hermes reads as
    /// `$HERMES_HOME/SOUL.md`). Only for instances Gumshoe manages.
    File,
    /// Send the SOUL as a `system` message with each request. Works with any
    /// Hermes (Hermes layers it on top of its own SOUL/core prompt).
    #[default]
    System,
    /// Leave the instance's own SOUL.md alone.
    None,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum HermesKind {
    #[default]
    Hermes,
    /// Simulated agent for demo mode and tests.
    Mock,
}

/// One Hermes Agent API server.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HermesConfig {
    pub name: String,
    /// Base URL INCLUDING `/v1`, e.g. `http://hermes:8642/v1`, or for a
    /// multiplexed profile `http://hermes:8642/p/gumshoe/v1`.
    pub base_url: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub kind: HermesKind,
    /// Marks a throwaway instance (tmpfs home, memory disabled, egress via the
    /// Gumshoe gateway). Only these are used for incognito agent searches when
    /// `incognito.agent_policy = "ephemeral_only"`.
    #[serde(default)]
    pub ephemeral: bool,
    #[serde(default)]
    pub soul_mode: SoulMode,
    /// Path (inside the Gumshoe container) of the SOUL.md file the Hermes
    /// instance reads. Required for `soul_mode = "file"`.
    #[serde(default)]
    pub soul_path: Option<PathBuf>,
    /// Optional model override sent with each request. Hermes only honours it
    /// when `provider` is also set or `direct_model_requests` is enabled on
    /// the Hermes side.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    /// Include Gumshoe's own search results in the prompt so the agent has a
    /// head start (and works even if it has no search tools configured).
    #[serde(default = "yes")]
    pub seed_results: bool,
    /// Optional: restart this container after each incognito run to wipe any
    /// in-memory state. Requires mounting a Docker/Podman API socket.
    #[serde(default)]
    pub restart: Option<RestartConfig>,
    /// Set for the Hermes containers Gumshoe ships (deploy/compose.yaml).
    /// Gumshoe then WRITES that instance's Hermes `config.yaml` (model,
    /// tools, MCP connection) into `seed_dir`, which the container copies
    /// into its home on every start. See `hermes::managed`.
    #[serde(default)]
    pub managed: Option<ManagedHermes>,
}

/// Settings for a Hermes instance whose configuration Gumshoe generates.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ManagedHermes {
    /// Directory (inside the Gumshoe container) to write `config.yaml` and
    /// `SOUL.md` into. Mounted read-only into the Hermes container at /seed.
    pub seed_dir: PathBuf,
    /// Which `[[providers]]` entry Hermes uses as its model. `None` = the
    /// default provider (`ai.default_provider`, else the first one).
    #[serde(default)]
    pub provider: Option<String>,
    /// Gumshoe's MCP URL as seen from the Hermes container.
    #[serde(default = "default_mcp_url")]
    pub mcp_url: String,
    /// Model context window in tokens; saves Hermes probing for it.
    #[serde(default)]
    pub context_length: Option<u32>,
}

pub(crate) fn default_mcp_url() -> String {
    "http://gumshoe:8080/mcp".into()
}

/// Defaults for the web UI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct UiConfig {
    /// Mode selected when the page opens: results | quick | deep | agent.
    pub default_mode: crate::policy::Mode,
    /// Write the "gumshoe" wordmark stroke by stroke when the page opens
    /// (purely visual; typing works throughout). Off = drawn at once.
    pub handwriting: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self { default_mode: crate::policy::Mode::Quick, handwriting: true }
    }
}

/// Docker-compatible API socket + container name used to restart (wipe) an
/// ephemeral Hermes container. Podman exposes the same API.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RestartConfig {
    /// e.g. `/run/podman/podman.sock` or `/var/run/docker.sock`.
    pub socket: PathBuf,
    /// Container name, e.g. `gumshoe-hermes-incognito`.
    pub container: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AgentConfig {
    pub default_instance: Option<String>,
    /// Hard cap on one agent run.
    pub timeout_secs: u64,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self { default_instance: None, timeout_secs: 600 }
    }
}

/// Which Hermes instances incognito agent searches may use.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentPolicy {
    /// Only instances marked `ephemeral = true` (recommended).
    EphemeralOnly,
    /// Any instance, with a warning in the UI. The instance may persist
    /// sessions/memory on its own disk — Gumshoe cannot prevent that.
    Any,
    /// Agent mode is unavailable in incognito.
    Disabled,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct IncognitoConfig {
    /// Refuse incognito searches that have no tunnel selected (fail closed).
    pub require_tunnel: bool,
    /// Tunnel preselected when incognito is switched on.
    pub default_tunnel: Option<String>,
    /// With no `default_tunnel`: switching to incognito uses the first
    /// tunnel automatically (your VPN), if there is one. `false` = incognito
    /// searches use the direct route unless you pick a tunnel.
    pub auto_tunnel: bool,
    /// Only providers with `local = true` may be used in incognito.
    pub require_local_models: bool,
    pub agent_policy: AgentPolicy,
}

impl Default for IncognitoConfig {
    fn default() -> Self {
        Self {
            require_tunnel: false,
            default_tunnel: None,
            auto_tunnel: true,
            require_local_models: false,
            agent_policy: AgentPolicy::EphemeralOnly,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct EgressConfig {
    /// Route for normal (non-incognito) searches: `"direct"` or a tunnel name.
    pub default_route: String,
    /// Path to the `wireproxy` binary (bundled in the container image).
    pub wireproxy_bin: PathBuf,
    /// URL that returns the caller's public IP; used by "Test tunnel".
    pub ip_check_url: String,
    /// User-Agent sent to search engines and fetched pages.
    pub user_agent: String,
}

impl Default for EgressConfig {
    fn default() -> Self {
        Self {
            default_route: "direct".into(),
            wireproxy_bin: PathBuf::from("wireproxy"),
            ip_check_url: "https://api.ipify.org?format=json".into(),
            user_agent: "Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TunnelKind {
    /// A wg-quick style `.conf`; run through a userspace `wireproxy` process.
    Wireguard,
    /// An existing SOCKS5 proxy (DNS is resolved by the proxy: `socks5h`).
    Socks5,
    /// An existing HTTP(S) CONNECT proxy.
    Http,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TunnelConfig {
    pub name: String,
    pub kind: TunnelKind,
    /// WireGuard only: path to the .conf, relative to `server.data_dir`
    /// unless absolute. Uploaded configs land in `<data_dir>/tunnels/`.
    #[serde(default)]
    pub config_file: Option<PathBuf>,
    /// SOCKS5/HTTP only: proxy URL, e.g. `socks5://user:pass@10.0.0.2:1080`.
    #[serde(default)]
    pub url: Option<String>,
}

/// The incognito egress gateway: an HTTP CONNECT proxy that the ephemeral
/// Hermes container uses as HTTP(S)_PROXY. While an incognito agent run is
/// active it forwards through that run's tunnel; otherwise it refuses
/// everything (fail closed). See `src/egress/gateway.rs`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct GatewayConfig {
    pub enabled: bool,
    pub bind: String,
    /// Shared secret the ephemeral Hermes puts in its proxy URL
    /// (`http://hermes:<token>@gumshoe:8089`).
    pub token: Option<String>,
    pub token_env: Option<String>,
    /// `host:port` pairs that bypass the tunnel and are always dialled
    /// directly, e.g. your local llama.cpp server. Local inference must not
    /// be sent out through a VPN exit.
    pub direct_hosts: Vec<String>,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: "0.0.0.0:8089".into(),
            token: None,
            token_env: Some("GUMSHOE_GATEWAY_TOKEN".into()),
            direct_hosts: Vec::new(),
        }
    }
}

/// Gumshoe's MCP endpoint (`/mcp`) exposes `web_search` and `fetch_page` to
/// Hermes so the agent searches through Gumshoe's engines and egress.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct McpConfig {
    pub enabled: bool,
    /// Bearer token for normal Hermes instances.
    pub token: Option<String>,
    pub token_env: Option<String>,
    /// Bearer token for the ephemeral (incognito) Hermes. Calls made with it
    /// use the active incognito tunnel and are never recorded.
    pub incognito_token: Option<String>,
    pub incognito_token_env: Option<String>,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            token: None,
            token_env: Some("GUMSHOE_MCP_TOKEN".into()),
            incognito_token: None,
            incognito_token_env: Some("GUMSHOE_MCP_INCOGNITO_TOKEN".into()),
        }
    }
}

fn yes() -> bool {
    true
}
fn one() -> f64 {
    1.0
}

/// Resolve a secret from its inline value or its env-var name.
/// Inline wins; empty strings count as "not set".
pub fn resolve_secret(inline: &Option<String>, env: &Option<String>) -> Option<String> {
    if let Some(v) = inline.as_ref().filter(|v| !v.is_empty() && v.as_str() != REDACTED) {
        return Some(v.clone());
    }
    env.as_ref().filter(|name| !name.is_empty()).and_then(|name| std::env::var(name).ok()).filter(|v| !v.is_empty())
}

impl Config {
    /// Load and validate a config file.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path).map_err(|e| anyhow::anyhow!("reading {}: {e}", path.display()))?;
        let mut cfg: Config = toml::from_str(&text)?;
        if cfg.normalize() {
            cfg.validate()?;
            // Best effort: persist the upgrade so Settings shows it. A read-only
            // config still works (the upgrade is redone on every start).
            match cfg.save(path) {
                Ok(()) => tracing::info!("config upgraded: AI answers now go through Gumshoe's Hermes by default"),
                Err(e) => tracing::warn!("config upgraded in memory but not saved: {e}"),
            }
        }
        cfg.validate()?;
        Ok(cfg)
    }

    /// Atomically write the config (write temp file, then rename) so a crash
    /// mid-write never leaves a truncated config behind.
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        self.validate()?;
        let text = format!(
            "# Written by Gumshoe's settings page. Comments are not preserved;\n\
             # see gumshoe.example.toml for documentation of every field.\n\n{}",
            toml::to_string_pretty(self)?
        );
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path)).map_err(|e| {
            anyhow::anyhow!("can't write {}: {e}{}", path.display(), crate::config::permission_hint(&e))
        })?;
        Ok(())
    }

    /// Structural checks that serde cannot express.
    pub fn validate(&self) -> anyhow::Result<()> {
        fn unique<'a>(what: &str, names: impl Iterator<Item = &'a str>) -> anyhow::Result<()> {
            let mut seen = HashSet::new();
            for n in names {
                if n.trim().is_empty() {
                    anyhow::bail!("{what}: name must not be empty");
                }
                if n == "direct" {
                    anyhow::bail!("{what}: \"direct\" is reserved");
                }
                if !seen.insert(n) {
                    anyhow::bail!("{what}: duplicate name {n:?}");
                }
            }
            Ok(())
        }
        unique("engines", self.engines.iter().map(|e| e.name.as_str()))?;
        unique("providers", self.providers.iter().map(|p| p.name.as_str()))?;
        unique("hermes", self.hermes.iter().map(|h| h.name.as_str()))?;
        unique("tunnels", self.tunnels.iter().map(|t| t.name.as_str()))?;

        for e in &self.engines {
            if e.kind == EngineKind::Searxng && e.base_url.as_deref().unwrap_or("").is_empty() {
                anyhow::bail!("engine {:?}: searxng needs base_url", e.name);
            }
        }
        for t in &self.tunnels {
            // Tunnel names become file names; keep them boring.
            if !t.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                anyhow::bail!("tunnel {:?}: use only letters, digits, - and _", t.name);
            }
            match t.kind {
                TunnelKind::Wireguard if t.config_file.is_none() => {
                    anyhow::bail!("tunnel {:?}: wireguard needs config_file", t.name)
                }
                TunnelKind::Socks5 | TunnelKind::Http if t.url.is_none() => {
                    anyhow::bail!("tunnel {:?}: proxy needs url", t.name)
                }
                _ => {}
            }
        }
        for p in &self.providers {
            match p.kind {
                ProviderKind::Openai if p.base_url.trim().is_empty() || p.model.trim().is_empty() => {
                    anyhow::bail!("provider {:?}: needs base_url and model", p.name)
                }
                ProviderKind::Hermes => {
                    let inst = p.hermes.as_deref().unwrap_or("");
                    if self.hermes_instance(inst).is_none() {
                        anyhow::bail!("provider {:?}: hermes = {inst:?} is not a [[hermes]] name", p.name);
                    }
                }
                _ => {}
            }
        }
        for h in &self.hermes {
            if let Some(p) = h.managed.as_ref().and_then(|m| m.provider.as_ref()) {
                match self.provider(p) {
                    None => anyhow::bail!("hermes {:?}: managed.provider {p:?} is not a [[providers]] name", h.name),
                    Some(pc) if pc.kind == ProviderKind::Hermes => {
                        anyhow::bail!("hermes {:?}: managed.provider must be a model endpoint, not Hermes", h.name)
                    }
                    _ => {}
                }
            }
            if h.soul_mode == SoulMode::File && h.soul_path.is_none() {
                anyhow::bail!("hermes {:?}: soul_mode=file needs soul_path", h.name);
            }
        }
        let route = &self.egress.default_route;
        if route != "direct" && self.tunnel(route).is_none() {
            anyhow::bail!("egress.default_route {route:?} is not a tunnel name");
        }
        Ok(())
    }

    pub fn tunnel(&self, name: &str) -> Option<&TunnelConfig> {
        self.tunnels.iter().find(|t| t.name == name)
    }
    pub fn provider(&self, name: &str) -> Option<&ProviderConfig> {
        self.providers.iter().find(|p| p.name == name)
    }
    pub fn hermes_instance(&self, name: &str) -> Option<&HermesConfig> {
        self.hermes.iter().find(|h| h.name == name)
    }

    /// Does this provider's model run on your own hardware? For a Hermes
    /// provider that is decided by the model the Hermes instance uses.
    pub fn provider_is_local(&self, p: &ProviderConfig) -> bool {
        if p.kind != ProviderKind::Hermes {
            return p.local;
        }
        self.hermes_instance(p.hermes.as_deref().unwrap_or(""))
            .and_then(|h| h.managed.as_ref())
            .and_then(|m| crate::hermes::managed::provider_for(self, m).ok())
            .map_or(p.local, |mp| mp.local)
    }

    /// Hosts the incognito gateway always dials directly: `gateway.direct_hosts`
    /// plus every model endpoint marked local (the throwaway Hermes must reach
    /// whichever local model it is switched to, and never through a VPN exit).
    pub fn gateway_direct_hosts(&self) -> Vec<String> {
        let mut hosts = self.gateway.direct_hosts.clone();
        for p in self.providers.iter().filter(|p| p.kind == ProviderKind::Openai && p.local) {
            if let Ok(u) = url::Url::parse(&p.base_url)
                && let (Some(h), Some(port)) = (u.host_str(), u.port_or_known_default())
            {
                let hp = format!("{h}:{port}");
                if !hosts.contains(&hp) {
                    hosts.push(hp);
                }
            }
        }
        hosts
    }

    /// The route an incognito search uses when none is picked: the chosen
    /// `default_tunnel`, else (with `auto_tunnel`) the first tunnel, else
    /// direct.
    pub fn incognito_route(&self) -> String {
        self.incognito
            .default_tunnel
            .clone()
            .filter(|t| !t.is_empty())
            .or_else(|| self.incognito.auto_tunnel.then(|| self.tunnels.first().map(|t| t.name.clone())).flatten())
            .unwrap_or_else(|| "direct".into())
    }

    /// Bring older configs up to date: if Gumshoe manages a Hermes instance
    /// but no provider answers through Hermes yet, add one called "hermes"
    /// and make it the default (AI answers go through Gumshoe's own Hermes).
    /// Returns true if anything changed.
    pub fn normalize(&mut self) -> bool {
        if self.providers.iter().any(|p| p.kind == ProviderKind::Hermes) {
            return false;
        }
        let Some(inst) = self.hermes.iter().find(|h| h.managed.is_some() && !h.ephemeral).map(|h| h.name.clone())
        else {
            return false;
        };
        // Pin the managed instances' model to the current default before the
        // default becomes Hermes itself.
        let current = self
            .ai
            .default_provider
            .clone()
            .filter(|n| self.provider(n).is_some_and(|p| p.kind == ProviderKind::Openai))
            .or_else(|| self.providers.iter().find(|p| p.kind == ProviderKind::Openai).map(|p| p.name.clone()));
        for h in &mut self.hermes {
            if let Some(m) = h.managed.as_mut()
                && m.provider.is_none()
            {
                m.provider = current.clone();
            }
        }
        let name = if self.provider("hermes").is_some() { "gumshoe-hermes-ai" } else { "hermes" }.to_string();
        self.providers.insert(
            0,
            ProviderConfig {
                name: name.clone(),
                base_url: String::new(),
                model: String::new(),
                api_key: None,
                api_key_env: None,
                local: true,
                temperature: None,
                kind: ProviderKind::Hermes,
                use_egress: false,
                hermes: Some(inst),
            },
        );
        self.ai.default_provider = Some(name);
        true
    }

    /// Absolute path for a data-dir-relative path.
    pub fn data_path(&self, p: &Path) -> PathBuf {
        if p.is_absolute() { p.to_path_buf() } else { self.server.data_dir.join(p) }
    }

    /// Copy of the config safe to send to the browser: every inline secret
    /// replaced by [`REDACTED`].
    pub fn redacted(&self) -> Config {
        let mut c = self.clone();
        let hide = |s: &mut Option<String>| {
            if s.as_ref().is_some_and(|v| !v.is_empty()) {
                *s = Some(REDACTED.into());
            }
        };
        hide(&mut c.auth.password_hash);
        c.engines.iter_mut().for_each(|e| hide(&mut e.api_key));
        c.providers.iter_mut().for_each(|p| hide(&mut p.api_key));
        c.hermes.iter_mut().for_each(|h| hide(&mut h.api_key));
        hide(&mut c.gateway.token);
        hide(&mut c.mcp.token);
        hide(&mut c.mcp.incognito_token);
        hide(&mut c.research.password);
        hide(&mut c.research.search_token);
        // Proxy URLs can embed credentials (`socks5://user:pass@host`).
        for t in &mut c.tunnels {
            if let Some(u) = t.url.as_mut()
                && let Ok(mut parsed) = url::Url::parse(u)
                && parsed.password().is_some()
            {
                let _ = parsed.set_password(Some(REDACTED));
                *u = parsed.to_string();
            }
        }
        c
    }

    /// Undo [`Config::redacted`]: wherever `self` (from the browser) still holds
    /// the placeholder, take the value from `old` (the config on disk).
    pub fn restore_secrets(&mut self, old: &Config) {
        fn keep(new: &mut Option<String>, old: Option<&Option<String>>) {
            if new.as_deref() == Some(REDACTED) {
                *new = old.cloned().flatten();
            }
        }
        keep(&mut self.auth.password_hash, Some(&old.auth.password_hash));
        for e in &mut self.engines {
            keep(&mut e.api_key, old.engines.iter().find(|o| o.name == e.name).map(|o| &o.api_key));
        }
        for p in &mut self.providers {
            keep(&mut p.api_key, old.providers.iter().find(|o| o.name == p.name).map(|o| &o.api_key));
        }
        for h in &mut self.hermes {
            keep(&mut h.api_key, old.hermes.iter().find(|o| o.name == h.name).map(|o| &o.api_key));
        }
        keep(&mut self.gateway.token, Some(&old.gateway.token));
        keep(&mut self.mcp.token, Some(&old.mcp.token));
        keep(&mut self.mcp.incognito_token, Some(&old.mcp.incognito_token));
        keep(&mut self.research.password, Some(&old.research.password));
        keep(&mut self.research.search_token, Some(&old.research.search_token));
        for t in &mut self.tunnels {
            let Some(u) = t.url.as_mut() else { continue };
            if !u.contains(REDACTED) {
                continue;
            }
            // Restore the password from the matching old tunnel, if any.
            let old_url = old.tunnels.iter().find(|o| o.name == t.name).and_then(|o| o.url.clone());
            let restored = old_url
                .and_then(|o| url::Url::parse(&o).ok())
                .and_then(|o| o.password().map(str::to_string))
                .and_then(|pw| {
                    let mut parsed = url::Url::parse(u).ok()?;
                    parsed.set_password(Some(&pw)).ok()?;
                    Some(parsed.to_string())
                });
            *u = restored.unwrap_or_default();
        }
    }

    /// Self-contained demo configuration: mock engine, mock LLM, mock Hermes,
    /// no auth. Used by `gumshoe serve --demo` to showcase the UI without any
    /// network access or GPU.
    pub fn demo(data_dir: PathBuf) -> Self {
        let mut c = Config::default();
        c.server.data_dir = data_dir;
        c.auth.mode = AuthMode::None;
        c.engines = vec![EngineConfig {
            name: "demo-web".into(),
            kind: EngineKind::Mock,
            enabled: true,
            weight: 1.0,
            base_url: None,
            api_key: None,
            api_key_env: None,
            self_routed: false,
        }];
        c.providers = vec![
            ProviderConfig {
                name: "hermes".into(),
                base_url: String::new(),
                model: String::new(),
                api_key: None,
                api_key_env: None,
                local: true,
                temperature: None,
                kind: ProviderKind::Hermes,
                use_egress: false,
                hermes: Some("demo-hermes".into()),
            },
            ProviderConfig {
                name: "demo-llm".into(),
                base_url: "http://localhost/v1".into(),
                model: "demo".into(),
                api_key: None,
                api_key_env: None,
                local: true,
                temperature: None,
                kind: ProviderKind::Mock,
                use_egress: false,
                hermes: None,
            },
        ];
        c.ai.default_provider = Some("hermes".into());
        c.hermes = vec![HermesConfig {
            name: "demo-hermes".into(),
            base_url: "http://localhost/v1".into(),
            api_key: None,
            api_key_env: None,
            kind: HermesKind::Mock,
            ephemeral: true,
            soul_mode: SoulMode::System,
            soul_path: None,
            model: None,
            provider: None,
            seed_results: true,
            restart: None,
            managed: None,
        }];
        c.agent.default_instance = Some("demo-hermes".into());
        // Research mode without Local Deep Research: a simulated run.
        c.research.enabled = true;
        c.research.base_url = "mock://local-deep-research".into();
        c
    }
}

/// Extra advice for "Permission denied" on Gumshoe's data directory, the
/// usual cause of "settings won't save": the directory belongs to the wrong
/// user on the host (see `install.sh`, "Data directory ownership").
pub fn permission_hint(e: &std::io::Error) -> &'static str {
    if e.kind() == std::io::ErrorKind::PermissionDenied {
        ". Gumshoe runs as uid 10001 and must own its data directory. On the host, in the gumshoe folder: \
         `podman unshare chown -R 10001:10001 deploy/data` (rootless Podman) or \
         `sudo chown -R 10001:10001 deploy/data` (Docker or rootful Podman), then restart the gumshoe container"
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_config_parses_and_validates() {
        // The shipped example must always be valid — this guards the docs.
        let text = include_str!("../gumshoe.example.toml");
        let cfg: Config = toml::from_str(text).expect("example parses");
        cfg.validate().expect("example validates");
    }

    #[test]
    fn duplicate_names_are_rejected() {
        let mut c = Config::default();
        c.engines.push(c.engines[0].clone());
        assert!(c.validate().is_err());
    }

    #[test]
    fn direct_is_reserved_for_tunnels() {
        let mut c = Config::default();
        c.tunnels.push(TunnelConfig {
            name: "direct".into(),
            kind: TunnelKind::Socks5,
            config_file: None,
            url: Some("socks5://x:1".into()),
        });
        assert!(c.validate().is_err());
    }

    #[test]
    fn redaction_round_trip_keeps_secrets_server_side() {
        let mut c = Config::default();
        c.providers.push(ProviderConfig {
            name: "p".into(),
            base_url: "http://x/v1".into(),
            model: "m".into(),
            api_key: Some("sk-secret".into()),
            api_key_env: None,
            local: false,
            temperature: None,
            kind: ProviderKind::Openai,
            use_egress: false,
            hermes: None,
        });
        c.tunnels.push(TunnelConfig {
            name: "t".into(),
            kind: TunnelKind::Socks5,
            config_file: None,
            url: Some("socks5://user:hunter2@10.0.0.1:1080".into()),
        });
        let red = c.redacted();
        let shown = serde_json::to_string(&red).unwrap();
        assert!(!shown.contains("sk-secret"), "API key leaked to browser");
        assert!(!shown.contains("hunter2"), "proxy password leaked to browser");

        let mut back = red.clone();
        back.restore_secrets(&c);
        assert_eq!(back, c);
    }

    #[test]
    fn resolve_secret_prefers_inline_then_env() {
        // SAFETY: tests in this module do not read this variable concurrently.
        unsafe { std::env::set_var("GUMSHOE_TEST_SECRET", "from-env") };
        let env = Some("GUMSHOE_TEST_SECRET".to_string());
        assert_eq!(resolve_secret(&Some("inline".into()), &env).as_deref(), Some("inline"));
        assert_eq!(resolve_secret(&None, &env).as_deref(), Some("from-env"));
        assert_eq!(resolve_secret(&Some(REDACTED.into()), &None), None);
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.toml");
        let c = Config::demo(dir.path().to_path_buf());
        c.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), c);
    }

    #[test]
    fn normalize_makes_hermes_the_default_ai() {
        // A config from before Hermes answered Quick/Deep searches.
        let mut cfg: Config = toml::from_str(
            r#"
            [[providers]]
            name = "local-llama"
            base_url = "http://h:8081/v1"
            model = "m"
            local = true
            [ai]
            default_provider = "local-llama"
            [[hermes]]
            name = "gumshoe-hermes"
            base_url = "http://gumshoe-hermes:8642/v1"
            managed = { seed_dir = "hermes-seed" }
            [[hermes]]
            name = "gumshoe-hermes-incognito"
            base_url = "http://gumshoe-hermes-incognito:8642/v1"
            ephemeral = true
            managed = { seed_dir = "hermes-seed-incognito" }
            "#,
        )
        .unwrap();
        assert!(cfg.normalize());
        cfg.validate().unwrap();
        let p = cfg.provider(cfg.ai.default_provider.as_deref().unwrap()).unwrap();
        assert_eq!(
            (p.name.as_str(), p.kind, p.hermes.as_deref()),
            ("hermes", ProviderKind::Hermes, Some("gumshoe-hermes"))
        );
        // Hermes keeps using the model that used to be the default.
        assert!(cfg.hermes.iter().all(|h| h.managed.as_ref().unwrap().provider.as_deref() == Some("local-llama")));
        assert!(cfg.provider_is_local(p));
        // Idempotent.
        assert!(!cfg.normalize());
    }

    #[test]
    fn hermes_providers_are_validated() {
        let mut cfg = Config::demo("/tmp".into());
        cfg.validate().unwrap();
        cfg.providers[0].hermes = Some("nope".into());
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn local_model_endpoints_bypass_the_gateway_route() {
        let mut cfg = Config::demo("/tmp".into());
        cfg.gateway.direct_hosts = vec!["llama:8081".into()];
        cfg.providers.push(ProviderConfig {
            name: "second".into(),
            base_url: "http://host.containers.internal:8082/v1".into(),
            model: "m".into(),
            api_key: None,
            api_key_env: None,
            local: true,
            temperature: None,
            kind: ProviderKind::Openai,
            use_egress: false,
            hermes: None,
        });
        let mut cloud = cfg.providers.last().unwrap().clone();
        cloud.name = "cloud".into();
        cloud.base_url = "https://openrouter.ai/api/v1".into();
        cloud.local = false;
        cfg.providers.push(cloud);
        // Cloud endpoints still go through the incognito route.
        assert_eq!(cfg.gateway_direct_hosts(), vec!["llama:8081", "host.containers.internal:8082"]);
    }

    #[test]
    fn permission_errors_say_how_to_fix_ownership() {
        let e = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert!(permission_hint(&e).contains("chown -R 10001:10001 deploy/data"));
        assert_eq!(permission_hint(&std::io::Error::from(std::io::ErrorKind::NotFound)), "");
    }
}
