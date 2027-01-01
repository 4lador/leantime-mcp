# Leantime compatibility

Which Leantime versions `leantmcp` is actually tested against — and what
"tested" means here.

## Tested versions

| Leantime image | Role in the matrix | Exercised by | Known version behavior |
| --- | --- | --- | --- |
| `3.7.3` | Oldest supported pin | CI job `local-e2e` (required) + `scripts/e2e-matrix.sh` | Legacy route `tickets.patch` (no `patchTicket`), array-wrapped `addTicket` id (`["42"]`), no `api.config.getSystemInfo` / `users.getAssignableRoles` (diagnostics fall back), no personal-token CLI (`Bearer` smoke skipped), pre-3.19 looser permissions |
| `3.13.2` | Modern pinned release | CI job `local-e2e-3-13-2` + `scripts/e2e-matrix.sh` | `@api` allowlist with `patchTicket` (negotiated route), bare ids, `getSystemInfo` + `getAssignableRoles` present, personal access tokens (`Authorization: Bearer`) accepted |
| `3.18.0` | Last pin before the permission alignment | `scripts/e2e-matrix.sh` only (not a pinned CI job) | Before "API methods follow their pages" (older, looser permission enforcement) |
| `3.19.1` | Permission-alignment boundary | CI job `local-e2e-3-19-1` (required) + `scripts/e2e-matrix.sh` | Page-aligned API permissions, non-admin role handling (Editor / Company Manager), `getSystemInfo` + `getAssignableRoles`, project created by a key is accessible to that key; `timesheets.getAll` does not treat a bare `dateFrom` as midnight (the connector sends full datetime bounds) |
| `:latest` | Drift canary (floating tag) | CI job `local-e2e-latest` + `scripts/e2e-matrix.sh` | Not a fixed version — whatever Leantime publishes last. A failure here is the early warning for the next API change |

The pins are bracketing the known API boundaries: `3.7.3` ↔ `3.13.2`
covers the `3.8`/`3.9` changes; `3.18.0` ↔ `3.19.1` covers the permission
alignment. Versions between the pins are not tested individually.

## What each run exercises

On every image above:

1. **Smoke** — `tests/e2e/run.sh` (real `leantmcp serve` binary over
   stdio: handshake, 43 tools, list projects, assignment enforcement,
   `doctor`).
2. **Exhaustive Owner e2e** — `tests/e2e_local.rs` (full tool surface,
   destructive gating, cleanup rails).
3. **Role e2e** — `tests/e2e_roles.rs` with Editor and Company Manager API
   keys: **strict** on Leantime ≥ 3.19 (`LEANTIME_E2E_STRICT_PERMS=1`),
   tolerant on older images where permissions were looser.
4. **Bearer smoke** — `tests/e2e/run.sh` with a personal access token minted
   inside the instance via `php bin/leantime auth:create-bearer-token`;
   skipped with a loud message on versions without that CLI (`3.7.3`).
5. **`doctor` live** — version, key role, capability report (in the smoke
   step).

Reproduce the whole matrix locally (pinned images, one compose project per
image, includes `3.18.0`):

```bash
bash scripts/e2e-matrix.sh
# or a subset:
E2E_IMAGES="3.19.1 latest" bash scripts/e2e-matrix.sh
```

CI runs the pinned jobs on every pull request and release; a release is not
cut unless `local-e2e`, `local-e2e-3-13-2` and `local-e2e-3-19-1` pass
(`release`/`publish` depend on them), and the floating `:latest` canary runs
alongside them. The authoritative list is
[`.github/workflows/ci.yml`](../.github/workflows/ci.yml) and
[`scripts/e2e-matrix.sh`](../scripts/e2e-matrix.sh).

## What is not tested

- **Older than 3.7.3** — untested and unsupported. Upgrade Leantime first.
- **Every release in between the pins** — the connector never branches on a
  version number: capabilities are discovered from the responses
  (`-32001` permission refusal → project-scoped fallback / graceful
  degradation with a warning; `-32601` → legacy route fallback), so an
  in-between version should work the same way, but it is not a tested
  guarantee.
- **Historical one-off**: Leantime `3.9.5` was validated once during
  SPEC-011 (2026-12-04, out-of-band) — not part of the recurring matrix.

## Known API boundaries (handled by the connector)

| Version | API behavior | Connector handling |
| --- | --- | --- |
| ≤ 3.7.3 | `addTicket` returns the wrapped id; `tickets.patchTicket` absent | Tolerant id parser (SPEC-012); `tickets.patch` legacy route (SPEC-011) |
| ≥ 3.8.0 | `addTicket` returns the bare id | Same tolerant id parser |
| ≥ 3.9.0 | `@api` allowlist — `tickets.patch` refused, `patchTicket` allowed | Negotiated patch route with per-process memo + self-heal (SPEC-011) |
| ≥ 3.19.0 | API method permissions follow the UI pages | Least-privilege first, capability fallbacks, actionable `-32001` messages, project-scoped validation, clients derived from projects, health probe (SPEC-023) — see [api-key.md](api-key.md) |

## Keeping this page honest

- A version is listed as **tested** only if a pinned CI job or
  `scripts/e2e-matrix.sh` runs it completely (smoke + exhaustive + role e2e).
- Adding or moving a CI pin means updating this page in the same change.
- `:latest` stays floating on purpose; do not write a fixed version number
  in its row — the CI drift log is the reference.
- The version and role shown by `leantmcp doctor` are diagnostics only;
  no capability decision is made from a version number.
