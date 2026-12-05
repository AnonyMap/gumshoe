#!/usr/bin/env bash
# Prepare the deploy/ directory for `podman compose` / `docker compose`.
# Safe to re-run: it never overwrites files that already exist.
#
#   ./setup.sh
#
# Creates:
#   .env                         random tokens for MCP, gateway and Hermes keys
#   data/gumshoe.toml            from ../gumshoe.example.toml
#   hermes-soul/SOUL.md          bundled search SOUL for the Hermes container
#   hermes-soul-incognito/SOUL.md
#   hermes-data/                 persistent home of the regular Hermes
#   searxng/settings.yml         SearXNG config with JSON output enabled
#   hermes.env, hermes-incognito.env   per-container env files for Quadlet
set -euo pipefail
cd "$(dirname "$0")"
ROOT=..

token() { openssl rand -hex 32; }

mkdir -p data hermes-soul hermes-soul-incognito hermes-data searxng

if [[ ! -f .env ]]; then
  cat > .env <<EOF
# Secrets for the Gumshoe stack. Keep this file private (chmod 600).
# Login password hash, from:  podman run --rm -i localhost/gumshoe:latest hash-password
GUMSHOE_PASSWORD_HASH=

# Hermes (Agent) connects to Gumshoe's MCP endpoint with these.
GUMSHOE_MCP_TOKEN=$(token)
GUMSHOE_MCP_INCOGNITO_TOKEN=$(token)
# The incognito Hermes authenticates to the egress gateway with this.
GUMSHOE_GATEWAY_TOKEN=$(token)

# API_SERVER_KEY of the two Hermes containers (Gumshoe uses them to call Hermes).
HERMES_API_KEY=$(token)
HERMES_INCOGNITO_API_KEY=$(token)

SEARXNG_SECRET=$(token)

# Optional engine / provider keys:
# BRAVE_API_KEY=
# OPENROUTER_API_KEY=
EOF
  chmod 600 .env
  echo "created .env (set GUMSHOE_PASSWORD_HASH before first login)"
fi

# Per-container env files for Quadlet (which cannot interpolate ${VARS}).
# Regenerated from .env every run so they never drift.
# shellcheck disable=SC1091
set -a; source .env; set +a
umask 077
printf 'API_SERVER_KEY=%s\n' "$HERMES_API_KEY" > hermes.env
proxy="http://hermes:${GUMSHOE_GATEWAY_TOKEN}@gumshoe:8089"
printf 'API_SERVER_KEY=%s\nHTTP_PROXY=%s\nHTTPS_PROXY=%s\nhttp_proxy=%s\nhttps_proxy=%s\n' \
  "$HERMES_INCOGNITO_API_KEY" "$proxy" "$proxy" "$proxy" "$proxy" > hermes-incognito.env
umask 022

[[ -f data/gumshoe.toml ]] || { cp "$ROOT/gumshoe.example.toml" data/gumshoe.toml; echo "created data/gumshoe.toml"; }
[[ -f hermes-soul/SOUL.md ]] || cp "$ROOT/hermes/SOUL.md" hermes-soul/SOUL.md
[[ -f hermes-soul-incognito/SOUL.md ]] || cp "$ROOT/hermes/SOUL.md" hermes-soul-incognito/SOUL.md
[[ -f searxng/settings.yml ]] || cp searxng.settings.yml searxng/settings.yml

# The gumshoe image runs as uid 10001. Give it the data and SOUL directories.
if command -v podman >/dev/null 2>&1; then
  # Rootless Podman: chown inside the user namespace (no sudo needed).
  podman unshare chown -R 10001:10001 data hermes-soul hermes-soul-incognito
  echo "ownership set for rootless Podman"
else
  echo "Docker: run  sudo chown -R 10001:10001 data hermes-soul hermes-soul-incognito"
fi

cat <<'EOF'

Next steps
  1. Build:          podman compose build
  2. Password hash:  podman run --rm -i localhost/gumshoe:latest hash-password
                     then paste it into .env as GUMSHOE_PASSWORD_HASH=...
  3. Edit data/gumshoe.toml (model endpoint, engines, public_url).
  4. Start:          podman compose up -d
                     add  --profile searxng --profile hermes --profile incognito  as needed
  5. Configure the regular Hermes once:  podman compose run --rm hermes setup
     and add the MCP snippet from hermes-config.snippet.yaml (docs/HERMES.md).
EOF
