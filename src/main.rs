//! `gumshoe` command-line entry point.
//!
//! ```text
//! gumshoe serve [--config /data/gumshoe.toml] [--bind 0.0.0.0:8080]
//! gumshoe serve --demo                 # mock engines/models, no network needed
//! gumshoe hash-password                # read a password on stdin, print argon2 hash
//! gumshoe gen-token                    # print a random secret (MCP / gateway tokens)
//! gumshoe check-config --config FILE   # validate a config file
//! ```

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use gumshoe::config::Config;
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
