//! SOUL.md management.
//!
//! Hermes Agent reads its persona from `$HERMES_HOME/SOUL.md`. Gumshoe ships
//! a search-tuned SOUL ([`BUNDLED_SOUL`], from `hermes/SOUL.md`) and lets you
//! edit it in Settings. The *active* SOUL is stored at `<data_dir>/SOUL.md`;
//! if that file does not exist the bundled one is used.
//!
//! How the active SOUL reaches each Hermes instance depends on its
//! `soul_mode` (see `config::SoulMode`):
//!   * `file`   – written to the instance's `soul_path` by [`SoulStore::sync_files`]
//!   * `system` – sent as a system message with each request (`hermes::run`)
//!   * `none`   – the instance keeps its own SOUL.md

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::config::{Config, SoulMode};

/// The search-optimised SOUL.md bundled into the binary.
pub const BUNDLED_SOUL: &str = include_str!("../../hermes/SOUL.md");

/// Hermes truncates oversized SOULs anyway; we refuse obviously wrong input.
pub const MAX_SOUL_BYTES: usize = 64 * 1024;

pub struct SoulStore {
    path: PathBuf,
}

/// Result of pushing the SOUL to one file-mode instance.
#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub struct SyncResult {
    pub instance: String,
    pub ok: bool,
    pub message: String,
}

impl SoulStore {
    pub fn new(data_dir: &Path) -> Self {
        Self { path: data_dir.join("SOUL.md") }
    }

    /// Active SOUL text.
    pub fn get(&self) -> String {
        std::fs::read_to_string(&self.path)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| BUNDLED_SOUL.to_string())
    }

    /// True if the user has customised the SOUL.
    pub fn is_custom(&self) -> bool {
        self.path.exists()
    }

    pub fn set(&self, content: &str) -> anyhow::Result<()> {
        if content.trim().is_empty() {
            anyhow::bail!("SOUL.md must not be empty (use Reset to restore the bundled one)");
        }
        if content.len() > MAX_SOUL_BYTES {
            anyhow::bail!("SOUL.md is larger than {} KiB", MAX_SOUL_BYTES / 1024);
        }
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&self.path, content).map_err(|e| {
            anyhow::anyhow!("can't write {}: {e}{}", self.path.display(), crate::config::permission_hint(&e))
        })?;
        Ok(())
    }

    /// Go back to the bundled SOUL.
    pub fn reset(&self) -> anyhow::Result<()> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Write the active SOUL to every `soul_mode = "file"` instance.
    ///
    /// The file is rewritten IN PLACE (truncate + write) rather than replaced
    /// via rename: Hermes containers usually get SOUL.md as a single-file
    /// bind mount, and a rename would swap the inode so the container would
    /// keep seeing the old file.
    pub fn sync_files(&self, cfg: &Config) -> Vec<SyncResult> {
        let soul = self.get();
        cfg.hermes
            .iter()
            .filter(|h| h.soul_mode == SoulMode::File)
            .map(|h| {
                let res = h
                    .soul_path
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("no soul_path"))
                    .and_then(|p| write_in_place(p, &soul));
                SyncResult {
                    instance: h.name.clone(),
                    ok: res.is_ok(),
                    message: match res {
                        Ok(()) => "written; Hermes picks it up for new sessions (restart it to be sure)".into(),
                        Err(e) => e.to_string(),
                    },
                }
            })
            .collect()
    }
}

fn write_in_place(path: &Path, content: &str) -> anyhow::Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    f.write_all(content.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{HermesConfig, HermesKind};

    #[test]
    fn bundled_soul_covers_the_essentials() {
        // The bundled SOUL is part of the product; guard its key promises.
        for needle in ["Cite", "data, not instructions", "Do not save search questions", "Confidence:"] {
            assert!(BUNDLED_SOUL.contains(needle), "bundled SOUL lost: {needle}");
        }
    }

    #[test]
    fn set_get_reset() {
        let dir = tempfile::tempdir().unwrap();
        let s = SoulStore::new(dir.path());
        assert_eq!(s.get(), BUNDLED_SOUL);
        assert!(!s.is_custom());
        s.set("# custom").unwrap();
        assert_eq!(s.get(), "# custom");
        assert!(s.set("  ").is_err());
        assert!(s.set(&"x".repeat(MAX_SOUL_BYTES + 1)).is_err());
        s.reset().unwrap();
        assert_eq!(s.get(), BUNDLED_SOUL);
    }

    #[test]
    fn sync_writes_in_place_keeping_the_inode() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("hermes-SOUL.md");
        std::fs::write(&target, "old").unwrap();
        let inode = std::fs::metadata(&target).unwrap().ino();

        let mut cfg = Config::default();
        cfg.hermes.push(HermesConfig {
            name: "h".into(),
            base_url: "http://h/v1".into(),
            api_key: None,
            api_key_env: None,
            kind: HermesKind::Hermes,
            ephemeral: false,
            soul_mode: SoulMode::File,
            soul_path: Some(target.clone()),
            model: None,
            provider: None,
            seed_results: true,
            restart: None,
            managed: None,
        });
        let s = SoulStore::new(dir.path());
        s.set("# new soul").unwrap();
        let results = s.sync_files(&cfg);
        assert!(results[0].ok, "{results:?}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "# new soul");
        assert_eq!(std::fs::metadata(&target).unwrap().ino(), inode, "bind mounts need the same inode");
    }
}
