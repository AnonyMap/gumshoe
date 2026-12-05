---
name: gumshoe-setup
description: Install, update, verify or troubleshoot Gumshoe (self-hosted metasearch with AI answers and its own bundled Hermes Agent) on this server, and connect this Hermes to Gumshoe's search tools. Use when the user asks to install, update, expose, check or connect Gumshoe.
---

# Gumshoe setup

The repository's `INSTALL.md` is the source of truth. This skill is the short version for you.

## Install

1. Ask the user for: the model endpoint (OpenAI-compatible, with `/v1`; use `host.containers.internal` for a server on this machine), a login password, and optionally a domain.
2. Check that the model answers: `curl -s http://127.0.0.1:PORT/v1/models`.
3. Run:
   ```sh
   git clone https://github.com/AnonyMap/gumshoe && cd gumshoe
   ./install.sh --model-url http://host.containers.internal:PORT/v1 --password 'PASSWORD'
   ```
4. The installer ends with `gumshoe doctor`. Every line must be `PASS`. Fix any `FAIL` using the table in `INSTALL.md`, then run `./install.sh --doctor` again.

## Rules

- Never print secrets (`deploy/.env`, passwords, keys).
- Ask before firewall, DNS or reverse-proxy changes, and show the change first.
- Gumshoe's containers are named `gumshoe*` and publish only Gumshoe's port. Leave other containers and Hermes instances alone.

## Connect this Hermes to Gumshoe's search

Merge `deploy/hermes-config.snippet.yaml` into this Hermes's `config.yaml`, add `GUMSHOE_MCP_TOKEN` (from `deploy/.env`) to this Hermes's `.env` without showing it in chat, then `/reload mcp`. Check with `hermes mcp test gumshoe`: it should list `web_search` and `fetch_page`.

## Update

```sh
cd gumshoe && git pull && ./install.sh && podman restart gumshoe-hermes gumshoe-hermes-incognito
```
