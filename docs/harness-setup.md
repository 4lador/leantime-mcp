# Harness setup

How to declare the `leantmcp` stdio server in every supported harness —
plus per-project setups and multiple instances. See the
[README](../README.md#quick-start) for the short version.

## The universal flow

```bash
leantmcp url set https://your-instance.leantime.io   # once
leantmcp key set                                      # once — hidden prompt
leantmcp setup <your-harness>                         # writes the config (see table)
                                                        # bare `leantmcp setup` = `setup opencode`
leantmcp doctor                                       # verify everything end-to-end
```

```bash
leantmcp setup <harness> [--scope global|project] [--instance PROFILE] [--name SERVER]
```

Options:
- `--scope global|project` — where the config lives: machine-wide or committed to the repo root (default per harness, see table). Project-scoped files are designed to be committed to Git.
- `--instance PROFILE` — pin a keyring instance profile: the config gets a bare command + `LEANTIME_INSTANCE` env block, and the binary resolves that profile's credentials from the keyring at startup. Without it, the active/default instance is used.
- `--name SERVER` — the server key in the config (default: `leantime`) — for multiple instances side by side (e.g. `leantime` + `leantime-staging`).

## Harness reference

| Harness | Docs | Default scope | Config file |
|---|---|---|---|
| opencode | [↗](#opencode) | global | `~/.config/opencode/opencode.json` (default — every OS, Windows included; `XDG_CONFIG_HOME` honoured) · `./opencode.json` (`--scope project` — merges with global; `{file:}` pointers, git-safe) |
| Claude Code | [↗](#claude-code) | **project** (its committable form) | `./.mcp.json` · user scope via the `claude` CLI |
| Claude Desktop | [↗](#claude-desktop) | global (GUI app) | `claude_desktop_config.json` (path per OS) |
| Cursor | [↗](#cursor) | global | `~/.cursor/mcp.json` (or `./.cursor/mcp.json`) |
| Codex | [↗](#codex) | global | `~/.codex/config.toml` |
| Hermes Agent | [↗](#hermes-agent) | global | `~/.hermes/config.yaml` (macOS/Linux/WSL2) · `%LOCALAPPDATA%\hermes\config.yaml` (native Windows) |
| Any other MCP client | [↗](#any-other-mcp-client) | — | point it at the binary |

Generated configs are **bare commands containing no credentials**: the binary
resolves credentials from `~/.config/leantime/instances/` at startup —
project-scoped files contain no credentials and can be committed.

The config a harness ends up with is simply:

```json
{
  "mcpServers": {
    "leantime": {
      "command": "/absolute/path/to/leantmcp"
    }
  }
}
```

## Where secrets live

The keyring is a **file store managed by `leantime-mcp` itself** — not the
OS credential store. Same mechanism on every OS:

| OS | Root | Key protection |
|---|---|---|
| Linux / macOS | `~/.config/leantime/` | file mode `0600` from the first byte |
| Windows | `%USERPROFILE%\.config\leantime\` | plain write — inherited NTFS ACLs of the user profile |

Layout: a `default` file naming the active profile, and one
`instances/<name>/` directory per instance holding `api-key` and
`instance-url`. Harness configs never hold the secret itself — they hold a
`{file:…}` pointer that the binary resolves at startup. The stored secret
can be a Leantime API key (`lt_…`, sent as `x-api-key`) or a personal
access token (sent as `Authorization: Bearer …`) — `leantmcp doctor`
reports which (`auth type`), and [api-key.md](api-key.md) explains the
difference and the role to give an agent.

Two equivalent ways in — both keyring-first, no secret ever lands in a
harness config:

1. **Credentials first**: `leantmcp url set …` + `leantmcp key set`, then
   `leantmcp setup <harness>`. Every generated opencode config holds
   `{file:…}` pointers, the other harnesses a bare command.
2. **Quickstart**: `leantmcp setup <harness>` directly — it prompts for the
   URL and the key (or reads `LEANTIME_URL`/`LEANTIME_API_KEY`), stores both
   in the 0600 keyring, then writes only pointers. A key supplied via
   `LEANTIME_API_KEY` that differs from the stored one replaces it in the
   keyring.

Threat model, honestly: the files protect against other local users (Unix
mode `0600`; Windows inherits the profile's ACLs — only you, SYSTEM and
Administrators can read them) and, through pointers, against secrets
leaking via committed or synced configs. They do **not** protect against a
process running inside your own session — by design: this is an
agent-first tool, and the agents are that process. Per-user encryption at
rest (Windows Credential Manager / DPAPI, macOS Keychain, Linux Secret
Service) is planned as a future hardening step, with this file layout kept
as the portable fallback (headless SSH, containers).

## opencode

```bash
leantmcp setup opencode                 # global: ~/.config/opencode/opencode.json (every OS)
leantmcp setup opencode --scope project # project: ./opencode.json (committable)
```

When the key already lives in the keyring, project files get `{file:…}`
pointers — no plaintext secret, opencode substitutes file contents natively.

## Claude Code

```bash
cd my-repo && leantmcp setup claude-code   # ./.mcp.json — the shared, committable form
```

For a user-scoped server, Claude Code manages it with its own CLI:

```bash
claude mcp add leantime --scope user -- /absolute/path/to/leantmcp
```

## Claude Desktop

```bash
leantmcp setup claude-desktop   # global only — GUI app, no project concept
```

Writes `claude_desktop_config.json` (path per OS). Restart Claude Desktop after.

## Cursor

```bash
leantmcp setup cursor                   # global: ~/.cursor/mcp.json (merge)
leantmcp setup cursor --scope project   # project: ./.cursor/mcp.json (merge)
```

## Codex

```bash
leantmcp setup codex   # ~/.codex/config.toml (appends [mcp_servers.leantime])
```

Note: project-scoped Codex configs load only in trusted projects.

## Hermes Agent

```bash
leantmcp setup hermes   # global only — path resolved per OS (see below)
```

Config locations (per the Hermes Agent documentation, `HERMES_HOME`
overrides everywhere):

| Where Hermes runs | `config.yaml` |
|---|---|
| macOS, Linux, WSL2 | `~/.hermes/config.yaml` |
| **Windows, natively** | **`%LOCALAPPDATA%\hermes\config.yaml`** |

leantime-mcp resolves the right one automatically. Versions ≤ 2.10.4 wrote
`~/.hermes/config.yaml` on every OS — on native Windows that file is never
read by Hermes; setup warns when such a stray config is found (check and
delete it).

Validated live (2026-12-04): Hermes Agent **v0.23.6** × leantime-mcp **2.10.2** ×
Leantime 3.13.2 — handshake + 43 tools, one-shot agent flows (list / create →
update / bulk with `idempotencyKey`), re-read direct confirming persistence.

Hermes specifics:

- **An existing `~/.hermes/config.yaml` is never rewritten** (it is live user
  YAML with comments): the setup prints the exact block to insert under
  `mcp_servers:` plus the `hermes mcp add leantime --command … --args serve`
  equivalent, which performs the merge itself. A missing file is written directly.
- Keep `supports_parallel_tool_calls: false` (Hermes default — the Leantime rate
  limit and mutation ordering prefer sequential calls).
- `single_instance: true` when agents run **without** credentials in env (the
  keyring and the idempotency journal are shared single-writer state).
- Trim the 43-tool surface for focused agents: Hermes `tools.exclude` (globs)
  and/or server-side `leantmcp tools disable destructive`.
- Secrets: prefer the keyring (above). Alternatives — `${env:VAR}` refs resolved
  from `~/.hermes/.env`, or literal values in the `env:` block (local/throwaway
  only: they live in `config.yaml`).
- Bulk: chunk **≤ 10 items** with an `idempotencyKey`; the Leantime rate limit
  (10 req/min default) means large batches take minutes — the tool warns when
  the estimate outlasts a typical client timeout (Hermes default: 300 s).

## Per-project setup

```bash
cd my-repo
leantmcp setup cursor --scope project --instance staging --name leantime-staging
git add .cursor/mcp.json && git commit
```

Everyone on the team who clones the repo gets the server declaration for
free; each member's own keyring provides their credentials. No secrets in
the file.

## Any other MCP client

`leantmcp` is a standard stdio MCP server: point your client at the binary,
no environment variables required (the keyring provides them).
`LEANTIME_URL` / `LEANTIME_API_KEY` environment variables remain available
as per-run overrides. Protocol revisions `2024-11-05` and `2025-06-18` are
supported and negotiated at handshake (the client's version is echoed when
known). All 43 tools carry MCP annotations (`readOnlyHint`,
`destructiveHint`, `idempotentHint`, `openWorldHint`) so clients can group,
gate and cache them intelligently.

## Multiple instances

All credentials live in named profiles under `~/.config/leantime/instances/<name>/`.
A `default` file names the default instance (used when no override is set).

```bash
leantmcp instance add staging      # prompts for URL + key (hidden)
leantmcp instance list             # profiles + masked keys + default/active markers
leantmcp instance use staging      # set staging as the default instance
leantmcp instance remove staging   # refuses to remove the current default
```

Any command targets a profile via `--instance` (recommended) or
`LEANTIME_INSTANCE`:

```bash
leantmcp key rotate --instance staging   # rotates staging's key
# or equivalently:
LEANTIME_INSTANCE=staging leantmcp key rotate
```

In a harness config, declare one server per instance — no credentials in
the config:

```json
{
  "mcpServers": {
    "leantime":       { "command": "/path/to/leantmcp" },
    "leantime-stage": { "command": "/path/to/leantmcp", "env": { "LEANTIME_INSTANCE": "staging" } }
  }
}
```

Resolution order: `LEANTIME_URL`/`LEANTIME_API_KEY` env (explicit override)
→ `LEANTIME_INSTANCE` profile → the `default` file.
