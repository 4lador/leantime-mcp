# Credentials, API keys and roles

`leantmcp` talks to Leantime with one stored secret. Leantime accepts two
kinds of secret, and they are easy to mix up — each only works with its own
HTTP header:

| | API key | Personal access token |
| --- | --- | --- |
| **Starts with** | `lt_…` | 40 random letters and numbers |
| **Header** | `x-api-key: lt_…` | `Authorization: Bearer …` |
| **Acts as** | its own API user, with the role and projects you give it | you, with your role and projects |
| **Where to create it** | **Company Settings → API Keys** (Administrators/Owners only) | **My Profile → Personal Access Tokens** (everyone) |
| **Best for** | shared automations, agents | your own assistant |

`leantmcp` detects the kind automatically (`lt_` → `x-api-key`, anything
else → `Authorization: Bearer`), and `leantmcp doctor` reports which one is
in use (`auth type`).

> A personal access token has **full access of your account**: it can do
> everything you can. That is convenient for an assistant running for you,
> and wrong for an unattended agent — use an API key with the lowest role
> for those.

## Which role should the API key have?

Leantime 3.19 aligned API permissions on the settings of the matching UI
pages ("API methods follow their pages"). The table below is what matters
for the 43 tools of `leantmcp`; on Leantime ≥ 3.19 the role requirements are
enforced by the instance (older versions were looser on some project
methods). The connector's runtime fallbacks and messages apply on every
version:

| Capability | Editor (20) | Company Manager (30) | Administrator (40) |
| --- | --- | --- | --- |
| Tickets, subtasks, milestones, sprints, comments, time logging, bulk, backup, project reads, `leantime_list_project_users` | ✅ | ✅ | ✅ |
| `leantime_create_project`, `leantime_update_project`, CLI `restore` | ❌ | ✅ | ✅ |
| `leantime_list_timesheets` (everyone's time) | ❌ | ✅ | ✅ |
| `leantime_list_users` — company roster (`users.getAll`) / project-scoped (`projectId` or a single visible project) | ❌ global · ✅ project | ❌ global · ✅ project | ✅ |
| `leantime_list_clients` (direct list — the connector falls back to deriving clients from visible projects for non-admins) | ❌ | ❌ | ✅ |
| API keys, company settings, plugins | ❌ | ❌ | ✅ (Owner for everything) |

A few things to know about the built-in roles (from Leantime's own docs):

- **Editor** can create, change and delete to-dos, milestones, goals, ideas,
  blueprints and docs, and log their own time. It cannot create projects.
- **Company Manager** = Editor + create/change/delete **projects**, manage
  project teams, invite people to their projects, see and manage everyone's
  timesheets, and edit or delete anyone's comments. That is **more than the
  MCP tools expose**: `leantmcp` has no tools that invite users, moderate
  comments or delete projects, so those extra rights are unused by design.
- `Administrator` also sees every project, manages all users and clients,
  installs plugins and changes company settings.
- Built-in role grants can be changed with the **Custom Roles** plugin
  (see below).

### Recommended setups

1. **Editor + create the project in Leantime (or with a second key)** — the
   safest default. The agent does ~40 of the 43 tools; a human creates
   projects. `create_project`, `update_project`, `restore` and
   `list_timesheets` answer with an actionable `-32001` permission message.
2. **Editor key + a second Company Manager key** used only when a project
   has to be created (or rotate roles manually). Keeps day-to-day work
   least-privilege.
3. **Custom Role (Editor + `projects.create`)** — if the agent must create
   projects autonomously and you want to stay narrower than Company Manager.
   Caveats, honestly:
   - **Custom Roles is a Marketplace plugin with its own license** — it is
     not built into Leantime; without it, this option does not exist.
   - The permission vocabulary has no "edit project metadata but not the
     team": granting `projects.edit` (needed for `update_project`) also
     grants project-team management.
   - `timesheets.manage` (needed for `leantime_list_timesheets`) also means
     everyone's time; skip it unless the all-users report is required.
   - Custom roles can be given to API keys and project teams like built-in
     roles — Leantime stores the grants per instance.
4. **Company Manager key alone** — the lowest *built-in* role that covers the
   whole tool surface. Accept that it also carries the extra rights above
   (invites, comment moderation, everyone's timesheets, project deletion).
   Reasonable for a single-operator instance; less strict for shared ones.

Never give an unattended agent an `Administrator` or `Owner` key: it can
create API keys, install plugins (server-side code) and change company
settings.

## Project scope

An API key can only see:

- the projects **ticked on the key** (Company Settings → API Keys), plus
- projects open to **everyone in your workspace** (project details →
  "Who can access this project?").

A **project created by the key itself** is immediately accessible to that
key (verified on Leantime 3.19.1 — no extra ticking needed). For existing
restricted projects, tick the project on the key or set the project's
visibility to "Everyone in this workspace".

A `-32001` refusal on a project means the key's role is too low **or** the
project is not visible to it. The connector's message tells you which:

```
Leantime RPC error [-32001]: You are not allowed to perform this action. — permission denied: edit a project requires the Company Manager role (or higher) on this Leantime instance. The API key must also be allowed on the project — tick it in Company Settings → API Keys, or make the project visible to everyone in the workspace.
```

For assignment, `leantime_list_users` is project-aware since v2.11.1: pass
`projectId` (or omit it when the key sees a single project) and it returns
that project's users — the valid `editorId` candidates — even for Editor /
Company Manager roles, where the company-wide roster (`users.getAll`) is
refused. With several visible projects and no `projectId`, it lists them so
the caller can choose; `leantime_list_project_users(projectId)` remains the
direct project-scoped call.

## Leantime versions

- **Leantime ≥ 3.19** enforces page-level permissions on `@api` methods (the
  reason this page exists).
- **Older Leantime** was looser on some methods (an Editor key could create
  projects) and stricter on none of the ones above.
- `leantmcp` does not branch on the version: version and role are
  **diagnostic only** (`leantmcp doctor` shows `Leantime 3.19.1`,
  `key role: …`, and a small capability report). Capabilities are discovered
  from the responses — a permission refusal (`-32001`) or a missing method
  (`-32601`) triggers a project-scoped fallback or a graceful degradation
  with a warning, never a guessed role check. The tested-version matrix is
  in [compatibility.md](compatibility.md).

### `leantmcp doctor`

```
✓ auth type: API key (x-api-key)
✓ key validation: valid — Leantime 3.19.1
✓ leantime version: 3.19.1
✓ key role: editor (level 20)
✓ key capabilities: users list: refused (role insufficient) (Administrator required) — leantime_list_users routes to project users · clients list: refused (role insufficient) — derived from projects · project users: allowed
```

A `warn` on a capability (`refused (role insufficient)`) is **not** a broken
key: the key is valid, the role simply does not include that page
permission. Tools that need it explain what to change; the tools that can
avoid it already use the least-privilege alternative. The role name comes
from the instance's role table (built-in role keys such as `editor` /
`manager`, or a custom role's name).
