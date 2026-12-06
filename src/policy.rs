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
//!   R6. Research mode (Local Deep Research) is refused in incognito: LDR
//!       stores its reports.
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
    /// A long, iterative report from Local Deep Research (`[research]`).
    Research,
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
        nonempty(&req.tunnel).unwrap_or_else(|| cfg.incognito_route())
    } else {
        nonempty(&req.tunnel).unwrap_or_else(|| cfg.egress.default_route.clone())
    };
    if route_name != "direct" && cfg.tunnel(&route_name).is_none() {
        return Err(format!("Unknown tunnel \"{route_name}\"."));
    }
    if req.incognito && cfg.incognito.require_tunnel && route_name == "direct" {
        return Err("Incognito requires a tunnel (incognito.require_tunnel). Pick one in the tunnel menu.".into()); // R2
    }

    // ── Research (Local Deep Research) ───────────────────────────────────
    if req.mode == Mode::Research {
        if !cfg.research.enabled {
            return Err(
                "Research isn't set up yet: it needs Local Deep Research. Run ./install.sh --research on the server \
                 (docs/RESEARCH.md)."
                    .into(),
            );
        }
        if req.incognito {
            // R6: LDR keeps every report in its own database; incognito
            // promises nothing is kept.
            return Err(
                "Research isn't available in incognito: Local Deep Research keeps every report it writes.".into()
            );
        }
        if cfg.research.read_pages && route_name != "direct" {
            notices.push(format!(
                "Research searches through {route_name}, but Local Deep Research opens the pages it reads from this \
                 server, not through {route_name}. Turn off \"Research reads pages\" in Settings to keep everything on the route."
            ));
        }
    }

    // ── Provider (Quick / Deep) ──────────────────────────────────────────
    let provider = if matches!(req.mode, Mode::Quick | Mode::Deep) {
        let name = nonempty(&req.provider).or_else(|| nonempty(&cfg.ai.default_provider));
        let p = match name {
            Some(n) => cfg.provider(&n).cloned().ok_or_else(|| format!("Unknown model provider \"{n}\"."))?,
            None => cfg
                .providers
                .first()
                .cloned()
                .ok_or("No model provider configured. Add one in Settings → Advanced → Models.")?,
        };
        if req.incognito && cfg.incognito.require_local_models && !cfg.provider_is_local(&p) {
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

    // ── Hermes instance (Agent, or Quick/Deep answered by Hermes) ────────
    let hermes_provider = provider.as_ref().filter(|p| p.kind == ProviderKind::Hermes);
    let instance = if req.mode == Mode::Agent || hermes_provider.is_some() {
        let preferred = hermes_provider.and_then(|p| p.hermes.clone());
        Some(pick_instance(cfg, req, preferred.as_deref(), &mut notices)?)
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

/// Choose the Hermes instance for a request and apply the incognito agent
/// rules (R4, R5). `preferred` is the instance named by a Hermes provider.
fn pick_instance(
    cfg: &Config,
    req: &AnswerRequest,
    preferred: Option<&str>,
    notices: &mut Vec<String>,
) -> Result<HermesConfig, String> {
    let nonempty = |s: &Option<String>| s.as_ref().filter(|v| !v.is_empty()).cloned();
    if req.incognito && cfg.incognito.agent_policy == AgentPolicy::Disabled {
        return Err(if req.mode == Mode::Agent {
            "Agent mode is disabled in incognito (incognito.agent_policy = \"disabled\").".into()
        } else {
            "Hermes is disabled in incognito (incognito.agent_policy = \"disabled\"); pick a model endpoint as the AI in Settings.".into()
        }); // R4
    }
    let missing = "No Hermes instance configured. Add one in Settings → Advanced → Hermes.";
    let named = |n: &str| cfg.hermes_instance(n).cloned().ok_or_else(|| format!("Unknown Hermes instance \"{n}\"."));
    let inst = match nonempty(&req.instance) {
        Some(n) => named(&n)?,
        // Incognito: the throwaway instance, whatever the normal choice is.
        None if req.incognito => cfg
            .hermes
            .iter()
            .find(|h| h.ephemeral)
            .or_else(|| preferred.and_then(|n| cfg.hermes_instance(n)))
            .or_else(|| default_instance(cfg))
            .cloned()
            .ok_or(missing)?,
        None => match preferred {
            Some(n) => named(n)?,
            None => default_instance(cfg).cloned().ok_or(missing)?,
        },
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
    if req.incognito
        && req.mode == Mode::Agent
        && inst.kind == HermesKind::Hermes
        && !(inst.ephemeral && cfg.gateway.enabled)
    {
        notices.push(
            "The agent's own web traffic is not routed through Gumshoe's gateway, so it does not use your tunnel."
                .into(),
        ); // R5
    }
    Ok(inst)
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
            hermes: None,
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
        c.incognito.auto_tunnel = false; // otherwise the first tunnel is picked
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

    fn hermes_ai_cfg() -> Config {
        let mut c = cfg();
        let mut hp = provider("hermes", false);
        hp.kind = ProviderKind::Hermes;
        hp.hermes = Some("shared".into());
        c.providers.insert(0, hp);
        c.ai.default_provider = Some("hermes".into());
        for h in &mut c.hermes {
            h.managed = Some(crate::config::ManagedHermes {
                seed_dir: format!("seed-{}", h.name).into(),
                provider: Some("local".into()),
                mcp_url: crate::config::default_mcp_url(),
                context_length: None,
            });
        }
        c
    }

    #[test]
    fn hermes_provider_answers_quick_and_deep() {
        let c = hermes_ai_cfg();
        for mode in [Mode::Quick, Mode::Deep] {
            let p = plan(&c, &req(mode, false)).unwrap();
            assert_eq!(p.provider.unwrap().kind, ProviderKind::Hermes);
            assert_eq!(p.instance.unwrap().name, "shared");
            // Incognito: the throwaway instance (which the gateway lease and
            // the wipe in ai::run key on), never the persistent one.
            let p = plan(&c, &req(mode, true)).unwrap();
            assert_eq!(p.instance.unwrap().name, "throwaway");
            assert!(p.notices.is_empty(), "{:?}", p.notices);
        }
        // Results mode needs no AI at all.
        assert!(plan(&c, &req(Mode::Results, false)).unwrap().instance.is_none());
    }

    #[test]
    fn hermes_provider_follows_incognito_rules() {
        let mut c = hermes_ai_cfg();
        // R3 looks at the model Hermes uses: "local" is local.
        c.incognito.require_local_models = true;
        assert!(plan(&c, &req(Mode::Quick, true)).is_ok());
        for h in &mut c.hermes {
            h.managed.as_mut().unwrap().provider = Some("cloud".into());
        }
        assert!(plan(&c, &req(Mode::Quick, true)).is_err());
        // R4: Hermes disabled in incognito.
        let mut c = hermes_ai_cfg();
        c.incognito.agent_policy = AgentPolicy::Disabled;
        assert!(plan(&c, &req(Mode::Quick, true)).unwrap_err().contains("model endpoint"));
        assert!(plan(&c, &req(Mode::Quick, false)).is_ok());
        // R4: no ephemeral instance and ephemeral_only → refuse.
        let mut c = hermes_ai_cfg();
        c.hermes.retain(|h| !h.ephemeral);
        assert!(plan(&c, &req(Mode::Quick, true)).is_err());
    }

    #[test]
    fn incognito_uses_the_vpn_automatically() {
        let mut c = cfg(); // has a tunnel named "vpn"
        assert_eq!(plan(&c, &req(Mode::Results, true)).unwrap().route_name, "vpn", "first tunnel by default");
        assert_eq!(plan(&c, &req(Mode::Results, false)).unwrap().route_name, "direct", "normal mode unaffected");
        c.incognito.auto_tunnel = false;
        assert_eq!(plan(&c, &req(Mode::Results, true)).unwrap().route_name, "direct", "setting turns it off");
        c.incognito.auto_tunnel = true;
        c.tunnels.clear();
        assert_eq!(plan(&c, &req(Mode::Results, true)).unwrap().route_name, "direct", "no tunnel: direct");
    }

    #[test]
    fn r6_research_needs_ldr_and_is_never_incognito() {
        let mut c = cfg();
        assert!(plan(&c, &req(Mode::Research, false)).unwrap_err().contains("--research"));
        c.research.enabled = true;
        assert!(plan(&c, &req(Mode::Research, false)).is_ok());
        assert!(plan(&c, &req(Mode::Research, true)).unwrap_err().contains("incognito"));
        // Reading pages on a tunnel route is said out loud.
        let mut r = req(Mode::Research, false);
        r.tunnel = Some("vpn".into());
        assert!(plan(&c, &r).unwrap().notices.iter().any(|n| n.contains("not through vpn")));
        c.research.read_pages = false;
        assert!(plan(&c, &r).unwrap().notices.is_empty());
    }
}
