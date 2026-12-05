//! Raw TCP dialling through a [`ProxyTarget`]. Used by the incognito gateway
//! (which forwards arbitrary TCP streams for the ephemeral Hermes) — the
//! reqwest-based paths use reqwest's own proxy support instead.

use std::pin::Pin;

use base64::Engine;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

use super::ProxyTarget;

/// Any bidirectional byte stream we can splice.
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

pub type BoxedIo = Pin<Box<dyn Io>>;

/// Open a TCP stream to `host:port` via `target`.
///
/// For SOCKS5 the hostname (not a locally-resolved IP) is sent to the proxy,
/// so DNS happens at the far end of the tunnel and cannot leak locally.
pub async fn dial(target: &ProxyTarget, host: &str, port: u16) -> anyhow::Result<BoxedIo> {
    match target {
        ProxyTarget::Direct => Ok(Box::pin(TcpStream::connect((host, port)).await?)),
        ProxyTarget::Socks5 { addr, auth } => {
            let stream = match auth {
                Some((user, pass)) => {
                    tokio_socks::tcp::Socks5Stream::connect_with_password(addr.as_str(), (host, port), user, pass)
                        .await?
                }
                None => tokio_socks::tcp::Socks5Stream::connect(addr.as_str(), (host, port)).await?,
            };
            Ok(Box::pin(stream))
        }
        ProxyTarget::Http { url } => {
            let parsed = url::Url::parse(url)?;
            let proxy_host = parsed.host_str().ok_or_else(|| anyhow::anyhow!("proxy URL has no host"))?;
            let proxy_port = parsed.port_or_known_default().unwrap_or(8080);
            let mut stream = TcpStream::connect((proxy_host, proxy_port)).await?;
            let mut req = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n");
            if !parsed.username().is_empty() {
                let creds = format!(
                    "{}:{}",
                    urlencoding::decode(parsed.username())?,
                    urlencoding::decode(parsed.password().unwrap_or(""))?
                );
                let b64 = base64::engine::general_purpose::STANDARD.encode(creds);
                req.push_str(&format!("Proxy-Authorization: Basic {b64}\r\n"));
            }
            req.push_str("\r\n");
            stream.write_all(req.as_bytes()).await?;
            let head = read_head(&mut stream).await?;
            let status_line = head.lines().next().unwrap_or("");
            if status_line.split_whitespace().nth(1) != Some("200") {
                anyhow::bail!("upstream proxy refused CONNECT: {status_line}");
            }
            Ok(Box::pin(stream))
        }
    }
}

/// Read an HTTP response/request head (up to the blank line), byte by byte so
/// nothing after the head is consumed. Capped at 16 KiB.
async fn read_head(stream: &mut TcpStream) -> anyhow::Result<String> {
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        if buf.len() > 16 * 1024 {
            anyhow::bail!("response head too large");
        }
        if stream.read(&mut byte).await? == 0 {
            anyhow::bail!("connection closed during handshake");
        }
        buf.push(byte[0]);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}
