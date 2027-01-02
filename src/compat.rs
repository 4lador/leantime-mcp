//! SPEC-023 — capability handling for non-admin roles and Leantime versions.
//!
//! Principles (locked in SPEC-023):
//! - The Leantime **version never routes**: it is a diagnostic only
//!   (`api.config.getSystemInfo` → `doctor`). Unknown → `None`, nothing changes.
//! - The key **role never routes**: `users.getAssignableRoles` is diagnostic
//!   only (and `denied_message` names the missing right). A capability is
//!   never blocked by a role pre-check (custom roles, per-DB grants).
//! - The **response decides**: `-32601` (method gate) and `-32001` (permission
//!   refusal) drive capability fallbacks / graceful degradation, memoized per
//!   process for company-wide capabilities only. A project-scoped refusal is
//!   never memoized globally (another project may succeed).
//! - Unknown instances are handled by construction: a future version gating a
//!   method yields `-32001`/`-32601` → fallback or actionable message.

use serde_json::{json, Value};
use std::fmt;

use crate::client::{ApiError, LeantimeClient, Refusal};

/// Capability vocabulary (SPEC-023): every decision the connector makes about
/// what the current instance/key allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cap {
    /// Validation / candidate list for `editorId` (assignment).
    UsersOfProject,
    /// `leantime_list_users` — the global roster (Administrator page).
    UsersGlobal,
    /// `leantime_list_clients` + `clientId` of `create_project`.
    ClientsList,
    /// `create_project`, CLI `restore`.
    ProjectCreate,
    /// `update_project`.
    ProjectEdit,
    /// `leantime_list_timesheets` (company-wide report, `timesheets.manage`).
    AllTimesheets,
    /// `doctor` / `key test` / `key rotate` / preflight `restore`.
    HealthProbe,
}

/// Whether a capability's requirement is project access (membership) or a
/// company-wide role permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The key must be allowed on the project (`projects.view` + membership).
    Project,
    /// A company-wide role permission.
    Global,
}

impl Cap {
    /// Scope of the capability's requirement.
    pub fn scope(self) -> Scope {
        match self {
            Cap::UsersOfProject => Scope::Project,
            _ => Scope::Global,
        }
    }

    /// Human label used in permission-denied messages.
    pub fn action_label(self) -> &'static str {
        match self {
            Cap::UsersOfProject => "list a project's users",
            Cap::UsersGlobal => "list all users",
            Cap::ClientsList => "list clients",
            Cap::ProjectCreate => "create a project",
            Cap::ProjectEdit => "edit a project",
            Cap::AllTimesheets => "list everyone's timesheets",
            Cap::HealthProbe => "check the instance",
        }
    }

    /// Lowest built-in role that carries the permission (diagnostic wording).
    pub fn required_role(self) -> Option<&'static str> {
        match self {
            Cap::UsersGlobal | Cap::ClientsList => Some("Administrator"),
            Cap::ProjectCreate | Cap::ProjectEdit | Cap::AllTimesheets => Some("Company Manager"),
            Cap::UsersOfProject | Cap::HealthProbe => None,
        }
    }

    /// Alternative the message points at, when one exists.
    pub fn workaround(self) -> Option<&'static str> {
        match self {
            Cap::UsersGlobal => Some(
                "Use leantime_list_users(projectId) or leantime_list_project_users(projectId) to list a project's users for assignment.",
            ),
            Cap::ClientsList => Some(
                "The connector derives clients from the projects the key can see.",
            ),
            Cap::AllTimesheets => Some(
                "With the Editor role only your own time is readable; logging time on a ticket still works.",
            ),
            _ => None,
        }
    }
}

/// Enrich a `-32001` permission refusal with the missing right, the required
/// role and the alternative — never the secret. Other errors are returned
/// verbatim.
pub fn denied_message(cap: Cap, err: &ApiError) -> String {
    let base = err.to_string();
    if !err.is_permission_denied() {
        return base;
    }
    let mut msg = format!("{base} — permission denied: {}", cap.action_label());
    match cap.required_role() {
        Some(role) => msg.push_str(&format!(
            " requires the {role} role (or higher) on this Leantime instance."
        )),
        None => msg.push('.'),
    }
    if cap.scope() == Scope::Project {
        msg.push_str(
            " The API key must also be allowed on the project — tick it in Company Settings → API Keys, or make the project visible to everyone in the workspace.",
        );
    }
    if let Some(alt) = cap.workaround() {
        msg.push(' ');
        msg.push_str(alt);
    }
    msg
}

// ---------------------------------------------------------------------------
// Version — diagnostic only (never routes)
// ---------------------------------------------------------------------------

/// A Leantime version (`major.minor.patch`), parsed tolerantly. Used for the
/// `doctor` display only — never for a capability decision (SPEC-023).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    /// Major component.
    pub major: u64,
    /// Minor component.
    pub minor: u64,
    /// Patch component (0 when absent).
    pub patch: u64,
}

impl Version {
    /// Parse `3.19.1`, `v3.9.0`, `3.18`, or a pre-release suffix. Anything
    /// without a numeric leading triple → `None`.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let s = s
            .strip_prefix('v')
            .or_else(|| s.strip_prefix('V'))
            .unwrap_or(s);
        let core = s
            .split(|c: char| !(c.is_ascii_digit() || c == '.'))
            .next()?;
        let nums: Vec<u64> = core
            .split('.')
            .filter(|p| !p.is_empty())
            .map(|p| p.parse::<u64>().ok())
            .collect::<Option<Vec<_>>>()?;
        if nums.is_empty() || nums.len() > 3 {
            return None;
        }
        Some(Version {
            major: nums[0],
            minor: nums.get(1).copied().unwrap_or(0),
            patch: nums.get(2).copied().unwrap_or(0),
        })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Extract the version from a `api.config.getSystemInfo` result
/// (`{"version": "3.19.1", "enabledPlugins": [...]}`).
pub fn parse_system_info_version(v: &Value) -> Option<Version> {
    v.get("version")
        .and_then(Value::as_str)
        .and_then(Version::parse)
}

// ---------------------------------------------------------------------------
// Role — diagnostic only (never routes)
// ---------------------------------------------------------------------------

/// The key's own role as reported by `users.getAssignableRoles` (the highest
/// level in the map: "the roles the current user may assign — their own role
/// and below").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleInfo {
    /// Level key (built-in roles: 5..50; custom roles: 100+).
    pub level: i64,
    /// Role name (`Company Manager`, `Editor`, or a custom role name).
    pub name: String,
}

/// Parse `users.getAssignableRoles` (`{level: name}` map, or an ordered array
/// of names). Highest level = the key's own role.
pub fn parse_assignable_roles(v: &Value) -> Option<RoleInfo> {
    match v {
        Value::Object(map) => {
            let mut best: Option<RoleInfo> = None;
            for (k, val) in map {
                let Ok(level) = k.trim().parse::<i64>() else {
                    continue;
                };
                let name = val
                    .as_str()
                    .or_else(|| val.get("name").and_then(Value::as_str))
                    .unwrap_or("");
                if name.is_empty() {
                    continue;
                }
                if best.as_ref().map(|b| level > b.level).unwrap_or(true) {
                    best = Some(RoleInfo {
                        level,
                        name: name.to_string(),
                    });
                }
            }
            best
        }
        Value::Array(arr) => {
            let mut last: Option<RoleInfo> = None;
            for (i, val) in arr.iter().enumerate() {
                let name = val
                    .as_str()
                    .or_else(|| val.get("name").and_then(Value::as_str))
                    .unwrap_or("");
                if name.is_empty() {
                    continue;
                }
                last = Some(RoleInfo {
                    level: i as i64,
                    name: name.to_string(),
                });
            }
            last
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Users for `editorId` validation (SPEC-023)
// ---------------------------------------------------------------------------

/// Result of a users lookup for assignment validation.
#[derive(Debug, Clone)]
pub struct ValidationUsers {
    /// Verified `(id, name)` candidates. `None` = the key cannot obtain a
    /// list: validation degrades (accept the `editorId` + warning) — never
    /// blocks a write the key is otherwise allowed to make.
    pub users: Option<Vec<(String, String)>>,
    /// Warning to surface when `users` is `None`.
    pub warning: Option<String>,
}

const UNVERIFIED_WARNING: &str = "editorId not verified — this API key's role cannot list users (or the project is not in its project list). The write continues; make sure the editorId is right.";

/// Simplified `(id, name)` pairs from user rows (global roster shape and
/// project-team shape share id/firstname/lastname; `name` is a tolerated
/// fallback).
pub fn users_simplified(users: &[Value]) -> Vec<(String, String)> {
    users
        .iter()
        .map(|u| {
            let id = u
                .get("id")
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_default();
            let name = format!(
                "{} {}",
                u.get("firstname").and_then(Value::as_str).unwrap_or(""),
                u.get("lastname").and_then(Value::as_str).unwrap_or("")
            )
            .trim()
            .to_string();
            let name = if name.is_empty() {
                u.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            } else {
                name
            };
            (id, name)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Instance pipeline (health probe, version, role)
// ---------------------------------------------------------------------------

/// Result of [`health_probe`].
#[derive(Debug, Clone)]
pub struct InstanceInfo {
    /// Leantime version when `api.config.getSystemInfo` answered; `None` when
    /// the probe had to fall back to a plain read (old instance / role gate).
    pub version: Option<Version>,
    /// `Projects.getAll` answer when the fallback was used (reused by the
    /// `doctor` capability report to avoid a second low-rate-limit call);
    /// `None` when `getSystemInfo` answered directly.
    pub projects: Option<Value>,
}

/// Health probe used by `doctor`, `key test`, `key rotate` verification and
/// the `restore` preflight. Tries `api.config.getSystemInfo` (version +
/// reachability); on a method/permission refusal falls back to
/// `Projects.getAll` — a read every role can perform. A network/HTTP/auth
/// failure still surfaces as an error (key invalid / instance unreachable).
pub async fn health_probe(c: &mut LeantimeClient) -> Result<InstanceInfo, ApiError> {
    match c.call("api.config.getSystemInfo", json!({})).await {
        Ok(v) => {
            let version = parse_system_info_version(&v);
            c.publish_version(version);
            Ok(InstanceInfo {
                version,
                projects: None,
            })
        }
        Err(e)
            if matches!(
                e.refusal(),
                Some(Refusal::MethodUnavailable | Refusal::PermissionDenied)
            ) =>
        {
            match c.call("Projects.getAll", json!({})).await {
                Ok(projects) => {
                    c.publish_version(None);
                    Ok(InstanceInfo {
                        version: None,
                        projects: Some(projects),
                    })
                }
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(e),
    }
}

impl LeantimeClient {
    /// Publish the version probe result into the client cache (diagnostic).
    pub(crate) fn publish_version(&mut self, version: Option<Version>) {
        self.version_cache = version;
        self.version_checked = true;
    }

    /// SPEC-023 diagnostic: the instance's Leantime version (one call per
    /// process, never fatal, never routes anything).
    pub async fn leantime_version(&mut self) -> Option<Version> {
        if self.version_checked {
            return self.version_cache;
        }
        self.version_checked = true;
        if let Ok(v) = self.call("api.config.getSystemInfo", json!({})).await {
            self.version_cache = parse_system_info_version(&v);
        }
        self.version_cache
    }

    /// SPEC-023 diagnostic: the key's own role (one call per process,
    /// best-effort — `users.getAssignableRoles` is permission-free).
    pub async fn key_role(&mut self) -> Option<RoleInfo> {
        if self.role_checked {
            return self.role_cache.clone();
        }
        self.role_checked = true;
        if let Ok(v) = self.call("users.getAssignableRoles", json!({})).await {
            self.role_cache = parse_assignable_roles(&v);
        }
        self.role_cache.clone()
    }

    /// Has a company-wide capability already been observed as refused in this
    /// process? (Project-scoped refusals are never memoized.)
    pub fn capability_denied(&self, cap: Cap) -> bool {
        self.capability_denials.contains(&cap)
    }

    /// Memoize a company-wide capability refusal for this process.
    pub fn mark_capability_denied(&mut self, cap: Cap) {
        self.capability_denials.insert(cap);
    }

    /// Users used to validate an `editorId` (SPEC-023).
    ///
    /// Primary is the historical global roster (`users.getAll`, cached 5 min)
    /// — the path every pre-3.19 instance answers to any role. On a `-32001`
    /// permission refusal (Leantime ≥ 3.19 non-admin keys), the refusal is
    /// memoized and the lookup falls back to the project's own users
    /// (`projects.getUsersAssignedToProject`, a project-scoped read that
    /// Editor/Company Manager still hold). If no list is obtainable, the
    /// result is `users: None` + a warning: callers degrade instead of
    /// blocking the write.
    pub async fn validation_users(
        &mut self,
        project_id: Option<&str>,
    ) -> Result<ValidationUsers, ApiError> {
        if !self.capability_denied(Cap::UsersGlobal) {
            match self.get_users().await {
                Ok(users) => {
                    return Ok(ValidationUsers {
                        users: Some(users_simplified(&users)),
                        warning: None,
                    })
                }
                Err(e) if e.is_permission_denied() => {
                    self.mark_capability_denied(Cap::UsersGlobal);
                }
                Err(e) => return Err(e),
            }
        }
        self.project_users_result(project_id).await
    }

    /// Same as [`validation_users`] for handlers that know the ticket /
    /// milestone id but not its project yet: when the global roster is denied
    /// the entity is read to resolve its `projectId` before the project-scoped
    /// fallback. (Only fires on the fallback path — the historical flow sends
    /// no extra read.)
    pub async fn validation_users_for_ticket(
        &mut self,
        ticket_id: &str,
        project_hint: Option<&str>,
    ) -> Result<ValidationUsers, ApiError> {
        if !self.capability_denied(Cap::UsersGlobal) {
            match self.get_users().await {
                Ok(users) => {
                    return Ok(ValidationUsers {
                        users: Some(users_simplified(&users)),
                        warning: None,
                    })
                }
                Err(e) if e.is_permission_denied() => {
                    self.mark_capability_denied(Cap::UsersGlobal);
                }
                Err(e) => return Err(e),
            }
        }
        let mut project_id: Option<String> = project_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if project_id.is_none() {
            match self
                .call("tickets.getTicket", json!({"id": ticket_id}))
                .await
            {
                Ok(t) => {
                    project_id = t.get("projectId").and_then(|v| match v {
                        Value::String(s) => Some(s.clone()),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    });
                }
                Err(e) => return Err(e),
            }
        }
        self.project_users_result(project_id.as_deref()).await
    }

    async fn project_users_result(
        &mut self,
        project_id: Option<&str>,
    ) -> Result<ValidationUsers, ApiError> {
        let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(ValidationUsers {
                users: None,
                warning: Some(UNVERIFIED_WARNING.to_string()),
            });
        };
        match self
            .call(
                "projects.getUsersAssignedToProject",
                json!({"projectId": pid}),
            )
            .await
        {
            Ok(Value::Array(arr)) => Ok(ValidationUsers {
                users: Some(users_simplified(&arr)),
                warning: None,
            }),
            // Boolean/null/object: the project is unreadable or the instance
            // answered a soft error — degrade with a warning, don't block.
            Ok(_) => Ok(ValidationUsers {
                users: None,
                warning: Some(UNVERIFIED_WARNING.to_string()),
            }),
            Err(e)
                if matches!(
                    e.refusal(),
                    Some(Refusal::PermissionDenied | Refusal::MethodUnavailable)
                ) =>
            {
                Ok(ValidationUsers {
                    users: None,
                    warning: Some(format!("{UNVERIFIED_WARNING} ({e})")),
                })
            }
            Err(e) => Err(e),
        }
    }
}
