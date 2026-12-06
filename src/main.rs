//! `gumshoe` command-line entry point.
//!
//! ```text
//! gumshoe serve [--config /data/gumshoe.toml] [--bind 0.0.0.0:8080]
//! gumshoe serve --demo                 # mock engines/models, no network needed
//! gumshoe hash-password                # read a password on stdin, print argon2 hash
//! gumshoe gen-token                    # print a random secret (MCP / gateway tokens)
//! gumshoe check-config --config FILE   # validate a config file
//! gumshoe doctor [--quick]             # end-to-end health check of a deployment
//! gumshoe init-config --model-url URL --model NAME [...]   # write/update the config
//! ```

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use gumshoe::config::{Config, ProviderKind};
use gumshoe::state::AppState;
use gumshoe::{auth, egress, web};

#[derive(Parser)]
#[command(name = "gumshoe", version, about = "Self-hosted metasearch with AI answers and Hermes agentic search")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the web server.
    Serve {
        /// Config file. Created from the bundled example if missing.
        #[arg(long, env = "GUMSHOE_CONFIG", default_value = "/data/gumshoe.toml")]
        config: PathBuf,
        /// Override `server.bind`.
        #[arg(long, env = "GUMSHOE_BIND")]
        bind: Option<String>,
        /// Demo mode: mock search engine, mock model and mock Hermes. Ignores
        /// --config; nothing touches the network. Good for a first look.
        #[arg(long)]
        demo: bool,
    },
    /// Hash a password for `auth.password_hash` / GUMSHOE_PASSWORD_HASH.
    HashPassword,
    /// Print a random 256-bit token (for MCP and gateway secrets).
    GenToken,
    /// Validate a config file and print a short summary.
    CheckConfig {
        #[arg(long, env = "GUMSHOE_CONFIG", default_value = "/data/gumshoe.toml")]
        config: PathBuf,
    },
    /// Write the config file (from the bundled example) or update an existing
    /// one with the given model/URL settings. Used by install.sh.
    InitConfig {
        #[arg(long, env = "GUMSHOE_CONFIG", default_value = "/data/gumshoe.toml")]
        config: PathBuf,
        /// OpenAI-compatible base URL INCLUDING /v1, as seen from containers,
        /// e.g. http://host.containers.internal:8081/v1
        #[arg(long)]
        model_url: Option<String>,
        /// Model name to request from that endpoint.
        #[arg(long)]
        model: Option<String>,
        /// Name of the env var holding the endpoint's API key (cloud providers).
        #[arg(long)]
        model_api_key_env: Option<String>,
        /// The endpoint runs on your own hardware (allowed in local-only incognito).
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        model_local: bool,
        /// Model context window in tokens (passed to Hermes).
        #[arg(long)]
        context_length: Option<u32>,
        /// Public URL behind your reverse proxy, e.g. https://search.example.com
        #[arg(long)]
        public_url: Option<String>,
        /// Mode the search page opens in: results, quick, deep or agent.
        #[arg(long)]
        default_mode: Option<String>,
        /// Login: password (hash from GUMSHOE_PASSWORD_HASH), proxy or none.
        #[arg(long)]
        auth: Option<String>,
        /// What the password protects: settings (default; searching needs no
        /// password) or everything.
        #[arg(long)]
        protect: Option<String>,
        /// Turn on Research mode (Local Deep Research, compose profile `research`).
        #[arg(long)]
        research: Option<bool>,
    },
    /// Check a deployment end to end: engines, model, Hermes and its MCP
    /// connection. Run inside the container: `podman exec gumshoe gumshoe doctor`.
    Doctor {
        #[arg(long, env = "GUMSHOE_CONFIG", default_value = "/data/gumshoe.toml")]
        config: PathBuf,
        /// Skip the model and agent round trips (fast, no tokens used).
        #[arg(long)]
        quick: bool,
    },
}

const EXAMPLE_CONFIG: &str = include_str!("../gumshoe.example.toml");

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("gumshoe=info,warn")))
        .init();

    match Cli::parse().command {
        Command::Serve { config, bind, demo } => serve(config, bind, demo).await,
        Command::HashPassword => {
            if std::io::stdin().is_terminal() {
                eprint!("Password (input is visible): ");
                std::io::stderr().flush()?;
            }
            let mut line = String::new();
            std::io::stdin().lock().read_line(&mut line)?;
            let pw = line.trim_end_matches(['\r', '\n']);
            if pw.len() < 8 {
                anyhow::bail!("use at least 8 characters");
            }
            println!("{}", auth::hash_password(pw)?);
            Ok(())
        }
        Command::GenToken => {
            println!("{}", auth::random_token());
            Ok(())
        }
        Command::InitConfig {
            config,
            model_url,
            model,
            model_api_key_env,
            model_local,
            context_length,
            public_url,
            default_mode,
            auth,
            protect,
            research,
        } => {
            let mut cfg =
                if config.exists() { Config::load(&config)? } else { toml::from_str::<Config>(EXAMPLE_CONFIG)? };
            init_config(
                &mut cfg,
                model_url,
                model,
                model_api_key_env,
                model_local,
                context_length,
                public_url,
                default_mode,
            )?;
            if let Some(a) = auth {
                cfg.auth.mode = serde_json::from_value(serde_json::Value::String(a.clone()))
                    .map_err(|_| anyhow::anyhow!("--auth must be password, proxy or none (got {a})"))?;
            }
            if let Some(r) = research {
                cfg.research.enabled = r;
            }
            if let Some(p) = protect {
                cfg.auth.protect = serde_json::from_value(serde_json::Value::String(p.clone()))
                    .map_err(|_| anyhow::anyhow!("--protect must be settings or everything (got {p})"))?;
            }
            cfg.validate()?;
            if let Some(parent) = config.parent() {
                std::fs::create_dir_all(parent)?;
            }
            cfg.save(&config)?;
            println!("wrote {}", config.display());
            // Write the bundled Hermes containers' config now, so their seed
            // directories exist (owned by us) before compose starts them.
            // Otherwise Docker would create the bind-mount sources as root
            // (and Podman would refuse to start the containers).
            for r in gumshoe::hermes::managed::write_seeds(&cfg) {
                if r.ok {
                    println!("wrote Hermes config for {}", r.instance);
                } else {
                    eprintln!("warning: {}: {}", r.instance, r.message);
                }
            }
            Ok(())
        }
        Command::Doctor { config, quick } => {
            let cfg = Config::load(&config)?;
            // In-memory store: the doctor never touches history.
            let state = AppState::build(cfg, None, false, true)?;
            let ok = gumshoe::doctor::print(&gumshoe::doctor::run(&state, !quick).await);
            std::process::exit(if ok { 0 } else { 1 });
        }
        Command::CheckConfig { config } => {
            let cfg = Config::load(&config)?;
            println!(
                "OK: {} engines ({} enabled), {} providers, {} Hermes instances, {} tunnels, auth={:?}",
                cfg.engines.len(),
                cfg.engines.iter().filter(|e| e.enabled).count(),
                cfg.providers.len(),
                cfg.hermes.len(),
                cfg.tunnels.len(),
                cfg.auth.mode
            );
            Ok(())
        }
    }
}

/// Apply `init-config` flags to a config: the first provider becomes the
/// given model, the managed Hermes instances use it, and its host is allowed
/// through the incognito gateway directly (local inference never goes out
/// through a VPN).
#[allow(clippy::too_many_arguments)]
fn init_config(
    cfg: &mut Config,
    model_url: Option<String>,
    model: Option<String>,
    model_api_key_env: Option<String>,
    model_local: bool,
    context_length: Option<u32>,
    public_url: Option<String>,
    default_mode: Option<String>,
) -> anyhow::Result<()> {
    if model_url.is_some() || model.is_some() {
        // The model endpoint to update is the first OpenAI-compatible one
        // (the "hermes" provider above it has no URL of its own).
        let p = cfg.providers.iter_mut().find(|p| p.kind == ProviderKind::Openai).ok_or_else(|| {
            anyhow::anyhow!("config has no model endpoint ([[providers]] with kind openai) to update")
        })?;
        if let Some(u) = model_url {
            let parsed = url::Url::parse(&u).map_err(|e| anyhow::anyhow!("--model-url: {e}"))?;
            p.base_url = u.trim_end_matches('/').to_string();
            if model_local && let (Some(host), Some(port)) = (parsed.host_str(), parsed.port_or_known_default()) {
                let hp = format!("{host}:{port}");
                cfg.gateway.direct_hosts = vec![hp];
            }
        }
        if let Some(m) = model {
            p.model = m;
        }
        if let Some(env) = model_api_key_env {
            p.api_key_env = Some(env);
            p.api_key = None;
        }
        p.local = model_local;
        let name = p.name.clone();
        // Hermes stays the AI if there is one; it uses this endpoint.
        cfg.normalize();
        if !cfg
            .ai
            .default_provider
            .as_deref()
            .and_then(|n| cfg.provider(n))
            .is_some_and(|d| d.kind == ProviderKind::Hermes)
        {
            cfg.ai.default_provider = Some(name.clone());
        }
        for h in &mut cfg.hermes {
            if let Some(m) = h.managed.as_mut() {
                m.provider = Some(name.clone());
                if context_length.is_some() {
                    m.context_length = context_length;
                }
            }
        }
    }
    if let Some(u) = public_url {
        cfg.server.public_url = Some(u);
    }
    if let Some(m) = default_mode {
        cfg.ui.default_mode = serde_json::from_value(serde_json::Value::String(m.clone()))
            .map_err(|_| anyhow::anyhow!("--default-mode must be results, quick, deep or agent (got {m})"))?;
    }
    cfg.validate()
}

async fn serve(config_path: PathBuf, bind: Option<String>, demo: bool) -> anyhow::Result<()> {
    let (cfg, path, in_memory) = if demo {
        // A throwaway data dir; demo mode never persists anything.
        let dir = std::env::temp_dir().join(format!("gumshoe-demo-{}", std::process::id()));
        tracing::info!("demo mode: mock backends, data in {}", dir.display());
        (Config::demo(dir), None, true)
    } else {
        if !config_path.exists() {
            if let Some(parent) = config_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&config_path, EXAMPLE_CONFIG)?;
            tracing::warn!("no config found; wrote the example to {} — edit it, then restart", config_path.display());
        }
        (Config::load(&config_path)?, Some(config_path), false)
    };
    let bind = bind.unwrap_or_else(|| cfg.server.bind.clone());
    let gateway_bind = cfg.gateway.bind.clone();
    // Say it at startup, not only when a settings save fails later.
    if !demo {
        let c = gumshoe::doctor::check_data_dir(&cfg);
        if c.status == gumshoe::doctor::Status::Fail {
            tracing::error!("{}: settings, SOUL.md and history can't be saved", c.detail);
        }
    }

    let state = AppState::build(cfg, path, demo, in_memory)?;

    if let Some(gw) = state.gateway.clone() {
        let listener = tokio::net::TcpListener::bind(&gateway_bind)
            .await
            .map_err(|e| anyhow::anyhow!("gateway bind {gateway_bind}: {e}"))?;
        tracing::info!("incognito gateway listening on {gateway_bind} (closed until an incognito agent run)");
        tokio::spawn(egress::gateway::serve(listener, gw));
    }

    let app = web::router(state.clone());
    let listener = tokio::net::TcpListener::bind(&bind).await.map_err(|e| anyhow::anyhow!("bind {bind}: {e}"))?;
    tracing::info!("Gumshoe {} listening on http://{bind}", env!("CARGO_PKG_VERSION"));
    axum::serve(listener, app).with_graceful_shutdown(shutdown_signal()).await?;
    state.egress.reset().await; // stop wireproxy children
    Ok(())
}

/// Resolve on Ctrl-C or SIGTERM (what `podman stop` / `docker stop` send).
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
    tracing::info!("shutting down");
}
