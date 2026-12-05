//! Restart (wipe) an ephemeral Hermes container through the Docker-compatible
//! Engine API on a unix socket. Podman serves the same API
//! (`systemctl --user enable --now podman.socket`).
//!
//! The ephemeral Hermes keeps its HERMES_HOME on tmpfs, so a restart erases
//! every session, memory and log it created. Gumshoe calls this after each
//! incognito agent run when `restart` is configured for the instance.
//!
//! SECURITY: access to this socket is root-equivalent on the host (for
//! rootful Docker) or user-equivalent (rootless Podman). Mount it only if you
//! accept that, ideally via a filtering socket proxy that allows nothing but
//! `POST /containers/<name>/restart`. See docs/HERMES.md.

use std::path::Path;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

/// `POST /containers/{name}/restart?t=2`. Success is HTTP 204.
pub async fn restart(socket: &Path, container: &str) -> anyhow::Result<()> {
    if !container.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
        anyhow::bail!("invalid container name");
    }
    let mut stream = tokio::time::timeout(Duration::from_secs(5), UnixStream::connect(socket))
        .await
        .map_err(|_| anyhow::anyhow!("timed out connecting to {}", socket.display()))?
        .map_err(|e| anyhow::anyhow!("{}: {e}", socket.display()))?;
    let req = format!(
        "POST /containers/{container}/restart?t=2 HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await?;
    let mut resp = Vec::new();
    tokio::time::timeout(Duration::from_secs(60), stream.read_to_end(&mut resp))
        .await
        .map_err(|_| anyhow::anyhow!("container restart timed out"))??;
    let text = String::from_utf8_lossy(&resp);
    let status = text.lines().next().unwrap_or("");
    match status.split_whitespace().nth(1) {
        Some("204") => Ok(()),
        Some(code) => {
            anyhow::bail!("restart failed: HTTP {code} {}", text.split("\r\n\r\n").nth(1).unwrap_or("").trim())
        }
        None => anyhow::bail!("restart failed: no HTTP response"),
    }
}

/// Wait until `GET <origin>/health` answers 200 (Hermes's unauthenticated
/// liveness route), up to `max`.
pub async fn wait_healthy(client: &reqwest::Client, base_url: &str, max: Duration) -> anyhow::Result<()> {
    let mut url = url::Url::parse(base_url)?;
    url.set_path("/health");
    url.set_query(None);
    let deadline = tokio::time::Instant::now() + max;
    loop {
        if let Ok(r) = client.get(url.clone()).timeout(Duration::from_secs(3)).send().await
            && r.status().is_success()
        {
            return Ok(());
        }
        if tokio::time::Instant::now() > deadline {
            anyhow::bail!("Hermes did not become healthy within {}s", max.as_secs());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    async fn fake_engine(
        response: &'static str,
    ) -> (tempfile::TempDir, std::path::PathBuf, tokio::task::JoinHandle<String>) {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("engine.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let handle = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 1024];
            let n = s.read(&mut buf).await.unwrap();
            s.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        (dir, sock, handle)
    }

    #[tokio::test]
    async fn sends_restart_and_accepts_204() {
        let (_dir, sock, handle) = fake_engine("HTTP/1.1 204 No Content\r\n\r\n").await;
        restart(&sock, "gumshoe-hermes-incognito").await.unwrap();
        let req = handle.await.unwrap();
        assert!(req.starts_with("POST /containers/gumshoe-hermes-incognito/restart?t=2 HTTP/1.1"));
    }

    #[tokio::test]
    async fn reports_engine_errors() {
        let (_dir, sock, _h) = fake_engine("HTTP/1.1 404 Not Found\r\n\r\n{\"message\":\"no such container\"}").await;
        let err = restart(&sock, "nope").await.unwrap_err().to_string();
        assert!(err.contains("404") && err.contains("no such container"), "{err}");
    }

    #[tokio::test]
    async fn rejects_path_injection_in_name() {
        assert!(restart(Path::new("/nonexistent"), "../../images/x").await.is_err());
    }
}
