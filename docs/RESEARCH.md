# Research mode (Local Deep Research)

**Research** is Gumshoe's fifth mode: a full report on a question, written by [Local Deep Research](https://github.com/LearningCircuit/local-deep-research) (LDR) after several rounds of searching and reading. It takes a few minutes, and the page shows LDR's progress while it works.

How it compares with the other modes:

| Mode | What happens | Time |
|---|---|---|
| Quick answer | One pass over the search snippets | seconds |
| Deep dive | Extra searches (fan-out), then reads the top pages one by one | under a minute |
| Agent | Hermes decides what to search and read, round after round | a minute or two |
| **Research** | LDR plans sub-questions, searches and reads in iterations, then writes a report | minutes |

## Install

```sh
./install.sh --research
```

This adds the `gumshoe-research` container (image `localdeepresearch/local-deep-research`), generates two secrets in `deploy/.env` (`GUMSHOE_RESEARCH_PASSWORD` for Gumshoe's LDR account, `GUMSHOE_RESEARCH_SEARCH_TOKEN` for the search endpoint) and turns on `[research]` in `gumshoe.toml`. The choice is remembered: later `./install.sh` runs keep it. Check it with `gumshoe doctor` (the `research` line).

LDR is reachable only from Gumshoe on the compose network; it is not published on the host. Gumshoe creates its LDR account the first time Research runs.

## How it is wired

- **Searches go through Gumshoe.** LDR's SearXNG engine points at `http://gumshoe:8080/searxng/<token>`, a SearXNG-compatible endpoint that answers with *your* engines through *your* normal route (VPN included). The token is a secret path; anything else gets a 404.
- **Same model as Hermes.** Each research is started with the model endpoint Hermes uses (Settings → AI → "Model Hermes uses"), or with the AI provider itself when answers don't go through Hermes. An API key is stored in LDR only for that endpoint's address.
- **Pages.** With "Research reads pages itself" on (the default), LDR opens the pages it reads from the server, not through your route; the answer says so when you searched through a tunnel. Turn it off (Settings → AI → Research) to have LDR work from search snippets only, all of which come through Gumshoe.

## Privacy

LDR keeps every report in its own encrypted database, so **Research is never available in incognito** (policy rule R6), and the Research button disappears while incognito is on. Research questions appear in Gumshoe's history like any other normal-mode search.

## Settings

Settings → AI → Research (all of `[research]` in `gumshoe.toml`):

| Setting | Default | |
|---|---|---|
| Report length (`depth`) | `quick` | `detailed` writes a longer report and takes longer. |
| Research reads pages itself (`read_pages`) | on | See above. |
| Give up after (`timeout_secs`) | 1800 | The research is stopped in LDR too. |
| URL, account, secrets | | Advanced only; set by install.sh. |

## Troubleshooting

- **"Research isn't set up yet"**: run `./install.sh --research`.
- **"refused Gumshoe's login"**: the LDR account exists with another password (for example after `deploy/.env` was regenerated). Remove LDR's data volume (`podman volume rm gumshoe-research-data`, then `./install.sh`) or put the old password in `GUMSHOE_RESEARCH_PASSWORD`.
- **"rate-limiting logins"**: LDR allows few logins per address; `deploy/compose.yaml` raises the limit for Gumshoe. Wait a few minutes.
- **Reports cite nothing**: check that `GUMSHOE_RESEARCH_SEARCH_TOKEN` is the same in the Gumshoe and research containers (both read `deploy/.env`), and that the `research` line of `gumshoe doctor` passes.
