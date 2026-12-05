//! Turns a search request into a [`Plan`], enforcing the incognito rules.
//!
//! This is the single place that decides *which* route, model and agent a
//! search may use. Keeping it pure (config + request in, plan out) makes the
//! privacy guarantees easy to audit and unit-test — see the tests at the
//! bottom, one per rule.
//!
//! Incognito rules enforced here:
//!   R1. `record` is false — nothing is written to history.
//!   R2. With `incognito.require_tunnel`, a search without a tunnel is refused.
//!   R3. With `incognito.require_local_models`, only `local = true` providers.
//!   R4. Agent mode obeys `incognito.agent_policy` (ephemeral-only by default).
//!   R5. Anything that still leaves the tunnel (e.g. a cloud LLM called
//!       directly) is surfaced to the user as a notice, never hidden.

use serde::{Deserialize, Serialize};

use crate::config::{AgentPolicy, Config, HermesConfig, HermesKind, ProviderConfig, ProviderKind};

/// What the user wants back.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Classic list of links.
    Results,
    /// Results + a short cited answer from snippets.
    Quick,
    /// Fetch top pages, summarise each, then a detailed synthesis.
    Deep,
    /// Hand the question to a Hermes agent.
    Agent,
}

/// A search request as sent by the browser.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnswerRequest {
    pub query: String,
    pub mode: Mode,
    #[serde(default)]
    pub incognito: bool,
    /// Route name: `"direct"` or a tunnel. `None` = configured default.
    #[serde(default)]
    pub tunnel: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub instance: Option<String>,
}

/// The resolved, policy-checked plan.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub query: String,
    pub mode: Mode,
    pub incognito: bool,
    pub route_name: String,
    pub provider: Option<ProviderConfig>,
    pub instance: Option<HermesConfig>,
    /// Warnings shown to the user before results.
    pub notices: Vec<String>,
    /// Write this search to history?
    pub record: bool,
}

pub const MAX_QUERY_CHARS: usize = 2000;

/// Build a plan or explain (in user-facing words) why the request is refused.
pub fn plan(cfg: &Config, req: &AnswerRequest) -> Result<Plan, String> {
    let query = req.query.trim().to_string();
    if query.is_empty() {
        return Err("Type something to search for.".into());
    }
    if query.chars().count() > MAX_QUERY_CHARS {
        return Err(format!("Query is longer than {MAX_QUERY_CHARS} characters."));
    }
    let mut notices = Vec::new();
    let nonempty = |s: &Option<String>| s.as_ref().filter(|v| !v.is_empty()).cloned();

    // ── Route ────────────────────────────────────────────────────────────
    let route_name = if req.incognito {
        nonempty(&req.tunnel).or_else(|| nonempty(&cfg.incognito.default_tunnel)).unwrap_or_else(|| "direct".into())
    } else {
        nonempty(&req.tunnel).unwrap_or_else(|| cfg.egress.default_route.clone())
    };
    if route_name != "direct" && cfg.tunnel(&route_name).is_none() {
        return Err(format!("Unknown tunnel \"{route_name}\"."));
    }
    if req.incognito && cfg.incognito.require_tunnel && route_name == "direct" {
        return Err("Incognito requires a tunnel (incognito.require_tunnel). Pick one in the tunnel menu.".into()); // R2
    }

    // ── Provider (Quick / Deep) ──────────────────────────────────────────
    let provider = if matches!(req.mode, Mode::Quick | Mode::Deep) {
        let name = nonempty(&req.provider).or_else(|| nonempty(&cfg.ai.default_provider));
        let p = match name {
            Some(n) => cfg.provider(&n).cloned().ok_or_else(|| format!("Unknown model provider \"{n}\"."))?,
            None => {
                cfg.providers.first().cloned().ok_or("No model provider configured. Add one in Settings → Models.")?
            }
        };
        if req.incognito && cfg.incognito.require_local_models && !p.local {
            return Err(format!(
                "Incognito only allows local models (incognito.require_local_models); \"{}\" is not marked local.",
                p.name
            )); // R3
        }
        if req.incognito && !p.local && !p.use_egress && p.kind == ProviderKind::Openai {
            notices.push(format!(
                "Your question is sent to \"{}\" directly, not through the tunnel. Mark it use_egress or use a local model to avoid this.",
                p.name
            )); // R5
        }
        Some(p)
    } else {
        None
    };

    // ── Hermes instance (Agent) ──────────────────────────────────────────
    let instance = if req.mode == Mode::Agent {
        if req.incognito && cfg.incognito.agent_policy == AgentPolicy::Disabled {
            return Err("Agent mode is disabled in incognito (incognito.agent_policy = \"disabled\").".into()); // R4
        }
        let inst = match nonempty(&req.instance) {
            Some(n) => cfg.hermes_instance(&n).cloned().ok_or_else(|| format!("Unknown Hermes instance \"{n}\"."))?,
            None if req.incognito => cfg
                .hermes
                .iter()
                .find(|h| h.ephemeral)
                .or_else(|| default_instance(cfg))
                .cloned()
                .ok_or("No Hermes instance configured. Add one in Settings → Hermes.")?,
            None => {
                default_instance(cfg).cloned().ok_or("No Hermes instance configured. Add one in Settings → Hermes.")?
            }
        };
        if req.incognito && !inst.ephemeral {
            match cfg.incognito.agent_policy {
                AgentPolicy::EphemeralOnly => {
                    return Err(format!(
                        "\"{}\" is not an ephemeral Hermes; incognito agent searches need one (see docs/HERMES.md → Incognito instance).",
                        inst.name
                    )); // R4
                }
                AgentPolicy::Any => notices.push(format!(
                    "\"{}\" is a regular Hermes instance: it may keep this conversation in its own session store or memory.",
                    inst.name
                )), // R5
                AgentPolicy::Disabled => unreachable!("handled above"),
            }
        }
        if req.incognito && inst.kind == HermesKind::Hermes && !(inst.ephemeral && cfg.gateway.enabled) {
            notices.push(
                "The agent's own web traffic is not routed through Gumshoe's gateway, so it does not use your tunnel."
                    .into(),
            ); // R5
        }
        Some(inst)
    } else {
        None
    };

    Ok(Plan {
        query,
        mode: req.mode,
        incognito: req.incognito,
        route_name,
        provider,
        instance,
        notices,
        record: !req.incognito && cfg.history.enabled, // R1
    })
}

fn default_instance(cfg: &Config) -> Option<&HermesConfig> {
    cfg.agent
        .default_instance
        .as_deref()
        .and_then(|n| cfg.hermes_instance(n))
        .or_else(|| cfg.hermes.iter().find(|h| !h.ephemeral))
        .or_else(|| cfg.hermes.first())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{SoulMode, TunnelConfig, TunnelKind};

    fn provider(name: &str, local: bool) -> ProviderConfig {
        ProviderConfig {
            name: name.into(),
            base_url: "http://x/v1".into(),
            model: "m".into(),
            api_key: None,
            api_key_env: None,
            local,
            temperature: None,
            kind: ProviderKind::Openai,
            use_egress: false,
        }
    }

    fn hermes(name: &str, ephemeral: bool) -> HermesConfig {
        HermesConfig {
            name: name.into(),
            base_url: "http://h/v1".into(),
            api_key: None,
            api_key_env: None,
            kind: HermesKind::Hermes,
            ephemeral,
            soul_mode: SoulMode::System,
            soul_path: None,
            model: None,
            provider: None,
            seed_results: true,
            restart: None,
            managed: None,
        }
    }

    #[allow(clippy::field_reassign_with_default)] // reads better as a list of overrides
    fn cfg() -> Config {
        let mut c = Config::default();
        c.providers = vec![provider("cloud", false), provider("local", true)];
        c.ai.default_provider = Some("cloud".into());
        c.hermes = vec![hermes("shared", false), hermes("throwaway", true)];
        c.agent.default_instance = Some("shared".into());
        c.tunnels = vec![TunnelConfig {
            name: "vpn".into(),
            kind: TunnelKind::Socks5,
            config_file: None,
            url: Some("socks5://v:1".into()),
        }];
        c.gateway.enabled = true;
        c
    }

    fn req(mode: Mode, incognito: bool) -> AnswerRequest {
        AnswerRequest { query: "q".into(), mode, incognito, tunnel: None, provider: None, instance: None }
    }

    #[test]
    fn r1_incognito_never_records() {
        assert!(plan(&cfg(), &req(Mode::Results, false)).unwrap().record);
        assert!(!plan(&cfg(), &req(Mode::Results, true)).unwrap().record);
        let mut c = cfg();
        c.history.enabled = false;
        assert!(!plan(&c, &req(Mode::Results, false)).unwrap().record);
    }

    #[test]
    fn r2_require_tunnel_fails_closed() {
        let mut c = cfg();
        c.incognito.require_tunnel = true;
        assert!(plan(&c, &req(Mode::Results, true)).is_err());
        let mut r = req(Mode::Results, true);
        r.tunnel = Some("vpn".into());
        assert_eq!(plan(&c, &r).unwrap().route_name, "vpn");
        c.incognito.default_tunnel = Some("vpn".into());
        assert_eq!(plan(&c, &req(Mode::Results, true)).unwrap().route_name, "vpn");
        // Normal mode is unaffected.
        assert_eq!(plan(&c, &req(Mode::Results, false)).unwrap().route_name, "direct");
    }

    #[test]
    fn unknown_tunnel_is_refused() {
        let mut r = req(Mode::Results, false);
        r.tunnel = Some("nope".into());
        assert!(plan(&cfg(), &r).is_err());
    }

    #[test]
    fn r3_local_models_only() {
        let mut c = cfg();
        c.incognito.require_local_models = true;
        assert!(plan(&c, &req(Mode::Quick, true)).is_err(), "default provider is cloud");
        let mut r = req(Mode::Quick, true);
        r.provider = Some("local".into());
        assert!(plan(&c, &r).is_ok());
        assert!(plan(&c, &req(Mode::Quick, false)).is_ok(), "normal mode unaffected");
    }

    #[test]
    fn r4_agent_policy() {
        let c = cfg();
        // Default ephemeral_only: incognito auto-picks the throwaway instance…
        assert_eq!(plan(&c, &req(Mode::Agent, true)).unwrap().instance.unwrap().name, "throwaway");
        // …and refuses an explicit non-ephemeral one.
        let mut r = req(Mode::Agent, true);
        r.instance = Some("shared".into());
        assert!(plan(&c, &r).is_err());
        // Normal mode uses the default instance.
        assert_eq!(plan(&c, &req(Mode::Agent, false)).unwrap().instance.unwrap().name, "shared");

        let mut any = cfg();
        any.incognito.agent_policy = AgentPolicy::Any;
        let p = plan(&any, &r).unwrap();
        assert!(p.notices.iter().any(|n| n.contains("may keep")), "{:?}", p.notices);

        let mut off = cfg();
        off.incognito.agent_policy = AgentPolicy::Disabled;
        assert!(plan(&off, &req(Mode::Agent, true)).is_err());
    }

    #[test]
    fn r5_cloud_model_leaving_the_tunnel_is_surfaced() {
        let p = plan(&cfg(), &req(Mode::Quick, true)).unwrap();
        assert!(p.notices.iter().any(|n| n.contains("not through the tunnel")));
        assert!(plan(&cfg(), &req(Mode::Quick, false)).unwrap().notices.is_empty());
    }

    #[test]
    fn r5_agent_without_gateway_is_surfaced() {
        let mut c = cfg();
        c.gateway.enabled = false;
        let p = plan(&c, &req(Mode::Agent, true)).unwrap();
        assert!(p.notices.iter().any(|n| n.contains("gateway")));
    }

    #[test]
    fn empty_and_huge_queries_rejected() {
        let mut r = req(Mode::Results, false);
        r.query = "   ".into();
        assert!(plan(&cfg(), &r).is_err());
        r.query = "x".repeat(MAX_QUERY_CHARS + 1);
        assert!(plan(&cfg(), &r).is_err());
    }
}
