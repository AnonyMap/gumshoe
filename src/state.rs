//! Shared application state, built once at startup and shared (via `Arc`)
//! by every request handler.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use crate::auth::Sessions;
use crate::config::{Config, resolve_secret};
use crate::egress::EgressManager;
use crate::egress::gateway::Gateway;
use crate::hermes::soul::{SoulStore, SyncResult};
use crate::store::Store;

pub struct AppState {
    /// Current config. Handlers take a snapshot with [`AppState::config`] so
    /// a request sees one consistent config even if settings change mid-way.
    config: RwLock<Config>,
    /// Where settings are saved. `None` = in-memory only (tests).
    pub config_path: Option<PathBuf>,
    pub egress: EgressManager,
    /// The incognito gateway (if `gateway.enabled` and a token is set).
    /// Its listener is started by `main`. Changing gateway settings needs a
    /// restart.
    pub gateway: Option<Arc<Gateway>>,
    /// History + saved answers. Always present; incognito never writes.
    pub store: Store,
    pub soul: SoulStore,
    pub sessions: Sessions,
    /// Demo mode (mock backends); shown as a banner in the UI.
    pub demo: bool,
}

pub type SharedState = Arc<AppState>;

impl AppState {
    /// Build state from a validated config.
    pub fn build(
        cfg: Config,
        config_path: Option<PathBuf>,
        demo: bool,
        in_memory_store: bool,
    ) -> anyhow::Result<SharedState> {
        cfg.validate()?;
        std::fs::create_dir_all(&cfg.server.data_dir)
            .map_err(|e| anyhow::anyhow!("creating data dir {}: {e}", cfg.server.data_dir.display()))?;
        let store = if in_memory_store {
            Store::open_in_memory(cfg.history.max_entries)?
        } else {
            Store::open(&cfg.server.data_dir.join("gumshoe.db"), cfg.history.max_entries)?
        };
        let gateway = if cfg.gateway.enabled {
            match resolve_secret(&cfg.gateway.token, &cfg.gateway.token_env) {
                Some(token) => Some(Gateway::new(Some(token), cfg.gateway_direct_hosts())),
                None => {
                    // An unauthenticated open proxy is never acceptable.
                    tracing::error!(
                        "gateway.enabled but no token is set (gateway.token / {}): gateway NOT started",
                        cfg.gateway.token_env.as_deref().unwrap_or("token_env")
                    );
                    None
                }
            }
        } else {
            None
        };
        let soul = SoulStore::new(&cfg.server.data_dir);
        let state = Arc::new(Self {
            egress: EgressManager::new(&cfg),
            gateway,
            store,
            soul,
            sessions: Sessions::default(),
            demo,
            config_path,
            config: RwLock::new(cfg),
        });
        // Make sure file-mode Hermes instances have the current SOUL, and
        // Gumshoe-managed Hermes containers have an up-to-date config.yaml.
        let cfg = state.config();
        for r in state.soul.sync_files(&cfg).into_iter().chain(crate::hermes::managed::write_seeds(&cfg)) {
            if !r.ok {
                tracing::warn!(instance = %r.instance, "Hermes sync failed: {}", r.message);
            }
        }
        Ok(state)
    }

    /// Snapshot of the current config.
    pub fn config(&self) -> Config {
        self.config.read().unwrap().clone()
    }

    /// Replace the config (from the settings page): validate, persist, swap,
    /// then drop cached clients/tunnels so new settings take effect.
    pub async fn update_config(&self, mut new: Config) -> anyhow::Result<Vec<SyncResult>> {
        let old = self.config();
        new.restore_secrets(&old);
        // Some settings only make sense at startup; keep them as they were.
        new.server = old.server.clone();
        new.validate()?;
        if let Some(path) = &self.config_path {
            new.save(path)?;
        }
        *self.config.write().unwrap() = new.clone();
        self.egress.reset().await;
        if let Some(gw) = &self.gateway {
            gw.set_direct_hosts(new.gateway_direct_hosts());
        }
        let mut sync = self.soul.sync_files(&new);
        sync.extend(crate::hermes::managed::write_seeds(&new));
        Ok(sync)
    }
}
