use serde_json::json;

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
    let (active_url, _) = effective_credentials();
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

    // Global opencode config (real location + legacy warn)
    results.extend(opencode_config_checks());

    results
}

/// Run the `leantmcp doctor` health check: keyring files, permissions,
/// harness configs and live key validation.
pub async fn run_doctor() {
    let mut results = local_checks();

    // Live key validation (network) — kept out of local_checks so the local
    // audit stays unit-testable without a server.
    let (active_url, active_key) = effective_credentials();
    if let (Some(url), Some(key)) = (&active_url, &active_key) {
        let mut c = LeantimeClient::new(url, key);
        match c.call("users.getAll", json!({})).await {
            Ok(r) => {
                let count = r.as_array().map(|a| a.len()).unwrap_or(0);
                results.push((
                    "key validation".into(),
                    "ok".into(),
                    format!("valid — {} users", count),
                ));
            }
            Err(e) => results.push(("key validation".into(), "fail".into(), e.to_string())),
        }
    }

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
