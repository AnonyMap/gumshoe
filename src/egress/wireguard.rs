//! Parsing, validation and sanitising of wg-quick style WireGuard configs.
//!
//! Users upload the `.conf` their VPN provider gives them. Those files often
//! contain wg-quick-only directives (`PostUp`, `Table`, ...) that a userspace
//! client like wireproxy cannot honour and may reject. We keep exactly the
//! keys wireproxy understands, drop the rest, and report what was dropped.
//!
//! The private key never leaves the server: [`WgSummary`] is what the UI sees.

use serde::Serialize;

/// Keys wireproxy reads from `[Interface]`.
const INTERFACE_KEYS: &[&str] = &["PrivateKey", "Address", "DNS", "MTU", "ListenPort"];
/// Keys wireproxy reads from `[Peer]`.
const PEER_KEYS: &[&str] = &["PublicKey", "PresharedKey", "Endpoint", "AllowedIPs", "PersistentKeepalive"];

/// Browser-safe description of an uploaded config.
#[derive(Debug, Clone, Serialize, PartialEq, Default)]
pub struct WgSummary {
    pub address: Vec<String>,
    pub dns: Vec<String>,
    pub endpoints: Vec<String>,
    /// Directives removed because wireproxy does not support them.
    pub dropped: Vec<String>,
    /// Human-readable concerns, e.g. missing DNS (lookups could fail/leak).
    pub warnings: Vec<String>,
}

/// Validate and sanitise a config. Returns the cleaned text (safe to hand to
/// wireproxy) plus a summary for the UI.
pub fn sanitize(text: &str) -> anyhow::Result<(String, WgSummary)> {
    #[derive(PartialEq, Clone, Copy)]
    enum Section {
        None,
        Interface,
        Peer,
        Other,
    }
    let mut section = Section::None;
    let mut out = String::new();
    let mut summary = WgSummary::default();
    let mut interfaces = 0;
    let mut has_private_key = false;
    let mut peers = 0;
    let mut peer_has_pubkey = Vec::new();

    for raw_line in text.lines() {
        // Strip comments (`#` starts a comment anywhere on the line).
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let name = &line[1..line.len() - 1];
            section = match name.trim().to_ascii_lowercase().as_str() {
                "interface" => {
                    interfaces += 1;
                    Section::Interface
                }
                "peer" => {
                    peers += 1;
                    peer_has_pubkey.push(false);
                    Section::Peer
                }
                _ => {
                    summary.dropped.push(format!("[{name}] section"));
                    Section::Other
                }
            };
            if section != Section::Other {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&format!("[{}]\n", if section == Section::Interface { "Interface" } else { "Peer" }));
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            anyhow::bail!("malformed line (expected Key = Value): {raw_line:?}");
        };
        let (key, value) = (key.trim(), value.trim());
        let allowed = match section {
            Section::Interface => INTERFACE_KEYS,
            Section::Peer => PEER_KEYS,
            Section::None => anyhow::bail!("{key} appears before any [Interface]/[Peer] section"),
            Section::Other => continue,
        };
        // Match case-insensitively but write the canonical spelling.
        let Some(canonical) = allowed.iter().find(|k| k.eq_ignore_ascii_case(key)) else {
            summary.dropped.push(key.to_string());
            continue;
        };
        if value.is_empty() {
            anyhow::bail!("{canonical} has an empty value");
        }
        let list = || value.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        match *canonical {
            "PrivateKey" => {
                validate_key(value).map_err(|e| anyhow::anyhow!("PrivateKey: {e}"))?;
                has_private_key = true;
            }
            "PublicKey" | "PresharedKey" => {
                validate_key(value).map_err(|e| anyhow::anyhow!("{canonical}: {e}"))?;
                if *canonical == "PublicKey"
                    && let Some(last) = peer_has_pubkey.last_mut()
                {
                    *last = true;
                }
            }
            "Address" => summary.address.extend(list()),
            "DNS" => summary.dns.extend(list()),
            "Endpoint" => summary.endpoints.push(value.to_string()),
            _ => {}
        }
        out.push_str(&format!("{canonical} = {value}\n"));
    }

    if interfaces != 1 {
        anyhow::bail!("expected exactly one [Interface] section, found {interfaces}");
    }
    if !has_private_key {
        anyhow::bail!("[Interface] has no PrivateKey");
    }
    if peers == 0 {
        anyhow::bail!("no [Peer] section");
    }
    if peer_has_pubkey.iter().any(|has| !has) {
        anyhow::bail!("every [Peer] needs a PublicKey");
    }
    if summary.address.is_empty() {
        anyhow::bail!("[Interface] has no Address");
    }
    if summary.endpoints.is_empty() {
        anyhow::bail!("no [Peer] has an Endpoint — nothing to connect to");
    }
    if summary.dns.is_empty() {
        summary.warnings.push(
            "No DNS server set: hostname lookups through this tunnel may fail. Add `DNS = <your VPN's resolver>` to [Interface]."
                .into(),
        );
    }
    Ok((out, summary))
}

/// WireGuard keys are 32 bytes, base64-encoded (44 chars ending in `=`).
fn validate_key(v: &str) -> Result<(), String> {
    use base64::Engine;
    match base64::engine::general_purpose::STANDARD.decode(v) {
        Ok(bytes) if bytes.len() == 32 => Ok(()),
        Ok(bytes) => Err(format!("expected 32 bytes, got {}", bytes.len())),
        Err(_) => Err("not valid base64".into()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A syntactically valid config with throwaway keys (all-zero / all-one).
    pub const SAMPLE: &str = "# from my VPN provider\n\
        [Interface]\n\
        PrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\n\
        Address = 10.64.0.2/32, fc00:bbbb::2/128\n\
        DNS = 10.64.0.1\n\
        PostUp = iptables -A ...  # wg-quick only\n\
        Table = off\n\
        \n\
        [Peer]\n\
        PublicKey = AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=\n\
        AllowedIPs = 0.0.0.0/0, ::/0\n\
        Endpoint = 198.51.100.7:51820\n";

    #[test]
    fn keeps_supported_keys_and_drops_wg_quick_ones() {
        let (clean, summary) = sanitize(SAMPLE).unwrap();
        assert!(!clean.contains("PostUp") && !clean.contains("Table"));
        assert!(clean.contains("Endpoint = 198.51.100.7:51820"));
        assert_eq!(summary.dropped, vec!["PostUp", "Table"]);
        assert_eq!(summary.endpoints, vec!["198.51.100.7:51820"]);
        assert_eq!(summary.address.len(), 2);
        assert!(summary.warnings.is_empty());
        // The sanitised output must itself sanitise to the same thing.
        assert_eq!(sanitize(&clean).unwrap().0, clean);
    }

    #[test]
    fn summary_never_contains_the_private_key() {
        let (_, summary) = sanitize(SAMPLE).unwrap();
        let json = serde_json::to_string(&summary).unwrap();
        assert!(!json.contains("AAAAAAAA"));
    }

    #[test]
    fn rejects_broken_configs() {
        assert!(sanitize("").is_err());
        assert!(sanitize("[Interface]\nPrivateKey = nope\n[Peer]\nPublicKey = x\n").is_err());
        let no_endpoint = SAMPLE.replace("Endpoint = 198.51.100.7:51820\n", "");
        assert!(sanitize(&no_endpoint).unwrap_err().to_string().contains("Endpoint"));
    }

    #[test]
    fn warns_when_dns_missing() {
        let no_dns = SAMPLE.replace("DNS = 10.64.0.1\n", "");
        let (_, summary) = sanitize(&no_dns).unwrap();
        assert_eq!(summary.warnings.len(), 1);
    }
}
