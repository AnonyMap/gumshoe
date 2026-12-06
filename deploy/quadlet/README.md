# Quadlet units (Fedora, rootless Podman + systemd)

An alternative to `podman compose`: systemd starts the stack at boot and
you manage it with `systemctl --user`. The recommended path is still
`./install.sh` (compose); use these if you prefer systemd units.

```sh
# 1. Clone to ~/gumshoe and prepare everything without starting compose
git clone https://github.com/AnonyMap/gumshoe ~/gumshoe && cd ~/gumshoe
./install.sh --model-url http://host.containers.internal:8081/v1 --password '...' --no-start

# 2. Env files for the Hermes containers (Quadlet cannot interpolate ${VARS})
set -a; source deploy/.env; set +a
umask 077
printf 'API_SERVER_KEY=%s\nGUMSHOE_MCP_TOKEN=%s\n' "$HERMES_API_KEY" "$GUMSHOE_MCP_TOKEN" > deploy/hermes.env
p="http://hermes:${GUMSHOE_GATEWAY_TOKEN}@gumshoe:8089"
printf 'API_SERVER_KEY=%s\nGUMSHOE_MCP_INCOGNITO_TOKEN=%s\nHTTP_PROXY=%s\nHTTPS_PROXY=%s\nhttp_proxy=%s\nhttps_proxy=%s\n' \
  "$HERMES_INCOGNITO_API_KEY" "$GUMSHOE_MCP_INCOGNITO_TOKEN" "$p" "$p" "$p" "$p" > deploy/hermes-incognito.env

# Optional, Research mode (installed with ./install.sh --research --no-start):
printf 'LDR_SEARCH_ENGINE_WEB_SEARXNG_DEFAULT_PARAMS_INSTANCE_URL=http://gumshoe:8080/searxng/%s\n' \
  "$GUMSHOE_RESEARCH_SEARCH_TOKEN" > deploy/research.env

# 3. Install and start the units
mkdir -p ~/.config/containers/systemd
cp deploy/quadlet/*.network deploy/quadlet/*.container ~/.config/containers/systemd/
systemctl --user daemon-reload
systemctl --user start gumshoe gumshoe-hermes gumshoe-hermes-incognito
sudo loginctl enable-linger "$USER"   # keep running when logged out

# 4. Check
podman exec gumshoe gumshoe doctor
```

If an older copy of `gumshoe.container` had `UserNS=keep-id:...`, remove that
line, then `systemctl --user daemon-reload`, rerun
`podman unshare chown -R 10001:10001 ~/gumshoe/deploy/data` and restart
`gumshoe`. With it, settings fail to save with "Permission denied".

Logs: `journalctl --user -u gumshoe -f`. Unit files assume the repository
lives in `~/gumshoe`; adjust the `%h/gumshoe/...` paths otherwise.
