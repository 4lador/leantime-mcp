use serde_json::{json, Value};

use crate::client::LeantimeClient;
use crate::config;
use crate::harness;

/// One row of the `leantmcp doctor` report: (label, status, detail)
/// where status is `"ok"`, `"warn"` or `"fail"`.
pub type DoctorCheck = (String, String, String);

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.trim().is_empty())
}

/// Effective credentials for the live validation (env override → active
/// keyring instance — same precedence as `serve`).
fn effective_credentials() -> (Option<String>, Option<String>) {
    let env_url = non_empty_env("LEANTIME_URL");
    let env_key = non_empty_env("LEANTIME_API_KEY");
    let active = config::active_instance();
    let url = env_url.or_else(|| active.as_deref().and_then(config::read_url_for));
    let key = env_key.or_else(|| active.as_deref().and_then(config::read_key_for));
    (url, key)
}

/// Audit the global opencode config at its real location
/// (`harness::opencode_global_path()`, `XDG_CONFIG_HOME` honoured) and warn
/// about a stray legacy file at `~/.opencode/opencode.json` (SPEC-019).
fn opencode_config_checks() -> Vec<DoctorCheck> {
    let mut out = Vec::new();
    let path = harness::opencode_global_path();

    if !path.exists() {
        out.push((
            "global opencode config".into(),
            "warn".into(),
            format!("not found at {}", path.display()),
        ));
    } else {
        let parsed = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
        match parsed {
            None => out.push((
                "global opencode config".into(),
                "warn".into(),
                format!("{} — unreadable or not valid JSON", path.display()),
            )),
            Some(cfg) => {
                let mode = config::file_mode(&path).unwrap_or_else(|| "acl".into());
                let env = cfg.pointer("/mcp/leantime/environment");
                let key = env
                    .and_then(|e| e.get("LEANTIME_API_KEY"))
                    .and_then(|v| v.as_str());
                let url = env
                    .and_then(|e| e.get("LEANTIME_URL"))
                    .and_then(|v| v.as_str());
                let instance = env
                    .and_then(|e| e.get("LEANTIME_INSTANCE"))
                    .and_then(|v| v.as_str());

                if key.is_none() && url.is_none() {
                    if let Some(profile) = instance {
                        out.push((
                            "global opencode config".into(),
                            "ok".into(),
                            format!(
                                "{} (mode {}) — pinned instance {}",
                                path.display(),
                                mode,
                                profile
                            ),
                        ));
                    } else if cfg.pointer("/mcp/leantime").is_some() {
                        out.push((
                            "global opencode config".into(),
                            "ok".into(),
                            format!(
                                "{} (mode {}) — bare command (credentials resolved from the keyring)",
                                path.display(),
                                mode
                            ),
                        ));
                    } else {
                        out.push((
                            "global opencode config".into(),
                            "warn".into(),
                            format!(
                                "{} (mode {}) — no 'leantime' server entry — run: leantmcp setup",
                                path.display(),
                                mode
                            ),
                        ));
                    }
                } else {
                    let kind = |v: Option<&str>| match v {
                        None => "absent",
                        Some(s) if s.starts_with("{file:") => "pointer",
                        Some(_) => "plaintext",
                    };
                    let all_pointers = key.map(|s| s.starts_with("{file:")).unwrap_or(true)
                        && url.map(|s| s.starts_with("{file:")).unwrap_or(true);
                    out.push((
                        "global opencode config".into(),
                        if all_pointers {
                            "ok".into()
                        } else {
                            "warn".into()
                        },
                        format!(
                            "{} (mode {}) — key: {}, url: {}",
                            path.display(),
                            mode,
                            kind(key),
                            kind(url)
                        ),
                    ));
                }
            }
        }
    }

    // SPEC-019 legacy path: warn-only, never audited as the active config.
    let legacy = config::home_dir().join(".opencode/opencode.json");
    if legacy != path && legacy.exists() {
        out.push((
            "legacy opencode config".into(),
            "warn".into(),
            format!(
                "{} — written by leantime-mcp ≤ 2.10.4; opencode never reads it there. Check it and delete it.",
                legacy.display()
            ),
        ));
    }

    out
}

/// Local-only health checks (keyring files, permissions, harness configs).
/// No network call — `run_doctor` layers the live key validation on top.
pub fn local_checks() -> Vec<DoctorCheck> {
    let mut results: Vec<DoctorCheck> = Vec::new();

    // Env overrides win over the keyring everywhere below (same semantics as
    // serve). When they fully provide credentials, keyring gaps are surfaced
    // as warnings instead of failures — an env-driven run (CI, e2e) must not
    // fail health checks for a keyring it deliberately doesn't use.
    let env_url = non_empty_env("LEANTIME_URL");
    let env_key = non_empty_env("LEANTIME_API_KEY");
    let env_complete = env_url.is_some() && env_key.is_some();
    let keyring_severity = |fail: &str| -> String {
        if env_complete {
            "warn".into()
        } else {
            fail.into()
        }
    };

    // Default instance (via the validated resolver — never a hand-rolled env read)
    let env_inst: Option<String> = std::env::var("LEANTIME_INSTANCE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let active = config::active_instance();
    let default = config::read_default_instance();
    let active_ref = active.as_ref().or(default.as_ref());

    match (&default, &active_ref) {
        (Some(d), Some(a)) => {
            let names = config::instance_names();
            if !names.contains(d) {
                results.push((
                    "default instance".into(),
                    keyring_severity("fail"),
                    format!("\"{}\" is default but doesn't exist", d),
                ));
            } else {
                // The marker tells the truth: only when the *validated* active
                // instance actually came from the env var.
                let via = if active.as_deref() == env_inst.as_deref() {
                    " (via LEANTIME_INSTANCE)"
                } else {
                    ""
                };
                results.push((
                    "default instance".into(),
                    "ok".into(),
                    format!("\"{}\"{}", a, via),
                ));
            }
        }
        (None, _) => {
            results.push((
                "default instance".into(),
                "warn".into(),
                "no default file — first `key set` or `url set` creates one".into(),
            ));
        }
        // (Some, None) is unreachable (active_ref falls back to default) but
        // the compiler cannot prove it.
        _ => {}
    }

    // Per-instance key health
    for name in config::instance_names() {
        let key_path = config::secret_path(Some(&name));
        if key_path.exists() {
            let mode = config::file_mode(&key_path);
            let mode_str = mode.clone().unwrap_or_else(|| "acl".into());
            let ok = mode.map(|m| m == "600").unwrap_or(true);
            results.push((
                format!("instance \"{}\" key", name),
                if ok { "ok".into() } else { "warn".into() },
                mode_str,
            ));
        } else {
            results.push((
                format!("instance \"{}\" key", name),
                keyring_severity("fail"),
                "missing".into(),
            ));
        }
    }

    // Key file (of the active instance)
    let key_path = config::secret_path(active_ref.map(String::as_str));
    if key_path.exists() {
        let mode = config::file_mode(&key_path);
        let mode_str = mode.clone().unwrap_or_else(|| "acl".into());
        let ok = mode.map(|m| m == "600").unwrap_or(true);
        results.push((
            "key file".into(),
            if ok { "ok".into() } else { "warn".into() },
            format!("{} ({})", key_path.display(), mode_str),
        ));
    } else {
        results.push((
            "key file".into(),
            keyring_severity("fail"),
            if env_complete {
                format!("{} missing (env overrides active)", key_path.display())
            } else {
                format!("{} missing — run: leantmcp key set", key_path.display())
            },
        ));
    }

    // Instance URL. Env overrides win (same semantics as serve) —
    // `LEANTIME_URL`/`LEANTIME_API_KEY` target a different instance than the
    // keyring's active profile, e.g. in CI and e2e runs.
    let (active_url, active_key) = effective_credentials();
    match &active_url {
        Some(url) => {
            let via = if env_url.is_some() { " (env)" } else { "" };
            results.push((
                "instance URL".into(),
                "ok".into(),
                format!("{}{}", url, via),
            ));
        }
        None => results.push(("instance URL".into(), "warn".into(), "not found".into())),
    }

    // Credential kind (SPEC-023): Leantime API keys are `lt_…` and travel in
    // `x-api-key`; any other stored secret is a personal access token sent as
    // `Authorization: Bearer`.
    match &active_key {
        Some(k) if k.starts_with("lt_") => results.push((
            "auth type".into(),
            "ok".into(),
            "API key (x-api-key)".into(),
        )),
        Some(_) => results.push((
            "auth type".into(),
            "ok".into(),
            "personal access token (Authorization: Bearer)".into(),
        )),
        None => results.push((
            "auth type".into(),
            "warn".into(),
            "no credentials configured".into(),
        )),
    }

    // Global opencode config (real location + legacy warn)
    results.extend(opencode_config_checks());

    results
}

/// Classify a read-only capability probe result for the `doctor` report.
fn probe_label(result: &Result<Value, crate::client::ApiError>, kind: &str) -> (String, bool) {
    // Returns (label, unexpected): `unexpected` true only for transport /
    // parse errors (not permission/method refusals — those are normal facts).
    match result {
        Ok(_) => (format!("{kind}: allowed"), false),
        Err(e) if e.is_permission_denied() => {
            (format!("{kind}: refused (role insufficient)"), false)
        }
        Err(e) if e.is_method_unavailable() => (format!("{kind}: unavailable"), false),
        Err(e) => (format!("{kind}: unknown ({})", e), true),
    }
}

/// Live (network) checks for `doctor` — key validity, Leantime version, key
/// role and a small read-only capability report (SPEC-023). Kept out of
/// `local_checks` so the local audit stays unit-testable offline. A
/// permission refusal is a `warn` (valid key, insufficient role), never a
/// `fail`.
pub async fn live_checks(url: &str, key: &str) -> Vec<DoctorCheck> {
    let mut results: Vec<DoctorCheck> = Vec::new();
    let mut c = LeantimeClient::new(url, key);

    let health = crate::compat::health_probe(&mut c).await;
    match &health {
        Ok(info) => results.push((
            "key validation".into(),
            "ok".into(),
            match info.version {
                Some(v) => format!("valid — Leantime {}", v),
                None => "valid".into(),
            },
        )),
        Err(e) if e.is_permission_denied() => results.push((
            "key validation".into(),
            "warn".into(),
            format!("key accepted, role insufficient for this check ({})", e),
        )),
        Err(e) => results.push(("key validation".into(), "fail".into(), e.to_string())),
    }

    if let Ok(info) = &health {
        results.push((
            "leantime version".into(),
            if info.version.is_some() { "ok" } else { "warn" }.into(),
            match info.version {
                Some(v) => v.to_string(),
                None => {
                    "unknown (api.config.getSystemInfo unavailable) — capability probing applies"
                        .into()
                }
            },
        ));

        // Role: best-effort diagnostic, never routes anything.
        match c.key_role().await {
            Some(r) => results.push((
                "key role".into(),
                "ok".into(),
                format!("{} (level {})", r.name, r.level),
            )),
            None => results.push((
                "key role".into(),
                "warn".into(),
                "unknown — users.getAssignableRoles unavailable or refused".into(),
            )),
        }

        // Small read-only capability report (SPEC-023).
        let mut parts: Vec<String> = Vec::new();
        let mut unexpected = false;
        let r_users = c.call("users.getAll", json!({})).await;
        let (label, unexp) = probe_label(&r_users, "users list");
        parts.push(match &r_users {
            Ok(_) => label,
            Err(e) if e.is_permission_denied() => format!(
                "{label} (Administrator required) — leantime_list_users routes to project users"
            ),
            Err(_) => label,
        });
        unexpected |= unexp;

        let r_clients = c.call("Clients.getAll", json!({})).await;
        let (label, unexp) = probe_label(&r_clients, "clients list");
        parts.push(match &r_clients {
            Ok(_) => label,
            Err(e) if e.is_permission_denied() || e.is_method_unavailable() => {
                format!("{label} — derived from projects")
            }
            Err(_) => label,
        });
        unexpected |= unexp;

        let r_projects = match &info.projects {
            // Reuse the health-probe fallback answer: one request less on old
            // instances (keeps `doctor` inside the default 10 req/min budget).
            Some(p) => Ok(p.clone()),
            None => c.call("Projects.getAll", json!({})).await,
        };
        match &r_projects {
            Ok(p) => {
                let pid = p
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(|x| x.get("id"))
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    });
                match pid.as_deref() {
                    None => parts.push("project users: unknown (no visible project)".into()),
                    Some(pid) => {
                        let r = c
                            .call(
                                "projects.getUsersAssignedToProject",
                                json!({"projectId": pid}),
                            )
                            .await;
                        let (label, unexp) = probe_label(&r, "project users");
                        parts.push(match &r {
                            Err(e) if e.is_permission_denied() => {
                                format!("{label} (project not accessible by this key)")
                            }
                            _ => label,
                        });
                        unexpected |= unexp;
                    }
                }
            }
            Err(e) => {
                unexpected = true;
                parts.push(format!("projects: unknown ({})", e));
            }
        }

        results.push((
            "key capabilities".into(),
            if unexpected { "warn" } else { "ok" }.into(),
            parts.join(" · "),
        ));
    }

    results
}

/// Run the `leantmcp doctor` health check: keyring files, permissions,
/// harness configs and live validation.
pub async fn run_doctor() {
    let mut results = local_checks();

    // Live checks (network) — kept out of local_checks so the local audit
    // stays unit-testable without a server.
    let (active_url, active_key) = effective_credentials();
    if let (Some(url), Some(key)) = (&active_url, &active_key) {
        results.extend(live_checks(url, key).await);
    }

    // SPEC-022: connector version check (forced, independent of the Leantime
    // credentials; never a `fail`, exit code unaffected).
    results.push(
        crate::update::update_row(
            crate::update::installed_version(),
            &crate::update::Endpoints::from_env(),
        )
        .await,
    );

    // Print
    let mut failed = false;
    for (label, status, detail) in &results {
        let icon = match status.as_str() {
            "ok" => "✓",
            "warn" => "!",
            _ => {
                failed = true;
                "✗"
            }
        };
        println!("{} {}: {}", icon, label, detail);
    }
    if failed {
        std::process::exit(1);
    }
}
