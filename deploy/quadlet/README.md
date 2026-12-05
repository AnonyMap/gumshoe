# Quadlet units (Fedora, rootless Podman + systemd)

Quadlet turns these files into systemd services, so the stack starts at boot
and is managed with `systemctl --user`. It is the Fedora-native alternative to
`podman compose`.

```sh
# 1. Build the image and prepare files (from the repo root)
podman build -t localhost/gumshoe:latest -f Containerfile .
deploy/setup.sh
mkdir -p ~/gumshoe && cp -r deploy/{.env,hermes.env,hermes-incognito.env,data,hermes-soul,hermes-soul-incognito,hermes-data,hermes-incognito,searxng} ~/gumshoe/

# 2. Install the units you want
mkdir -p ~/.config/containers/systemd
cp deploy/quadlet/gumshoe*.network deploy/quadlet/gumshoe.container ~/.config/containers/systemd/
#   optional:
cp deploy/quadlet/gumshoe-hermes.container deploy/quadlet/gumshoe-hermes-incognito.container \
   deploy/quadlet/gumshoe-searxng.container ~/.config/containers/systemd/

# 3. Start
systemctl --user daemon-reload
systemctl --user start gumshoe gumshoe-hermes gumshoe-hermes-incognito gumshoe-searxng

# Keep user services running when you are logged out:
sudo loginctl enable-linger "$USER"
```

Logs: `journalctl --user -u gumshoe -f`.

Paths assume everything lives in `~/gumshoe/` (`%h/gumshoe`). Adjust `Volume=`
lines if you keep it elsewhere.
