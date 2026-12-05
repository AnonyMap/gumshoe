//! Supervises `wireproxy` child processes — one per WireGuard tunnel.
//!
//! wireproxy (https://github.com/pufferffish/wireproxy, ISC licence) is a
//! userspace WireGuard client that exposes a SOCKS5 proxy. Using it means:
//!   * no root, no `NET_ADMIN`, no kernel module, no TUN device;
//!   * several tunnels can be up at once, and each search picks one;
//!   * nothing else on the host (or in the container) is affected.
//!
//! Lifecycle: tunnels start lazily on first use ([`WireproxyManager::ensure`]),
//! stay up for reuse, and are restarted if the process died or the config
//! changed. All children are killed when Gumshoe exits (`kill_on_drop`).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use super::wireguard;

struct Running {
    child: Child,
    addr: SocketAddr,
    /// Fingerprint of the source config, to notice edits/re-uploads.
    fingerprint: u64,
}

pub struct WireproxyManager {
    bin: PathBuf,
    /// Where generated (sanitised) configs are written, mode 0600.
    run_dir: PathBuf,
    running: Mutex<HashMap<String, Running>>,
}

/// How long to wait for a freshly started wireproxy to open its SOCKS port.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);

impl WireproxyManager {
    pub fn new(bin: PathBuf, run_dir: PathBuf) -> Self {
        Self { bin, run_dir, running: Mutex::new(HashMap::new()) }
    }

    /// Make sure tunnel `name` (source config at `wg_conf`) is running and
    /// return the local SOCKS5 address to dial.
    pub async fn ensure(&self, name: &str, wg_conf: &Path) -> anyhow::Result<SocketAddr> {
        let source = tokio::fs::read_to_string(wg_conf)
            .await
            .map_err(|e| anyhow::anyhow!("tunnel {name}: cannot read {}: {e}", wg_conf.display()))?;
        let fingerprint = fingerprint(&source);

        let mut running = self.running.lock().await;
        if let Some(r) = running.get_mut(name) {
            let alive = matches!(r.child.try_wait(), Ok(None));
            if alive && r.fingerprint == fingerprint {
                return Ok(r.addr);
            }
            tracing::info!(tunnel = name, alive, "restarting wireproxy");
            let _ = r.child.kill().await;
            running.remove(name);
        }

        let (clean, _) = wireguard::sanitize(&source).map_err(|e| anyhow::anyhow!("tunnel {name}: {e}"))?;
        tokio::fs::create_dir_all(&self.run_dir).await?;
        let wg_path = self.run_dir.join(format!("{name}.wg.conf"));
        write_private(&wg_path, &clean).await?;

        let port = free_port()?;
        let addr: SocketAddr = ([127, 0, 0, 1], port).into();
        let wp_path = self.run_dir.join(format!("{name}.wireproxy.conf"));
        write_private(&wp_path, &wireproxy_config(&wg_path, addr)).await?;

        let child = self.spawn(name, &wp_path, addr).await?;
        running.insert(name.to_string(), Running { child, addr, fingerprint });
        Ok(addr)
    }

    async fn spawn(&self, name: &str, config: &Path, addr: SocketAddr) -> anyhow::Result<Child> {
        let mut child = Command::new(&self.bin)
            .arg("-c")
            .arg(config)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| anyhow::anyhow!("starting {}: {e} (is wireproxy installed?)", self.bin.display()))?;

        // Forward wireproxy's stderr to our log at debug level, keeping the
        // last lines for a useful error message if it dies during startup.
        let tail = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        if let Some(stderr) = child.stderr.take() {
            let tail = tail.clone();
            let tunnel = name.to_string();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(tunnel = %tunnel, "wireproxy: {line}");
                    let mut t = tail.lock().unwrap();
                    t.push(line);
                    if t.len() > 10 {
                        t.remove(0);
                    }
                }
            });
        }

        let deadline = Instant::now() + STARTUP_TIMEOUT;
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                // Give the stderr reader a moment to collect the last lines.
                tokio::time::sleep(Duration::from_millis(100)).await;
                let tail = tail.lock().unwrap().join(" | ");
                anyhow::bail!("wireproxy for {name} exited ({status}): {tail}");
            }
            if tokio::net::TcpStream::connect(addr).await.is_ok() {
                tracing::info!(tunnel = name, %addr, "wireproxy ready");
                return Ok(child);
            }
            if Instant::now() > deadline {
                let _ = child.kill().await;
                anyhow::bail!("wireproxy for {name} did not open {addr} within {}s", STARTUP_TIMEOUT.as_secs());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Stop one tunnel (e.g. after its config was deleted).
    pub async fn stop(&self, name: &str) {
        if let Some(mut r) = self.running.lock().await.remove(name) {
            let _ = r.child.kill().await;
        }
    }

    /// Stop every tunnel (on shutdown or a settings change).
    pub async fn stop_all(&self) {
        let mut running = self.running.lock().await;
        for (_, mut r) in running.drain() {
            let _ = r.child.kill().await;
        }
    }

    /// Names of tunnels with a live process (for the status UI).
    pub async fn active(&self) -> Vec<String> {
        let mut running = self.running.lock().await;
        let mut names: Vec<String> =
            running.iter_mut().filter_map(|(n, r)| matches!(r.child.try_wait(), Ok(None)).then(|| n.clone())).collect();
        names.sort();
        names
    }
}

/// wireproxy's own config format: include the WireGuard config, then expose
/// a SOCKS5 listener on loopback only (never reachable from other hosts).
pub fn wireproxy_config(wg_conf: &Path, socks: SocketAddr) -> String {
    format!(
        "# Generated by Gumshoe — do not edit; regenerated on every start.\n\
         WGConfig = {}\n\n[Socks5]\nBindAddress = {socks}\n",
        wg_conf.display()
    )
}

/// Ask the OS for a free loopback port. There is a tiny race between closing
/// this listener and wireproxy binding it; startup detects and reports that.
fn free_port() -> anyhow::Result<u16> {
    let l = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(l.local_addr()?.port())
}

/// Write a file readable only by the owner (it contains a private key).
async fn write_private(path: &Path, contents: &str) -> anyhow::Result<()> {
    tokio::fs::write(path, contents).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).await?;
    }
    Ok(())
}

fn fingerprint(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::egress::wireguard::tests::SAMPLE;

    #[test]
    fn generated_config_binds_loopback_and_includes_wg() {
        let cfg = wireproxy_config(Path::new("/data/run/x.wg.conf"), "127.0.0.1:4000".parse().unwrap());
        assert!(cfg.contains("WGConfig = /data/run/x.wg.conf"));
        assert!(cfg.contains("[Socks5]\nBindAddress = 127.0.0.1:4000"));
    }

    /// A stand-in for wireproxy: reads BindAddress from the config it is given
    /// and listens there, like the real thing. Needs python3.
    fn fake_wireproxy(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("fake-wireproxy");
        std::fs::write(&path, body).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    const LISTENING_FAKE: &str = r#"#!/usr/bin/env python3
import socket, sys, time
cfg = open(sys.argv[2]).read()
addr = cfg.split("BindAddress = ")[1].split()[0]
host, port = addr.rsplit(":", 1)
s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind((host, int(port))); s.listen()
while True: time.sleep(1)
"#;

    fn have_python() -> bool {
        std::process::Command::new("python3").arg("--version").output().is_ok()
    }

    #[tokio::test]
    async fn starts_reuses_and_restarts_on_change() {
        if !have_python() {
            eprintln!("skipping: python3 not available");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let bin = fake_wireproxy(dir.path(), LISTENING_FAKE);
        let conf = dir.path().join("t.conf");
        std::fs::write(&conf, SAMPLE).unwrap();
        let mgr = WireproxyManager::new(bin, dir.path().join("run"));

        let a1 = mgr.ensure("t", &conf).await.unwrap();
        let a2 = mgr.ensure("t", &conf).await.unwrap();
        assert_eq!(a1, a2, "running tunnel is reused");
        assert_eq!(mgr.active().await, vec!["t"]);

        // Generated files are private and sanitised.
        let wg = dir.path().join("run/t.wg.conf");
        assert!(!std::fs::read_to_string(&wg).unwrap().contains("PostUp"));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&wg).unwrap().permissions().mode() & 0o777, 0o600);

        // Editing the config restarts the process on a new port.
        std::fs::write(&conf, SAMPLE.replace("10.64.0.1", "10.64.0.53")).unwrap();
        let a3 = mgr.ensure("t", &conf).await.unwrap();
        assert_ne!(a1, a3);

        mgr.stop_all().await;
        assert!(mgr.active().await.is_empty());
    }

    #[tokio::test]
    async fn early_exit_reports_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake_wireproxy(dir.path(), "#!/bin/sh\necho 'handshake config invalid' >&2\nexit 3\n");
        let conf = dir.path().join("t.conf");
        std::fs::write(&conf, SAMPLE).unwrap();
        let mgr = WireproxyManager::new(bin, dir.path().join("run"));
        let err = mgr.ensure("t", &conf).await.unwrap_err().to_string();
        assert!(err.contains("handshake config invalid"), "{err}");
    }

    #[tokio::test]
    async fn missing_binary_is_explained() {
        let dir = tempfile::tempdir().unwrap();
        let conf = dir.path().join("t.conf");
        std::fs::write(&conf, SAMPLE).unwrap();
        let mgr = WireproxyManager::new(dir.path().join("nope"), dir.path().join("run"));
        assert!(mgr.ensure("t", &conf).await.unwrap_err().to_string().contains("is wireproxy installed"));
    }

    /// Validates our generated config with the REAL wireproxy's `--configtest`
    /// when `GUMSHOE_TEST_WIREPROXY=/path/to/wireproxy` is set.
    #[tokio::test]
    async fn real_wireproxy_accepts_generated_config() {
        let Ok(bin) = std::env::var("GUMSHOE_TEST_WIREPROXY") else {
            eprintln!("skipping: GUMSHOE_TEST_WIREPROXY not set");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let (clean, _) = wireguard::sanitize(SAMPLE).unwrap();
        let wg = dir.path().join("x.wg.conf");
        std::fs::write(&wg, clean).unwrap();
        let wp = dir.path().join("x.wireproxy.conf");
        std::fs::write(&wp, wireproxy_config(&wg, "127.0.0.1:41080".parse().unwrap())).unwrap();
        let out = std::process::Command::new(bin).arg("-c").arg(&wp).arg("-n").output().unwrap();
        assert!(out.status.success(), "configtest failed: {}", String::from_utf8_lossy(&out.stderr));
    }
}
