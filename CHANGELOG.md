# Changelog

## v2.11.1 — 2027-01-02

### Fixed

- **`leantime_list_users` now routes to the right scope for assignment (SPEC-023 follow-up).** With an optional `projectId`, it calls `projects.getUsersAssignedToProject` directly — the project's users, which works for Editor / Company Manager roles on Leantime ≥ 3.19 where the company roster (`users.getAll`) is Administrator-only. Without `projectId` it still returns the global roster when the role allows it; on a `-32001` refusal it falls back to the visible project's users when the key sees exactly one project (the typical single-project API key), or returns an actionable error listing the visible projects (`id (name)`) and how to pass `projectId`. Project-scope refusals explain the project tick/visibility fix; the refusal is memoized so a second call makes no doomed roster request. `denied_message` and the `leantmcp doctor` capability report now point to the project-aware `leantime_list_users`. `leantime_list_project_users` shares the same project-list helper and gains the actionable project-scope denial message. Tests: `tests/list_users_test.rs` (admin roster unchanged, explicit projectId without roster call, single-project fallback, multiple-projects list, zero-project, project denial, memoized roster refusal, shared helper shape/denial); role e2e (`tests/e2e_roles.rs`) updated for the routing.

## v2.11.0 — 2027-01-02

### Added

- **Update check, agent notice and `leantmcp update` (SPEC-022).** `leantmcp serve` reads a 24 h cache once at startup and refreshes it out of band (one HTTPS request per 24 h per machine, 3 s timeout, `LEANTMCP_NO_UPDATE_CHECK=1` opt-out) — nothing in the `tools/call` path touches disk or network. When a newer stable release exists (`vX.Y.Z` only; pre-releases ignored), the first tool result of a process carries an **extra MCP `content` block** (text, at most once per process, works on ok and error results, handler JSON block and `isError` untouched). `leantmcp doctor` adds a non-failing `connector version` row (up to date / `installed → latest available — run: leantmcp update` / unknown offline / disabled). New CLI: `leantmcp update --check` (exit 0 up to date, 1 update available, 2 error) and `leantmcp update` — detects cargo-managed installs (`$CARGO_HOME/bin`, prints `cargo install leantime-mcp --force`, never replaces), otherwise downloads the matching release asset + `.sha256`, verifies SHA-256 in process (`sha2`, pure Rust), atomically replaces the binary (Unix temp+rename; Windows `.old` + rollback) and updates the cache; non-writable directories and checksum mismatches abort cleanly with the current binary intact. Overrides: `LEANTMCP_CACHE_DIR`, `LEANTMCP_UPDATE_API_URL`, `LEANTMCP_UPDATE_DOWNLOAD_BASE`. Docs: README "Updating", SECURITY network transparency; tests: `tests/update_test.rs` (mockito: parsing, cache TTL/failure stamping, notice state, doctor rows, install modes, checksum, replacement, full flow) and `tests/update_stdio_test.rs` (binary: once-per-process notice, fresh-cache no-network, opt-out zero-request, non-blocking slow endpoint, doctor row, `--check` exit codes, cargo-managed).

## v2.10.7 — 2027-01-02

### Fixed

- **Leantime ≥ 3.19 non-admin keys: ticket/milestone creation no longer depends on the admin-only user roster (SPEC-023).** Leantime 3.19.0 aligned `@api` method permissions on the UI pages. With an Editor / Company Manager key, `leantime_create_ticket` and `leantime_create_milestone` used to call `users.getAll` unconditionally (even `unassigned:true`, even `dryRun:true`) and failed with `-32001` before writing anything. Now the user list is requested only when the assignment flow needs it (`editorId` present or "Assignment required" message); when `users.getAll` is refused, validation falls back to `projects.getUsersAssignedToProject` (project-scoped, works for non-admin roles; update handlers resolve the project via `tickets.getTicket`), and when no list is obtainable the `editorId` is accepted **unverified** with an `assignmentWarning` instead of blocking the write. Bulk create/update follow the same rules (`projectId` for the fallback; warnings in dry-run and execution envelopes). **Each `-32001` permission refusal is now actionable**: `permission denied: <action> requires the <role> role (or higher)…` plus the project-scope hint (tick the project in Company Settings → API Keys or open the project to the workspace) or the workaround (`leantime_list_project_users(projectId)` for `leantime_list_users`; clients derived from projects for `leantime_list_clients`; Company Manager required for `create_project` / `update_project` / `leantime_list_timesheets`).
- **Leantime 3.19: `leantime_list_clients` falls back to clients derived from visible project rows (`clientId`/`clientName`)** when `Clients.getAll` is refused (`-32001`) or missing (`-32601`), so `clientId` lookups keep working for Editor/Company Manager keys.
- **`install.sh` now works when piped into bash (`curl … | bash`)** — the sourced-vs-executed guard no longer trips `set -u` on an unset `BASH_SOURCE[0]` when the script is read from stdin; direct execution and test sourcing are unchanged. The README one-liner now uses `| bash` (the script is bash-only). Delivered on main only: installers are fetched from raw main, the released binary is unchanged.
- **`doctor` keeps its live check within the default 10 req/min budget on old instances** — the `Projects.getAll` answer used by the health-probe fallback is reused by the capability report (one request less on 3.7.3 where `getSystemInfo`/`getAssignableRoles` are unknown) and the smoke script gives `doctor` 30 s instead of 10 s. Found by the CI `local-e2e` 3.7.3 smoke (429 + timeout after the preceding smoke calls).
- **Leantime 3.19.1: `leantime_list_timesheets` sends `dateFrom` as a full `YYYY-MM-DD 00:00:00` datetime** (like `dateTo` at end of day). A bare `YYYY-MM-DD` `dateFrom` is no longer treated as midnight at the Leantime 3.19 JSON-RPC boundary — entries logged earlier the same day were missing from the response (found live by the exhaustive e2e on 3.19.1; unit expectations updated).
- **`leantmcp doctor`, `key test`, `key rotate` verification and the `restore` preflight no longer probe the admin-only `users.getAll`** (a valid Editor/Company Manager key was reported as `✗ fail` with `-32001`). They use a health probe: `api.config.getSystemInfo` (reachability + Leantime version) with a `Projects.getAll` fallback for old instances (verified: 3.7.3 has neither `getSystemInfo` nor `getAssignableRoles` and still validates as reachable). A double `-32001` is a `warn` ("key accepted, role insufficient"), never a `fail`. **`doctor` now reports**: `auth type` (local), `key validation` (with the Leantime version), `leantime version`, `key role` (`users.getAssignableRoles`, best-effort, custom roles tolerated) and a small read-only `key capabilities` report (`users list` / `clients list` / `project users`: allowed / refused / unknown) — version and role are diagnostic only and never gate a call.

### Added

- **Personal access tokens (Bearer) support (SPEC-023).** The auth header is chosen from the secret shape at the single HTTP choke point: a Leantime API key (`lt_…`) travels in `x-api-key`, any other stored secret is sent as `Authorization: Bearer …` (create one in Leantime under *My Profile → Personal Access Tokens*; `leantmcp setup`/`key set`/`key show` accept it unchanged). `doctor` reports the detected kind (`auth type`) and never prints the secret.
- **`docs/api-key.md` — credentials, API keys and roles for `leantmcp`.** Explains the two secret kinds (API key = mini-user with its own role/projects vs personal access token = full account access), the Leantime role table mapped to the 43 tools (Editor ≈ 40/43; Company Manager adds `create_project`/`update_project`/`list_timesheets`; `list_users`/`list_clients` admin-only; `restore` needs the project-create right), what Company Manager carries beyond the MCP tool surface (user invites, comment moderation, everyone's timesheets, project deletion, project-team management via `projects.edit`), argued recommendations (Editor + project creation by hand or a second key; **Custom Role** Editor + `projects.create` with its caveats — Marketplace plugin with a licence, `projects.edit` also grants team management, `timesheets.manage` for the all-users report; Company Manager alone as the lowest built-in covering everything; never Administrator/Owner for an agent), project visibility/ticking (a project created by the key itself is accessible to it), and what `-32001` means. Linked from README, `docs/harness-setup.md` and `SECURITY.md`.
- **`docs/compatibility.md` — tested Leantime versions matrix.** Lists only the versions the matrix really exercises (`3.7.3`, `3.13.2`, `3.18.0` local-only, `3.19.1`, floating `:latest`), what each run exercises (smoke, exhaustive Owner e2e, role e2e — strict on ≥ 3.19 / tolerant older, Bearer smoke where available, `doctor` live), the known API boundaries and how they are handled, what is **not** tested (anything before 3.7.3, versions between pins, the historical one-off 3.9.5) and the maintenance rules that keep the page honest. Linked from README ("Compatibility") and `docs/api-key.md`.
- **E2E test infrastructure for roles and versions (SPEC-023).** `scripts/local-instance-bootstrap.sh` now also creates **Editor (role 20)** and **Company Manager (role 30)** API keys scoped to the visible project (written to `${LEANTIME_KEY_DIR:-/tmp}/key-editor` / `key-manager`, never printed; the historical stdout contract — last line = owner key — is unchanged). New `tests/e2e_roles.rs` (`LEANTIME_E2E=roles`) exercises both roles against a real instance (strict assertions on Leantime ≥ 3.19 with `LEANTIME_E2E_STRICT_PERMS=1`, tolerant of pre-3.19 looseness, actionable-denial assertions everywhere): ticket create unassigned / with `editorId`, update, comments, time logging, project create/update, clients derived, timesheets, roster refusal, plus cleanup rails identical to the exhaustive suite. New CI job `local-e2e-3-19-1` (pinned 3.19.1, strict role e2e, Bearer smoke) added to the release/publish `needs`; role steps + Bearer-token smoke (minted with `php bin/leantime auth:create-bearer-token`) also run on the `3.13.2` and `:latest` jobs (and role e2e non-strict on `3.7.3`). New `scripts/e2e-matrix.sh` replays the whole matrix locally (`3.7.3`, `3.13.2`, `3.18.0`, `3.19.1`, `latest`) under a lock. New `tests/compat_test.rs` + `doctor_test` additions cover refusal classification/messages, version/role parsing, Bearer vs API-key headers (both call and create paths), validation-users fallbacks/memoization/degradation, derived clients, and the mocked `doctor` live checks.

## v2.10.6 — 2026-12-31

### Fixed

- **`setup opencode` is now keyring-first — the plaintext API key fallback is gone (SPEC-021, #2519 — caught live in a fresh Docker OpenCode session)**. When the keyring was empty, `leantmcp setup` prompted for the URL and key, wrote the URL to the keyring but stored the key **in plaintext** inside `~/.config/opencode/opencode.json`, then printed a `[DEPRECATED]` warning and asked the user to re-enter the key via `leantmcp key set` and re-run `setup`. setup now persists whatever key it resolved (env > prompt > existing keyring) through the 0600 keyring writer before writing any config, and the opencode config only ever receives `{file:…}` pointers. A differing `LEANTIME_API_KEY` supplied via env replaces the stored key (masked confirmation, never the full key). A keyring write failure aborts with an actionable error and writes no config — no silent plaintext fallback. All other harnesses already used `ensure_keyring()`; opencode was the lone holdout. Docs (`docs/harness-setup.md`, `SECURITY.md`, README) updated.
- **`leantmcp doctor` audited the dead `~/.opencode/opencode.json` path and mislabelled non-pointer configs (SPEC-021, #2519)**. Since SPEC-019 setup writes `~/.config/opencode/opencode.json` (`XDG_CONFIG_HOME` honoured), so doctor always reported `global opencode config: not found` and never inspected the real file. It now uses `harness::opencode_global_path()`, classifies the server entry honestly (pointer / plaintext / absent, bare command, pinned `LEANTIME_INSTANCE`), and warns about a stray legacy `~/.opencode/opencode.json` without ever auditing it as active. The local checks were extracted into `doctor::local_checks()` so they are unit-testable offline (new `tests/doctor_test.rs`, including a binary-level invocation), with the live key validation still layered on top by `run_doctor()`.
- **`install.sh` now persists the PATH and covers non-login shells (SPEC-021, #2519)**. The POSIX installer only printed an `export PATH=…` line, leaving `leantmcp: not found` in `sh`/non-login sessions (Docker, agents). It now appends an idempotent, marker-delimited PATH block to `~/.profile`, `~/.bashrc` (and `~/.zshrc` when present — existing content preserved byte for byte), symlinks the binary into a writable PATH directory when none of its own is writable (never overwriting a foreign entry), and is sourceable for the new hermetic `tests/install_sh_test.sh` (run in Linux + macOS CI). `LEANTMCP_INSTALL_DIR` overrides the install directory. CI also runs a fresh-`HOME` `setup opencode` smoke asserting no plaintext key lands in the config.

### Changed

- **Write-safety hardening on the creation and patch paths (SPEC-020 — inspired by the analysis of razvan0birsan/leantime-mcp, adapted to SPEC-005/007/011/012/014)**. `tickets.addTicket` now answers a strict typed serde envelope (object required — an array-form response is not a JSON-RPC answer, result XOR error with duplicate fields rejected, response id exactly correlated) through a dedicated HTTP client that follows no redirects and never re-sends at transport level — both double-creation vectors. Outcomes are classified: a correlated success yields the id (shape preserved — SPEC-012 tolerance lives INSIDE the envelope); a correlated error is a definite rejection (`CreateRejected` for soft errors); anything else is `UnconfirmedCreate` — the ticket MAY exist, so it is never blind-retried. Both patch routes (`patchTicket`/`patch`) now require a correlated envelope: a malformed patch response is terminal `UnconfirmedPatchResponse` (the update may have applied) instead of a silent `Ok(null)` success, while a malformed -32601 stays `Parse` and never becomes a capability signal (SPEC-014 preserved). **The idempotency journal now records uncertainty**: an unconfirmed creation outcome journaled under the key replays as an ERROR envelope with no mutation sent, until reconciled with the instance. Bulk reports count `unconfirmed` items separately from `failed`. Restore never re-creates an unconfirmed milestone as a fallback ticket. `serde` (derive) added as a direct dependency. Local-only commit — push and release pending review.

> 🙏 **Downstream credit**: the mechanisms above (a dedicated create HTTP client with no redirects and no transport-level re-sends, a strict typed JSON-RPC envelope, journaling of unconfirmed creation outcomes, and the restore unconfirmed guard) are **inspired by the detailed analysis of the [razvan0birsan/leantime-mcp fork](https://github.com/razvan0birsan/leantime-mcp)** — `uat` branch, ~1600 lines against v2.10.3, documented in their `fork-maintenance.md` — thank you.

## v2.10.5 — 2026-12-11

### Fixed

- **Harness config paths resolved per OS — `setup opencode` wrote to a path opencode has never read (every OS), `setup hermes` broke on native Windows (SPEC-019, caught live on the test machine right after v2.10.4)**. opencode's documented global location is `~/.config/opencode/opencode.json` on every platform — Windows included (`%USERPROFILE%\.config\opencode`, `XDG_CONFIG_HOME` honoured); the home `~/.opencode/` folder is a *project*-level location (agents/, commands/, plugins/) that the global lookup never touches. ≤ 2.10.4 wrote there, so the server was never visible to opencode after setup. Hermes Agent on native Windows reads `%LOCALAPPDATA%\hermes\config.yaml`, not `~/.hermes/` — per the official guide and third-party integration docs that warn about exactly this trap; ≤ 2.10.4 always wrote `~/.hermes/`. Both paths now resolve per OS (`HERMES_HOME` and `XDG_CONFIG_HOME` honoured, `CODEX_HOME` added for codex to match the official CLI), setups warn when a stray ≤ 2.10.4 config is found at a dead path (never deleted, never merged silently), and the README/docs/CLI help state the real locations. Cursor, Claude Desktop and Claude Code audited — already correct.

## v2.10.4 — 2026-12-11

### Fixed

- **Windows installer: the README one-liner now works on Windows PowerShell 5.1 and actually applies the PATH** (SPEC-017, reproduced on a real Windows machine 2026-12-11). Two stacked failures: under PS 5.1 the installer crashed before any download — `[Runtime.InteropServices.RuntimeInformation]::OSArchitecture` does not resolve on .NET Framework < 4.7.1, so arch detection now uses the OS-provided `$env:PROCESSOR_ARCHITECTURE` (with the WOW64 `PROCESSOR_ARCHITEW6432` fallback), identical under 5.1 and 7+; and under any PowerShell the PATH instruction was only *printed*, never executed — a follow-up `leantmcp setup global` failed with "not recognized", and copying the printed command did not help the current session (a running shell never re-reads the User PATH). The installer now writes the install dir into the user PATH through the registry API (value kind preserved — `[Environment]::SetEnvironmentVariable` would rewrite it as REG_SZ and break `%VAR%` entries), broadcasts `WM_SETTINGCHANGE` so taskbar-launched terminals pick it up without a sign-out, and appends to the current session's `$env:Path`, making the one-liner work end-to-end in the same window; registry failure degrades to printing the manual command. A TLS 1.2 guard covers PS 5.1 stacks still negotiating 1.0/1.1 against GitHub. Third catch from the same machine, live, immediately after the PATH fix landed: the installer's final hint pointed at `leantmcp setup global` — syntax the 2.x setup overhaul removed (`global` was never a subcommand of `setup`; the current form is bare `leantmcp setup`, opencode + global scope by default) — so even with PATH fixed, the very next command refused. Both installers (`install.ps1` and `install.sh`) now print `Run 'leantmcp setup' …` plus the other-harness pointer (`setup --help`: claude-code, claude-desktop, cursor, codex, hermes).
- **Docs: new "Where secrets live" section** in `docs/harness-setup.md` — exact keyring paths per OS, what actually protects the key files (Unix `0600` from the first byte; Windows: inherited profile ACLs, plain write), the honest threat model (same-session processes are out of scope — agent-first by design), the two bootstrap paths (credentials-first vs quickstart with the deprecated plaintext fallback and its migration), and the harness-reference table fix (opencode's global/default path now first). Delivered on main only: installers are fetched from raw main, the released binary is unchanged.
- **`setup` plaintext-key migration hint used the dead pre-2.x syntax** (SPEC-017 follow-up, caught live on the same machine immediately after the PATH fix landed): the DEPRECATED warning suggested re-running `leantmcp setup global` — `global` was never a subcommand of the 2.x `setup` (the hint formatted the *scope* into the command, a leftover of the old `setup global`/`setup project` syntax) — so the suggested migration command refused right after a successful install. The hint now says bare `leantmcp setup` (global scope) or `leantmcp setup opencode --scope project` (project), and tests assert the dead syntax never comes back. Binary-side: ships with the next release — unlike the installers, the hint lives in the compiled binary, not in a script served from raw `main`.

## v2.10.3 — 2026-12-06

> 🙏 **Crédit downstream** : l'incompatibilité `tickets.patch` ci-dessous a
> été mise en évidence par le **testing d'intégration de
> [@razvan0birsan](https://github.com/razvan0birsan/leantime-mcp)** sur
> Leantime 3.13.2 (avant tout signalement utilisateur) — merci. Leur patch
> parallèle a aussi inspiré le durcissement de corrélation ci-dessous
> (idée créditée).

### Changed

- **Durcissement corrélation JSON-RPC sur le signal de capacité -32601** : le repli de route SPEC-011 et l'auto-réparation font confiance aux refus `-32601` — ils exigent désormais une **réponse d'erreur bien formée** (jsonrpc `2.0`, erreur sans `result` voisin, `id` non-null). Une réponse qui échoue à ce contrôle est du garbage parsé, pas une réponse de capacité : elle devient `ApiError::Parse` explicite — propagée, jamais mémoïsée, jamais déclencheur de repli. Aucun changement observable pour les instances réelles (Leantime répond toujours corrélé) ; 4 tests transport + 1 test d'intégration verrouillent le comportement (inspiré du patch parallèle de @razvan0birsan).

### Added

- **Hermes Agent support — `leantmcp setup hermes`**: Hermes Agent (NousResearch) consumes leantime-mcp as a standard stdio MCP server, and the setup generator now writes its config like every other harness (`~/.hermes/config.yaml`, bare command, no credentials). Safety by construction: an existing config is NEVER rewritten (live user YAML would lose its comments to a naive dump) — the exact block is printed for manual insertion plus the `hermes mcp add` equivalent; a missing file gets a minimal 0600 config. The keyring-first pattern (bare command, zero secrets in Hermes) is validated live: Hermes v0.23.6 × leantime-mcp 2.10.2 × Leantime 3.13.2 — `hermes mcp test` exit 0 with all 43 tools, one-shot agent flows (list / create → update verified by direct re-read / bulk with `idempotencyKey` in 5.7 s). `docs/harness-setup.md` restructured with a per-harness nav and a Hermes section (recommended settings: parallel tool calls off, `single_instance` when keyring-shared, `tools.exclude` for observer agents, ≤ 10-item bulk chunks with `idempotencyKey`).

## v2.10.2 — 2026-12-04

### Fixed

- **RustSec lockfile refresh** (rides with SPEC-011's CI run): `url` 2.5.8 → 2.5.9 (RUSTSEC-2026-0592 — stack overflow in `Url::origin()` on nested `blob:` URLs; caught by the repo's first-ever Actions run on a PR branch) + `form_urlencoded` 1.2.3, `pin-project-lite` 0.2.17 → 0.2.19 (was yanked from crates.io). Code untouched — lockfile only; `cargo audit` clean, 219 tests green.
- **`tickets.patch` broken on Leantime ≥ v3.9.0 — compat route via `patchTicket` with a memoized, observable fallback (SPEC-011).** Root cause, verified tag by tag: v3.9.0 (commit `dd8e7ac6`) introduced an `@api` docblock allowlist in the JSON-RPC controller (`Jsonrpc.php`), and `Tickets::patch()` never carried the annotation — on every instance ≥ v3.9.0 the four patch call sites (`leantime_update_ticket`, `leantime_update_milestone`, `leantime_bulk_update_tickets`, `leantime_bulk_schedule_tickets`) are now refused with -32601 "Method is not available via API: patch". The client negotiates once per process: it calls `tickets.patchTicket` `{"id", "values"}` first (carries `@api` from v3.9.0 through latest, delegates to `patch` internally, native partial semantics, patchable-field list covers everything the server sends); on the unambiguous legacy refusal (-32601 naming `patchTicket` in the message OR the data field — the ≤ v3.8.x controller answers before dispatching, so the probe is a server-side no-op) it switches to `tickets.patch` `{"id", "params"}` — note the different parameter name — and memorizes the choice, so legacy instances pay exactly one failed probe per process. Network errors, 429s, business errors and any other -32601 are never memoized and propagate unchanged — and the memo self-heals: if the memorized legacy route ever hits the @api-gate refusal naming exactly `patch` (the only producer is a ≥ v3.9.0 controller, i.e. the instance was upgraded while the process kept its Legacy memo — `patch` is never gated on ≤ v3.8.x), the route flips to `patchTicket` and retries ONCE, with the retry's own failure propagating and structurally unable to loop. `updateTicket` was deliberately rejected: its partial semantics only ship in v3.10.3 — on 3.7.3→3.10.2 it resets every omitted field to `''`. Partial-field guarantees are unchanged (only provided keys are sent; omitted fields are never reset; explicit `null` still forwards verbatim, `""` still clears). Both envelope layers now expose the route actually used: `apiMethod: "tickets.patchTicket" | "tickets.patch"` on `update_ticket`/`update_milestone`, and one `apiMethod` at the bulk **summary** level (never per item — the memo makes every write of a call share one route; on a legacy instance the first item's probe fails harmlessly and the summary reports the `patch` write; the one exception — an instance upgraded WHILE a batch runs, where the self-heal flips the route mid-flight — is reported explicitly as `tickets.patch->tickets.patchTicket` on the summary plus a `warnings` entry, never silently). Additive, consistent with the SPEC-007 result envelopes. CI gains a required `local-e2e-3-13-2` contract job (pinned modern release with the allowlist) next to the existing 3.7.3 and `:latest` jobs, wired into `release`/`publish` needs. Known limits, corrected against the Leantime git history (blobless clone, tag boundary check): the earlier draft's "wrapped `[true]` window v3.9.0→v3.10.2" never existed — `settype` scalar wrapping was removed in v3.8.0 (commit `0ab8dab0`), BEFORE `patchTicket` shipped in v3.9.0, so `patchTicket` has never answered wrapped; the wrapped world is ≤ v3.7.3 where only the legacy `patch` route runs, which the 3.7.3 matrix leg and the `[true]`/`[false]` wire-shaped mocks cover. A one-off local leg on `leantime/leantime:3.9.5` (mid-window, outside the CI matrix) validated the range live. On ≤ v3.8.x the probe still costs one failed request per process — accepted, since a version probe at startup would cost every process a request to save legacy ones one, and parallel negotiation risks double writes.
- **Bulk create no longer misreports modern instances' successes as failures** (discovered by the new `local-e2e-3-13-2` job, same validation pass): Leantime 3.13.2 changed `tickets.addTicket`'s return shape from the array-wrapped id (`["42"]`, the Jsonrpc `settype` quirk) to the bare id (`42`/`"42"`). The bulk-create parser only accepted the wrapped shape, so every item was reported `ok: false` "unexpected API response" — while the ticket had actually been created server-side, inviting blind client-side retries and duplicates. The new `created_id` extractor tolerates both shapes (plus the string-id variants) and, when a body carries no id, now surfaces the RAW response — Leantime soft errors surface their `msg`. Scope note: `leantime_create_ticket` / `leantime_create_milestone` already tolerated the bare shape via their array-or-response fallback; `restore.rs` needed the same tolerance — fixed below (SPEC-012). Scope correction: the wrapping removal actually landed in **v3.8.0**, not 3.13.x — the affected range for the array-only parsers was wider than first assessed.
- **`leantmcp restore` no longer silently corrupts id mappings on Leantime ≥ v3.8.0 (SPEC-012).** `addTicket` answers the id BARE since v3.8.0 (Jsonrpc scalar-wrap removal); `restore.rs` parsed only the ≤ v3.7.3 array-wrapped shape, so on every modern instance a restore "succeeded" server-side while the manifest mapped every old→new id to `""` — subtasks, comments and milestone refs silently broken, zero errors anywhere. Both restore creation sites (milestones, tickets) AND the restore's own project creation now share the tolerant id extractor (bare int/string, array-wrapped); a response without an extractable id is a FAILED entity — surfaced in `failures` with the soft-error `msg` or the raw response — and **no empty old→new mapping is ever inserted**. `leantime_create_ticket` / `leantime_create_milestone` harmonized onto the same extractor (previously tolerated the bare shape by chance, undocumented). New exhaustive e2e scenario (`restore_roundtrip`): source project with milestone → ticket → subtask → comment, CLI backup, CLI restore, then re-read on the restored project asserting ids remapped to real values and refs (milestoneid, dependingTicketId) actually point at the new entities — the 3.7.3 / 3.13.2 / latest contract jobs keep both wire shapes covered forever.

## v2.10.1 — 2026-11-19

### Changed

- **`chrono` → `jiff` migration — RUSTSEC-2026-0543 eliminated** (chrono announced unmaintained; no patch exists, so cargo-deny's `advisories` check failed the release CI and the only clean fix was the dependency swap). Every chrono call site moved to jiff 1.0 with semantics preserved: RFC 3339 timestamps (idempotency journal, restore manifests, `generatedAt`), local-time parsing of Leantime's date strings (`parse_leantime_ts` — DST gap/fold wall times still yield no timestamp, matching chrono's `.single()`), Retry-After HTTP-date parsing (jiff's dedicated RFC 2822 printer/parser, GMT zones included), naive date-window arithmetic for ticket bisection (`days_are_24_hours` = chrono's uniform naive days), local backup filenames and created/rotated stamps. `get_all_tickets_chunked_in` now takes `jiff::civil::DateTime` instead of `chrono::NaiveDateTime` — the only public-signature change, internal de facto. New regression tests: Retry-After header that is neither delta-seconds nor HTTP-date falls back to the default backoff, idempotency TTL floors to whole days (6 d 23 h → Hit, pile 7 d → Miss), DST gap/fold rejection in a fixed Europe/Paris timezone, and the date-string shapes Leantime actually sends. 200 tests green.
- **RustSec lockfile refresh** (rode in with the v2.10.0 post-release audit fix on `main`): `rustls` 0.23.46, `rustls-webpki` 0.103.17, `webpki-roots` 1.0.12, `quinn-proto` 0.11.19, `quinn-udp` 0.5.16, `tokio` 1.54.1 — closes the 12 advisories the v2.10.0 binaries shipped with. The CI `audit` job also gained the `checks: write` permission its check-run publication needed.
- **`Cargo.toml` description fix**: the crates.io blurb still said "42 agent-first tools" after v2.10.0 added the 43rd.

## v2.10.0 — 2026-11-10

### Added

- **`leantime_get_ticket_url`** (43rd tool): returns the browser deep link of a ticket (`{base_url}/#/tickets/showTicket/{id}` — the context-free shape the UI's "copy link" produces) so agents can link artifacts (sessions, pull requests, docs) to a ticket. One read to `tickets.getTicket` verifies the ticket exists and brings back `headline` and `projectId` alongside the URL; a missing ID surfaces an explicit "Ticket {id} not found." — the read arrives wrapped as `[false]` by Leantime's JSON-RPC scalar wrapper (bare `false` and empty containers tolerated for version drift), and every "nothing there" shape errors instead of producing a link. Read-only annotations, survives the readonly profile, and counts in the `readonly` tool group. The URL derives from the instance URL configured for the server (`LEANTIME_URL` / keyring) — behind a reverse proxy exposing a different public address, adapt the host accordingly.

## v2.9.0 — 2026-09-14

### Added

- **Early timeout warning on bulk tools** (#632): `leantime_bulk_create_tickets`, `leantime_bulk_update_tickets` and `leantime_bulk_schedule_tickets` now estimate their sequential API-call duration from the instance's rate limit (discovered from 429 headers, 10 req/min default) and, when the estimate outlasts a typical MCP client timeout (60 s, 10 s margin), inject an explicit `warnings` entry into BOTH the dry-run and the execution envelope: estimated duration, rate limit used, and the three mitigations (chunk into ≤ rate-limit-sized batches, always pass an `idempotencyKey`, and after a client timeout VERIFY via list/get before any retry — the server keeps writing after the client aborts, which previously read as a silent failure). `bulk_schedule` has no dry-run phase, so its warning lives on the execution envelope only. The estimate is deliberately pessimistic: the first rate-window burst passes untrottled, every additional full window costs ~60 s of 429 backoff plus flat per-call latency.
- **MCP progress notifications** (#632): a client that passes `_meta.progressToken` on a `tools/call` now receives `notifications/progress` after every completed API call and during every 429 backoff wait — the waits are what let timeout-aware clients keep a multi-minute bulk batch alive. Notifications flow through a single stdout writer task (responses included), which serializes every write to the wire; the emitter is installed only for calls that carry a token, so a token-less call emits zero notifications (verified by a stdio-level e2e). Implemented inside the shared client (install/clear around dispatch) — the 42 tool handlers and the `Handler` signature are untouched.
- **Chunking guidance**: the bulk tool descriptions now say to prefer chunks of ≤ 10 items per call on low-limit instances, and the Troubleshooting section documents the warning and the progress mechanism.

## v2.8.2 — 2026-09-14

### Changed

- **Documentation honesty pass**: absolute claims reworded as present-tense mechanisms across the released CHANGELOG entries, the backup/restore guide, the v1.x migration notes and the public rustdoc — "immune to the per-call limit" becomes date-window bisection with surfaced warnings, "never losses" becomes duplicates-not-losses via id-keyed dedup, "fully compatible" becomes reads-the-same-files-unchanged. Also fixed the stale tool count in the lib docs (41 → 42 — the registry exposes 42). Comments and docs only; no functional change.

## v2.8.1 — 2026-09-13

### Fixed

- **Successful updates no longer report `ok: false`.** Leantime's JSON-RPC controller (`app/Domain/Api/Controllers/Jsonrpc.php`) funnels every service return through `settype($response, 'array')`, which wraps scalars in a single-element array — a successful `tickets.patch` comes back as `[true]` and a failure as `[false]`, never a bare `true`. The strict `result == true` comparison therefore reported `ok: false` on *every* successful `leantime_update_ticket`, `leantime_update_milestone`, `leantime_update_project`, `leantime_update_comment` and `leantime_delete_comment` (the bulk tools already unwrapped the array, which is why the e2e suite stayed green). All seven sites now share a `mutation_ok` helper that unwraps the wrapper and treats anything except a Leantime soft error (`{msg, type: "error"}`) or a (possibly wrapped) `false` as success — tolerant to version drift in either direction. Unit-test mocks now use the real wire shapes (`[true]`/`[false]`, plus a soft-error case) instead of the assumed bare `true`, and the exhaustive e2e asserts `ok == true` on `update_ticket`/`update_milestone` envelopes — the blind spot that let this ship. Found dogfooding: an agent closed two tickets, saw `ok: false`, and wrote it off as cosmetic.
- **E2e cleanup no longer deletes a random ticket id for the sprint.** The exhaustive suite captured the created sprint's id into the ticket cleanup set, but sprints live in `zp_sprints`, a different id space with no delete tool. On instances where the sprint id happened to collide with a ticket id (fresh CI instances, where it silently deleted a seeded demo ticket) cleanup passed; on a persistent dev instance with non-colliding ids, `delete_ticket` hit a soft error and aborted the whole cleanup. Sprints are now left to the scratch-project teardown that already owns them.

## v2.8.0 — 2026-09-08

### Added

- **Result envelopes**: `leantime_list_tickets` at the 500-result cap returns `{tickets, returned, truncated: true}` — a structured boolean that is harder for an LLM to miss than the textual note, replacing the textual note. `leantime_update_ticket` and `leantime_update_milestone` responses gain `changed` (field, from, to, status label), `unchanged` (fields already at their target) and `warnings` — computed from a pre-patch read of the live entity, so the agent sees what actually changed rather than a raw ok/id. Additive: existing consumers see new fields, nothing moved.
- **`LEANTIME_MCP_PROFILE=readonly`** — execution-level capability filter: write and destructive handlers are removed at registry construction (they do not exist in the process, not merely hidden). Defense in depth with per-instance `tools.json` and `DESTRUCTIVE_POLICY`. A per-process leash, not an instance lock.
- **Backup retention** (`LEANTIME_MCP_BACKUP_RETENTION_DAYS`, default 0 = keep everything): after a validated backup (re-read and re-parsed from disk), same-project backups older than the window are purged with a summary; validation failure skips the purge — the previous generation stays. Backup writes are now atomic (temp + rename). CLI adds `--prune` (global manual purge) and `--output DIR`. The `docs/backup-restore.md` guide documents retention and the optional `age` encryption workflow (asymmetric: the backup machine holds only a public recipient).
- **Restore manifest**: after a successful restore, a `<backup>.restore-manifest.json` lands next to the source — target project, counts, and the full old→new id mapping (sorted for stable diffs). Restores are auditable after the fact.
- **Supply-chain CI**: a dedicated `audit` job runs RustSec advisories (cargo-audit) and cargo-deny (permissive `deny.toml`: vulnerabilities denied, unmaintained/yanked warned).

## v2.7.0 — 2026-09-08

### Added

- **Idempotency keys** on the creation tools (`leantime_create_ticket`, `leantime_create_milestone`, `leantime_create_sprint`, `leantime_add_comment`, `leantime_log_time`, `leantime_bulk_create_tickets`): an optional `idempotencyKey` lets an agent retry a call whose response was lost on its side (harness timeout, session restart, retry loop) — a retried call with an already-succeeded key returns the original result, marked `idempotentReplay: true`, without writing again. A key is scoped to (instance, tool, key); reusing it across tools is refused with an actionable error. Failed mutations do not consume their key, and dry runs ignore keys entirely. The journal lives per instance profile (`idempotency.json`, 0600, atomic writes, TTL 7 days via `LEANTIME_MCP_IDEMPOTENCY_TTL_DAYS`, capped at 10k live entries) and survives process restarts. Honest scope, documented: keys cover agent-driven retries, not `Ambiguous` 5xx outcomes (a lost server response leaves nothing to journal — those still say "verify before retrying").
- **Contract tests against Leantime `:latest`** (CI): the docker-compose image is parameterized and a new `local-e2e-latest` job runs the exhaustive e2e suite against the latest Leantime release for API drift detection — informative during the baseline phase (`continue-on-error`, failure log uploaded as an artifact), to be hardened once stable.

## v2.6.0 — 2026-09-08

### Fixed

- **A transient 5xx after a mutation no longer triggers a blind retry.** The HTTP retry layer is now method-aware (default-deny): reads (a whitelist of 17 known read-only RPC methods) retry on 429 and transient 502/503/504 as before, while mutations retry on 429 only — a 502/503/504 after a mutation surfaces immediately as an explicit `Ambiguous` error ("the change may or may not have been applied; verify before retrying"). Previously the server could duplicate a mutation whose response was lost at the gateway. Found by extending an external audit's idempotency point at our own retry layer.

### Changed

- **Documentation honesty pass**: every verifiable absolute claim was reworded as a present-tense mechanism (new CONTRIBUTING convention). Pagination is now described as a best-effort snapshot, not atomic — the previous "never losses" formulation was stronger than the analysis supports. Restore is described by its mechanism (writes into a newly created project) rather than "zero risk". Removed a `--preset readonly` flag reference that never existed, removed stale test counts, qualified performance figures (Linux x86_64 dev machine, n=100), and added a trademark disclaimer (independent, unofficial integration). The four update-tool descriptions, the restore CLI help and module docstrings follow the same convention.
- **README restructured as a landing page** (422 → 277 lines), following patterns studied from ripgrep, fd and github-mcp-server: honest pitch, example agent session, one-liner features, quick start with a compressed harness table, exhaustive lists collapsed into `<details>`, a new Troubleshooting section, and a "Why this isn't for you" honesty section. Deep content moved to `docs/harness-setup.md` and `docs/backup-restore.md` — both ship inside the crate so relative links work on crates.io.

## v2.5.4 — 2026-09-08

### Changed

- **Documentation overhaul**: the README's What's-new section is gone for good (the CHANGELOG is the release history — a dated section in the README kept going stale, most recently after v2.5.1); "Migrating from v1.x" moved to its own [migration-from-1.x.md](migration-from-1.x.md), referenced once from the README. CONTRIBUTING's release process now documents the automated tag-triggered publishing (crates.io trusted publishing + MCP Registry) and its guards. Docs-only release.

## v2.5.3 — 2026-09-08

### Changed

- **CI verification release, attempt 2** — no functional changes. The v2.5.2 run exposed the missing client side of crates.io trusted publishing (`cargo publish` performs no OIDC exchange by itself — exit 101, "no token found"). The publish job now uses the official `rust-lang/crates-io-auth-action` to exchange the job's GitHub JWT for a temporary, auto-revoked crates.io token.

## v2.5.2 — 2026-09-08

### Changed

- **CI verification release** — no functional changes. First end-to-end run of the tag-triggered `publish` job (crates.io via keyless trusted publishing, MCP Registry via OIDC). The crates.io step failed before publishing anything (see v2.5.3); binaries were released normally. **This version does not exist on crates.io and cannot be backfilled**: the crate's trusted publishing is configured in exclusive mode (CI-only publishes, no token publishes) — the version gap on crates.io (2.5.1 → 2.5.3) is the accepted price of that security posture.

## v2.5.1 — 2026-09-08

### Changed

- **Documentation refresh** (docs-only release): the README's What's-new stack — which had stopped at v2.3.1 — is consolidated into a single section covering the v2.3.2 → v2.5.0 series, with MCP Registry and crates.io badges in the header. Published primarily so the crates.io page (which renders the README embedded at publish time) matches the repository.

## v2.5.0 — 2026-09-08

### Added

- **Concurrent comment harvesting for `--full` backups** (`LEANTIME_MCP_BACKUP_CONCURRENCY`, 1-8, default 1): the per-ticket comment calls now run with bounded concurrency through the shared HTTP pool. The default stays sequential — on rate-limited instances (~10 req/min) concurrency buys nothing and reactive 429 backoff governs throughput regardless; on instances with generous limits, N>1 removes round-trip latency from the wall clock. Results are collected in input order, so the backup file is byte-identical whatever the concurrency (live-verified: C=1 and C=4 produce the same comments in the same order). Under the hood the request/retry policy (429 ≤5 with server-hinted delays, 502/503/504 ≤2, 64 MB response cap) was extracted into a single shared implementation — the sequential and concurrent paths can no longer diverge.

## v2.4.0 — 2026-09-08

### Added

- **Date-window pagination on completeness fetches**: backup, restore verification and `leantime_project_context` are no longer capped by the API's per-call limit. The fetch starts with a single unwindowed call (projects under `LEANTIME_MCP_FETCH_LIMIT` — 10 000 by default — still cost exactly one request); when that call comes back full, the [1970, now + 2 days] range is bisected by modification date until every window fits under the limit. Windows overlap by ±1s to defeat the API's strict `>`/`<` boundaries, results are deduplicated by ticket id, and ascending traversal means concurrent modifications can produce duplicates — not losses (the id-keyed dedup absorbs them). Live-validated on a 279-ticket project with the limit forced to 100: the chunked pass returns the same id set as the fast path. Only pathological cases (more tickets than the limit sharing one timestamp) still emit a warning (backup result, restore report, `project_context.warnings`).

## v2.3.3 — 2026-09-08

### Fixed

- **`leantime_list_tickets` status label filter returned the wrong tickets**: the label was passed raw to the API, which `intval()`s it — `"New"` became `0` and silently filtered on status ID 0 (on the test project, asking for "New" returned every Done ticket). Labels are now resolved to their IDs server-side against the project's cached status map (case-insensitive), comma-separated lists resolve token by token, and an unknown label returns an actionable error listing the project's valid statuses with their IDs. The server's magic values `done` / `not_done` (resolved by statusType) pass through untouched, as do numeric IDs.

## v2.3.2 — 2026-09-07

### Fixed

- **Silent truncation at 500 items on completeness fetches**: backups of projects larger than 500 tickets were silently truncated by the API's per-call limit — and the restore verification would compare 500 expected vs 500 found and report success while tickets had never been captured. All completeness paths (backup, restore verification, milestone list and progress, project_context) now request 10 000 items per call, overridable via `LEANTIME_MCP_FETCH_LIMIT` (no numeric clamp — admin-controlled like `LEANTIME_URL`; the 64 MB streaming cap is the backstop). A fetch returning exactly the limit produces an explicit warning in the backup result (CLI + MCP `warnings` field) and at restore verification. `leantime_list_tickets` stays capped at 500 — its result goes into the LLM context, the cap protects the context window — and now returns `{tickets, note}` with a "refine filters" note when the cap is hit instead of a silently-truncated array.

## v2.3.1 — 2026-09-07

### Changed

- **Dry-run agent guidance in tool descriptions (three-tier policy)**: mutation tools now instruct agents on when to validate first — execute directly when every value was explicitly given or resolves unambiguously ("passe #535 en Terminé" → one status, write and report); dry-run and confirm when the agent interpreted the request or chose values itself ("configure ce projet pour du dev agile" → show the diff/proposal first); always dry-run bulk batches (per-item preview, explicit approval). `leantime_create_ticket`, `leantime_update_ticket`, `leantime_create_milestone`, `leantime_update_milestone`, `leantime_bulk_create_tickets`, `leantime_bulk_update_tickets`; `leantime_log_time` stays guidance-free by design. A regression test pins the guidance strings.

## v2.3.0 — 2026-09-07

### Added

- **`dryRun: true` on mutation tools**: `leantime_create_ticket`, `leantime_update_ticket`, `leantime_create_milestone`, `leantime_update_milestone`, `leantime_bulk_create_tickets`, `leantime_bulk_update_tickets` and `leantime_log_time` accept `dryRun: true` — every validation runs (assignment, editorId existence, value constraints) and a verdict is returned instead of mutating. Updates resolve `from → to` values against the current entity (one read), with status labels and a warning when a field already holds the target value; bulk tools return per-item previews (payload builders extracted so the dry-run and write paths share the same code); `log_time` dry-runs entirely locally and accumulates all errors. A failed validation is `valid: false` with the errors — not an MCP error. Delete tools are unchanged: their `confirm` gate already is a dry-run.

## v2.2.0 — 2026-09-07

### Added

- **`leantime_project_context`** (42nd tool): the full picture of a project in a single call — project info and progress, health counters (blocked / overdue / unassigned / open), current-or-upcoming sprint (explicit `status` discriminator, `daysRemaining` vs `daysUntilStart`), milestones with weighted progress computed in memory, ticket summary by status and type, and recently modified items. Response capped under 4 KB (`generatedAt` up front, milestones max 15, names truncated at 40 chars) — designed as the agent's first call, replacing 5-6 round-trips. Milestone grouping reads both `milestoneid` and `milestoneId` spellings (see v2.1.0 restore).

### Fixed

- **Milestone progress with unestimated tickets**: storypoints of `0` now fall back to the default effort of 3.0 — a milestone whose tickets carry no estimates no longer reports 0% forever (`leantime_get_milestone_progress` and the new composite tool).
- **`leantime_get_current_sprint` annotations**: `idempotentHint` is now `true`. Per the MCP spec the hint describes side effects, not response stability — a read-only call is idempotent even when its result changes over time. The internal `readonly_volatile` preset is retired.

## v2.1.0 — 2026-09-07

### Added

- **Restore**: `leantmcp restore <file> [--confirm]` — rebuilds a backup into a NEW project (does not merge into existing data). Topological sort (parents before subtasks), ID remapping (milestones, sprints, tickets, comments), interactive status resolution (label match → statusType fallback → prompt with project name/ID), v3.7.3 comment crash recovery, post-restore verification. 13 unit tests + live-tested with 279-ticket Vision backup (208 subtasks, 156 milestone refs, 5 sprints — all cross-references remapped correctly, 0 failures).

## v2.0.0 — 2026-09-07

Complete rewrite in Rust (v1.x was TypeScript/Deno, now on the `frozen-legacy-ts` branch). The keyring, credentials and harness configs carry over unchanged — the v2 binary reads them as-is, making v2.0.0 a drop-in replacement. See [Migrating from v1.x](README.md#migrating-from-v1x).

### Added

- **Backup & recovery**: `leantmcp backup [--project ID] [--full] [--list]` CLI command and the `leantime_backup_project` MCP tool (41st tool) — dump a project to a timestamped JSON file (milestones, tickets, sprints; `--full` adds per-ticket comments). Files stored in `~/.config/leantime/backups/` (mode 0600). The MCP tool response is a summary only (path + counts), not the data — agents can trigger it cheaply before bulk modifications.

- **Tool management**: `leantmcp tools list|enable|disable <tool|group>` — hide tools from agents entirely (zero context-window cost), per instance profile. Groups are first-class: `all` (41), `destructive` (delete_*/bulk_*, 7 tools), `readonly` (list/get/find/backup/my_tasks, 23 tools), `write` (create/update/add/log, 11 tools). Disabled tools are hidden from `tools/list` but calling one returns an actionable error with the enable instruction. State stored in `~/.config/leantime/instances/<name>/tools.json` (mode 0600).

- **MCP tool annotations**: all 41 tools carry MCP spec annotations (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`) in their `tools/list` entries. Read-only tools → readOnly+idempotent; destructive → destructive+idempotent; write → neither; `get_current_sprint` → readOnly without idempotent (result changes with time). False values omitted from the wire (absent = false per spec).

- **Global `--instance` flag**: `leantmcp <command> --instance PROFILE` on any subcommand — the CLI-native way to target a keyring profile, replacing the `LEANTIME_INSTANCE=…` env prefix for interactive use.

- **Universal harness setup**: `leantmcp setup <opencode|claude-code|claude-desktop|cursor|codex> [--scope global|project] [--instance PROFILE] [--name SERVER]`. Project-scoped configs (`./opencode.json`, `./.mcp.json`, `./.cursor/mcp.json`, `.codex/config.toml`) are bare-command with no secrets — designed to be committed to Git. `--instance PROFILE` pins a keyring profile via `LEANTIME_INSTANCE` in the config's env block. `--name SERVER` (default `leantime`) enables multiple instances side by side.

- **MCP protocol negotiation**: supports revisions `2024-11-05` and `2025-06-18`, echoes the client's requested version when known (per spec), falls back to the oldest supported otherwise.

- **41 MCP tools** covering projects, clients, tickets, subtasks, milestones, sprints, comments, time tracking, bulk operations and backup.

### Changed (intentional divergences from v1.x)

- `leantime_log_time` rejects entries over 24 hours (a timesheet line targets ONE date — beyond 24h is impossible data, typically a hallucinated value; v1.x accepted any positive number)
- The destructive-operation confirmation prompt normalizes a double-space template artifact from the v1.x TypeScript (cosmetic, no behavioral difference)
- `leantime_get_ticket_types` now requires `projectId` (aligns with the Leantime API)
- New `setup` syntax replaces `setup global`/`setup project` (see Universal harness setup above)

### Fixed

- Server crash (panic) on Unicode whitespace in nested-list indentation — the child-line slicer assumed ASCII bytes and could cut inside a multi-byte character. Indentation is now counted and sliced in characters; pinned by 3 golden-corpus cases (NBSP, mixed, ideographic space).
- `leantmcp doctor` now honors `LEANTIME_URL`/`LEANTIME_API_KEY` env overrides for its live validation (previously validated the keyring's active instance only, breaking e2e flows targeting another instance). Keyring gaps are downgraded to warnings when env credentials fully provide the run.
- `leantmcp tools enable all` now clears stale entries (renamed tools, manual edits) from the disabled list.
- Nested tokio runtime panic on `key test`/`key rotate` — handlers are now async, single runtime.
- Blank line on stdin no longer terminates the MCP server; malformed JSON gets `-32700`; requests over 10 MB rejected with `-32600`.
- RPC error `data` field now carries its ` — ` separator (was glued to the message).
- Rate-limit exhaustion error includes `(waited ~Ns per retry)` clause.
- `find_projects` de-mangles ids (`id-modified` → plain id).
- `list_timesheets` extends `dateTo` to `23:59:59` (bare dates excluded same-day entries).
- `get_current_sprint` computed from sprint dates (was delegating to the session-based API, unavailable to API keys).
- 64 MB response cap enforced while streaming (chunk loop), including chunked bodies without content-length.
- `mask_key` and `key rotate` username prefix are UTF-8 safe (char-based, not byte-index slicing).

### Security

- Instance names validated (`^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`, no `..`) at every resolution point — kills the path-traversal class via `instance add` or `LEANTIME_INSTANCE`
- All keyring and harness files created directly with mode 0600 via `OpenOptions` (no 0644 write-then-chmod window — including the opencode fallback that can hold a plaintext key); keyring directory chain tightened to 0700
- DoS caps on server-controlled inputs: Retry-After ≤ 60s, HTTP responses ≤ 64 MB (streaming), markdown input ≤ 1 MB, list nesting ≤ 32, stdin lines ≤ 10 MB (rejection policy)
- Plain `http://` to a non-local host warns at `url set` and server startup
- Plaintext API key in `opencode.json` is a `[DEPRECATED]` fallback with the exact migration path documented
- `Cargo.lock` committed (reproducible builds, auditable deps); `reqwest` uses rustls (no system OpenSSL); `unsafe_code = "forbid"`; MSRV 1.88 declared and verified by a dedicated CI job

### Tests

114 tests across 12 suites (parallel-safe — env-mutating tests hold locks), plus:
- 73-case golden corpus for the Markdown converter (byte-for-byte stable output, regenerated via `scripts/generate-golden-corpus.ts`)
- Exhaustive e2e suite (`tests/e2e_local.rs`, 8 ordered sections against a real dockerized Leantime at 10 req/min)
- Read-only e2e (`tests/e2e_readonly.rs`, opt-in via env)
- Binary-level smoke (`tests/e2e/run.sh`, 7 checks)

CI runs on Linux, Windows and macOS with `fmt --check`, `clippy -D warnings`, and `--locked` builds throughout.

---

## v1.x (TypeScript/Deno)

History for v1.x releases (v1.4.0 through v1.9.1) is preserved on the [`frozen-legacy-ts`](https://github.com/4lador/leantime-mcp/tree/frozen-legacy-ts) branch. That branch is end-of-life and will not receive updates or security fixes.
