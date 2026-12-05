#!/usr/bin/env bash
# Build the static GitHub Pages demo into _site/.
#
#   scripts/build-pages.sh [gumshoe-binary] [base-path]
#   scripts/build-pages.sh target/release/gumshoe /gumshoe
#
# The real UI (src/web/assets) is copied unchanged; site/demo-backend.js
# answers its API calls inside the browser. Settings, meta and SOUL.md are
# captured from a real `gumshoe serve --demo`, so the demo matches the code.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${1:-$ROOT/target/release/gumshoe}"
BASE="${2:-/gumshoe}"
BASE="${BASE%/}"
OUT="$ROOT/_site"
PORT=18765

rm -rf "$OUT"
mkdir -p "$OUT/assets"

"$BIN" serve --demo --bind "127.0.0.1:$PORT" >/dev/null 2>&1 &
pid=$!
trap 'kill $pid 2>/dev/null || true' EXIT
for _ in $(seq 1 50); do
  curl -fs --noproxy '*' "http://127.0.0.1:$PORT/healthz" >/dev/null && break
  sleep 0.2
done
get() { curl -fsS --noproxy '*' "http://127.0.0.1:$PORT$1"; }
{
  printf 'window.GUMSHOE_DEMO = {"meta":'; get /api/meta
  printf ',"settings":'; get /api/settings
  printf ',"soul":'; get /api/soul
  printf ',"status":'; get /api/status
  printf '};\n'
} > "$OUT/assets/demo-data.js"

cp "$ROOT"/src/web/assets/{app.js,style.css,theme.js,logo.svg} "$ROOT/site/demo-backend.js" "$OUT/assets/"

# Absolute asset paths under the Pages base, so 404.html (which GitHub Pages
# serves for /incognito and /search?q=...) finds them at any depth.
sed -e "s#<html lang=\"en\">#<html lang=\"en\" data-base=\"$BASE\">#" \
    -e "s#\"/assets/#\"$BASE/assets/#g" \
    -e "s#class=\"brand\" href=\"/\"#class=\"brand\" href=\"$BASE/\"#" \
    -e '/rel="search"/d' \
    -e 's|so nothing leaves this machine.|so nothing leaves your browser. This is a static preview; install Gumshoe for real search.|' \
    -e "s#<script src=\"$BASE/assets/app.js\" defer></script>#<script src=\"$BASE/assets/demo-data.js\"></script>\n  <script src=\"$BASE/assets/demo-backend.js\"></script>\n  <script src=\"$BASE/assets/app.js\" defer></script>#" \
    "$ROOT/src/web/assets/index.html" > "$OUT/index.html"
grep -q demo-backend.js "$OUT/index.html" || { echo "failed to inject the demo backend" >&2; exit 1; }
cp "$OUT/index.html" "$OUT/404.html"
touch "$OUT/.nojekyll"
echo "built $OUT (base $BASE)"
