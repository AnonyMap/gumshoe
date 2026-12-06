#!/usr/bin/env bash
# Gumshoe installer: one command from a fresh clone to a running, checked stack.
#
#   ./install.sh --model-url http://host.containers.internal:8081/v1 --password 'choose-one'
#
# Safe to re-run: secrets in deploy/.env and your settings in
# deploy/data/gumshoe.toml are kept; flags you pass update just those settings.
# Run ./install.sh --help for all options. Written to be driven by a person or
# by an AI sysadmin agent (see INSTALL.md): no prompts unless a TTY is present
# and a required value is missing; exits non-zero on any failure.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
DEPLOY="$ROOT/deploy"
IMAGE="localhost/gumshoe:latest"

MODEL_URL="" MODEL="" MODEL_KEY="" PASSWORD="${GUMSHOE_PASSWORD:-}" NO_PASSWORD=0 PROTECT=""
PUBLIC_URL="" PORT="" LISTEN="" CONTEXT="" DEFAULT_MODE="" ENGINE="" SKIP_BUILD=0 NO_START=0
DOCTOR_ONLY=0 SEARXNG=0 RESEARCH=0 CLOUD_MODEL=0

usage() {
  cat <<'EOF'
Usage: ./install.sh [options]

Model (needed on the first install):
  --model-url URL       OpenAI-compatible base URL INCLUDING /v1, as reached from
                        containers. Something on this machine (llama-server, vLLM,
                        Ollama): http://host.containers.internal:PORT/v1
  --model NAME          Model name. Auto-detected from URL/models when omitted.
  --model-key KEY       API key, for cloud endpoints (stored in deploy/.env).
  --cloud-model         The endpoint is NOT on your hardware (affects incognito rules).
  --context-length N    Model context window in tokens (optional, passed to Hermes).

Access:
  --password PASS       Login password (or set GUMSHOE_PASSWORD). Prompted on a TTY.
  --no-password         No login at all (trusted LAN only).
  --lock-everything     Require the password before searching too. By default
                        Gumshoe opens straight to search and the password only
                        unlocks Settings (SOUL.md, Hermes, models, tunnels).
  --public-url URL      Address behind your reverse proxy, e.g. https://search.example.com
  --listen ADDR         Host address to publish on (default 127.0.0.1).
  --port PORT           Host port (default 8080).

Other:
  --default-mode MODE   results | quick | deep | agent (default quick).
  --searxng             Also run a private SearXNG engine.
  --research            Also run Local Deep Research: the "Research" mode
                        (long reports; searches go through Gumshoe).
                        Remembered for later runs, like --searxng.
  --engine podman|docker  Container engine (auto-detected, Podman preferred).
  --skip-build          Use the existing image.
  --no-start            Prepare files only.
  --doctor              Only run the health checks against the running stack.
  -h, --help            This help.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --model-url) MODEL_URL="$2"; shift 2 ;;
    --model) MODEL="$2"; shift 2 ;;
    --model-key) MODEL_KEY="$2"; shift 2 ;;
    --cloud-model) CLOUD_MODEL=1; shift ;;
    --context-length) CONTEXT="$2"; shift 2 ;;
    --password) PASSWORD="$2"; shift 2 ;;
    --no-password) NO_PASSWORD=1; shift ;;
    --lock-everything) PROTECT=everything; shift ;;
    --guests) shift ;;  # old flag: searching without a password is now the default
    --public-url) PUBLIC_URL="$2"; shift 2 ;;
    --listen) LISTEN="$2"; shift 2 ;;
    --port) PORT="$2"; shift 2 ;;
    --default-mode) DEFAULT_MODE="$2"; shift 2 ;;
    --searxng) SEARXNG=1; shift ;;
    --research) RESEARCH=1; shift ;;
    --engine) ENGINE="$2"; shift 2 ;;
    --skip-build) SKIP_BUILD=1; shift ;;
    --no-start) NO_START=1; shift ;;
    --doctor) DOCTOR_ONLY=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "unknown option: $1 (see --help)" >&2; exit 2 ;;
  esac
done

step() { printf '\n==> %s\n' "$*"; }
die() { printf '\nERROR: %s\n' "$*" >&2; exit 1; }
token() { head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n'; }

# ── Container engine and compose ─────────────────────────────────────────
if [[ -z "$ENGINE" ]]; then
  if command -v podman >/dev/null 2>&1; then ENGINE=podman
  elif command -v docker >/dev/null 2>&1; then ENGINE=docker
  else die "neither podman nor docker is installed"; fi
fi
if $ENGINE compose version >/dev/null 2>&1; then COMPOSE=("$ENGINE" compose)
elif [[ $ENGINE == podman ]] && command -v podman-compose >/dev/null 2>&1; then COMPOSE=(podman-compose)
else die "no compose tool for $ENGINE. Fedora: sudo dnf install podman-compose   Debian/Ubuntu: install docker-compose-plugin"; fi
COMPOSE+=(-f "$DEPLOY/compose.yaml")

doctor() {
  # Hermes needs a little time after start (and longer on first boot, while
  # its image initialises); its MCP connection comes up a few seconds later.
  step "Waiting for the Hermes containers"
  local i out
  for i in $(seq 1 36); do
    # Capture first: with `set -o pipefail` the doctor's non-zero exit would
    # otherwise make the whole test "succeed" and end the wait immediately.
    out="$($ENGINE exec gumshoe gumshoe doctor --quick 2>/dev/null || true)"
    if [[ -n "$out" ]] && ! grep -qE '^FAIL +hermes .* API' <<<"$out"; then break; fi
    sleep 5
  done
  sleep 10  # let Hermes finish connecting to Gumshoe's MCP endpoint
  step "Health checks (gumshoe doctor)"
  $ENGINE exec gumshoe gumshoe doctor
}

if [[ $DOCTOR_ONLY == 1 ]]; then doctor; exit $?; fi

# ── Secrets: deploy/.env ─────────────────────────────────────────────────
step "Secrets (deploy/.env)"
mkdir -p "$DEPLOY/data"
ENVF="$DEPLOY/.env"
if [[ ! -f "$ENVF" ]]; then
  umask 077
  cat > "$ENVF" <<EOF
# Gumshoe secrets. Generated by install.sh; keep private. Values in single
# quotes are taken literally (password hashes contain \$).
GUMSHOE_PASSWORD_HASH=''
GUMSHOE_MCP_TOKEN=$(token)
GUMSHOE_MCP_INCOGNITO_TOKEN=$(token)
GUMSHOE_GATEWAY_TOKEN=$(token)
HERMES_API_KEY=$(token)
HERMES_INCOGNITO_API_KEY=$(token)
SEARXNG_SECRET=$(token)
GUMSHOE_LISTEN=127.0.0.1
GUMSHOE_PORT=8080
EOF
  umask 022
  echo "created deploy/.env with fresh random tokens"
else
  echo "keeping existing deploy/.env"
fi

# Set KEY=VALUE in .env (single-quoted, so `$` stays literal).
setenv() {
  local key="$1" val="$2" tmp
  tmp="$(mktemp)"
  grep -v "^${key}=" "$ENVF" > "$tmp" || true
  printf "%s='%s'\n" "$key" "$val" >> "$tmp"
  cat "$tmp" > "$ENVF"; rm -f "$tmp"
}

# Optional services: remembered in .env, so a plain ./install.sh (updates)
# keeps them running.
[[ $SEARXNG == 1 ]] && setenv GUMSHOE_SEARXNG 1
if [[ $RESEARCH == 1 ]]; then
  setenv GUMSHOE_RESEARCH 1
  grep -q '^GUMSHOE_RESEARCH_PASSWORD=' "$ENVF" || setenv GUMSHOE_RESEARCH_PASSWORD "$(token)"
  grep -q '^GUMSHOE_RESEARCH_SEARCH_TOKEN=' "$ENVF" || setenv GUMSHOE_RESEARCH_SEARCH_TOKEN "$(token)"
fi
grep -q "^GUMSHOE_SEARXNG='1'" "$ENVF" && COMPOSE+=(--profile searxng)
grep -q "^GUMSHOE_RESEARCH='1'" "$ENVF" && COMPOSE+=(--profile research)
[[ -n "$PORT" ]] && setenv GUMSHOE_PORT "$PORT"
[[ -n "$LISTEN" ]] && setenv GUMSHOE_LISTEN "$LISTEN"
[[ -n "$MODEL_KEY" ]] && setenv MODEL_API_KEY "$MODEL_KEY"

# ── Image ────────────────────────────────────────────────────────────────
if [[ $SKIP_BUILD == 0 ]]; then
  step "Building the Gumshoe image (first build takes a few minutes)"
  $ENGINE build -t "$IMAGE" -f "$ROOT/Containerfile" "$ROOT"
fi
$ENGINE image inspect "$IMAGE" >/dev/null 2>&1 || die "image $IMAGE missing (drop --skip-build)"

# Gumshoe runs as uid 10001; give it the data directory.
step "Data directory ownership"
if [[ $ENGINE == podman && $(id -u) != 0 ]]; then
  podman unshare chown -R 10001:10001 "$DEPLOY/data"
elif [[ $(id -u) == 0 ]]; then
  chown -R 10001:10001 "$DEPLOY/data"
elif sudo -n true 2>/dev/null; then
  sudo chown -R 10001:10001 "$DEPLOY/data"
else
  die "run: sudo chown -R 10001:10001 $DEPLOY/data   then re-run this script"
fi

run_gumshoe() { $ENGINE run --rm -i -v "$DEPLOY/data:/data:z" "$IMAGE" "$@"; }

# ── Password ─────────────────────────────────────────────────────────────
current_hash="$(grep -E "^GUMSHOE_PASSWORD_HASH='.+'" "$ENVF" || true)"
if [[ $NO_PASSWORD == 1 ]]; then
  echo "no login (--no-password)"
elif [[ -n "$PASSWORD" ]]; then
  step "Setting the login password"
  hash="$(printf '%s\n' "$PASSWORD" | run_gumshoe hash-password)"
  setenv GUMSHOE_PASSWORD_HASH "$hash"
elif [[ -z "$current_hash" ]]; then
  if [[ -t 0 ]]; then
    read -r -s -p "Choose a login password (8+ characters): " PASSWORD; echo
    hash="$(printf '%s\n' "$PASSWORD" | run_gumshoe hash-password)"
    setenv GUMSHOE_PASSWORD_HASH "$hash"
  else
    die "no password: pass --password (or GUMSHOE_PASSWORD), or --no-password for no login"
  fi
fi

# ── Config: deploy/data/gumshoe.toml ─────────────────────────────────────
step "Configuration (deploy/data/gumshoe.toml)"
if [[ ! -f "$DEPLOY/data/gumshoe.toml" && -z "$MODEL_URL" ]]; then
  die "first install needs --model-url (your OpenAI-compatible model endpoint, see --help)"
fi
if [[ -n "$MODEL_URL" && -z "$MODEL" ]]; then
  # Ask the endpoint which models it serves. From the host, the container
  # alias for "this machine" is plain localhost.
  host_url="${MODEL_URL/host.containers.internal/127.0.0.1}"
  host_url="${host_url/host.docker.internal/127.0.0.1}"
  auth=()
  [[ -n "$MODEL_KEY" ]] && auth=(-H "Authorization: Bearer $MODEL_KEY")
  MODEL="$(curl -fsS --max-time 10 "${auth[@]}" "${host_url%/}/models" 2>/dev/null \
    | grep -o '"id"[[:space:]]*:[[:space:]]*"[^"]*"' | head -n1 | sed 's/.*"\([^"]*\)"$/\1/' || true)"
  [[ -n "$MODEL" ]] || die "could not list models at ${host_url%/}/models — is the model server running? Pass --model NAME to skip detection"
  echo "detected model: $MODEL"
fi
args=()
[[ -n "$MODEL_URL" ]] && args+=(--model-url "$MODEL_URL")
[[ -n "$MODEL" ]] && args+=(--model "$MODEL")
[[ -n "$MODEL_KEY" ]] && args+=(--model-api-key-env MODEL_API_KEY)
[[ $CLOUD_MODEL == 1 ]] && args+=(--model-local false)
[[ -n "$CONTEXT" ]] && args+=(--context-length "$CONTEXT")
[[ -n "$PUBLIC_URL" ]] && args+=(--public-url "$PUBLIC_URL")
[[ -n "$DEFAULT_MODE" ]] && args+=(--default-mode "$DEFAULT_MODE")
[[ $NO_PASSWORD == 1 ]] && args+=(--auth none)
[[ $NO_PASSWORD == 0 && -n "$PASSWORD" ]] && args+=(--auth password)
[[ -n $PROTECT ]] && args+=(--protect "$PROTECT")
[[ $RESEARCH == 1 ]] && args+=(--research true)
key_env=()
[[ -n "$MODEL_KEY" ]] && key_env=(-e "MODEL_API_KEY=$MODEL_KEY")
# init-config also writes data/hermes-seed*/ (the Hermes containers mount them).
$ENGINE run --rm "${key_env[@]}" -v "$DEPLOY/data:/data:z" "$IMAGE" init-config "${args[@]}"
if [[ $SEARXNG == 1 ]]; then
  mkdir -p "$DEPLOY/searxng"
  [[ -f "$DEPLOY/searxng/settings.yml" ]] || cp "$DEPLOY/searxng.settings.yml" "$DEPLOY/searxng/settings.yml"
  echo "SearXNG: turn on the searxng engine in Settings → Search once it runs"
fi

[[ $NO_START == 1 ]] && { echo; echo "Prepared. Start with: ${COMPOSE[*]} up -d"; exit 0; }

# ── Start ────────────────────────────────────────────────────────────────
step "Starting the stack (first start pulls the Hermes image, ~minutes)"
"${COMPOSE[@]}" up -d

port="$(grep -E '^GUMSHOE_PORT=' "$ENVF" | tail -n1 | cut -d= -f2 | tr -d "'")"
listen="$(grep -E '^GUMSHOE_LISTEN=' "$ENVF" | tail -n1 | cut -d= -f2 | tr -d "'")"
step "Waiting for Gumshoe on ${listen:-127.0.0.1}:${port:-8080}"
for _ in $(seq 1 60); do
  curl -fsS "http://${listen:-127.0.0.1}:${port:-8080}/healthz" >/dev/null 2>&1 && break
  sleep 2
done
curl -fsS "http://${listen:-127.0.0.1}:${port:-8080}/healthz" >/dev/null || die "Gumshoe did not start: ${COMPOSE[*]} logs gumshoe"

status=0
doctor || status=$?

cat <<EOF

Gumshoe is running at http://${listen:-127.0.0.1}:${port:-8080}
  Logs:          ${COMPOSE[*]} logs -f gumshoe
  Checks again:  ./install.sh --doctor
  Hermes chat:   $ENGINE exec -it -u hermes gumshoe-hermes hermes
  Next:          put a reverse proxy in front for HTTPS (docs/DEPLOY.md)
EOF
exit $status
