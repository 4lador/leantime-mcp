//! Harness setup — writes MCP server configs for the common harnesses.
//!
//! Two families:
//! - opencode (global/project): keyring-first — URL and key are persisted in
//!   the 0600 keyring, the config only holds `{file:...}` pointers (no
//!   plaintext secret ever lands in a config).
//! - claude-code / claude-desktop / cursor / codex / hermes: a BARE COMMAND
//!   with no environment block. The binary resolves credentials from the
//!   keyring (~/.config/leantime/) at startup, so no secret ever lands in
//!   a config. Hermes specifics: YAML config (a live user config is never
//!   rewritten — the block is printed for manual insertion instead), and
//!   `hermes mcp add` does its own safe merge when available.

use std::io::{BufRead, Write};
use std::path::PathBuf;

use serde_json::{json, Value};

use crate::config;

/// Outcome of a `setup <harness>` command.
pub struct HarnessResult {
    /// Whether the operation succeeded.
    pub ok: bool,
    /// Human-readable outcome (paths written, or the error).
    pub message: String,
}

impl HarnessResult {
    fn ok(message: impl Into<String>) -> Self {
        Self {
            ok: true,
            message: message.into(),
        }
    }
    fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            message: message.into(),
        }
    }
}

/// Absolute path of the leantmcp executable.
pub fn server_command() -> String {
    std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "leantmcp".to_string())
}

// ---------------------------------------------------------------- input

fn prompt(line: &str) -> String {
    print!("{line}");
    let _ = std::io::stdout().flush();
    let mut buf = String::new();
    let _ = std::io::stdin().lock().read_line(&mut buf);
    buf.trim().to_string()
}

fn prompt_hidden(line: &str) -> String {
    eprint!("{line}");
    let _ = std::io::stderr().flush();
    rpassword::read_password()
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Make sure the keyring exists, prompting (or reading env) for what's missing.
/// Write failures are surfaced, not swallowed — a keyring that "succeeded"
/// without persisting would only explode later, at server startup.
pub fn ensure_keyring() -> HarnessResult {
    let mut problems: Vec<String> = Vec::new();
    if config::read_url().is_none() {
        let url = std::env::var("LEANTIME_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| prompt("Leantime instance URL: "));
        if url.is_empty() {
            problems.push("LEANTIME_URL".into());
        } else if let Err(e) = config::write_url(&url) {
            problems.push(format!("could not store the URL ({})", e));
        }
    }
    if config::read_key().is_none() {
        let key = std::env::var("LEANTIME_API_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| prompt_hidden("API key (input hidden): "));
        if key.is_empty() {
            problems.push("LEANTIME_API_KEY".into());
        } else if let Err(e) = config::write_key(&key) {
            problems.push(format!("could not store the key ({})", e));
        }
    }
    if !problems.is_empty() {
        return HarnessResult::err(format!(
            "Keyring setup failed: {} — run 'leantmcp url set' / 'leantmcp key set' to diagnose.",
            problems.join(" and ")
        ));
    }
    HarnessResult::ok(String::new())
}

// ---------------------------------------------------------------- paths

/// OS-specific `claude_desktop_config.json` path.
pub fn claude_desktop_config_path() -> PathBuf {
    if cfg!(target_os = "macos") {
        config::home_dir().join("Library/Application Support/Claude/claude_desktop_config.json")
    } else if cfg!(target_os = "windows") {
        config::home_dir().join("AppData/Roaming/Claude/claude_desktop_config.json")
    } else {
        config::home_dir().join(".config/Claude/claude_desktop_config.json")
    }
}

/// `~/.cursor/mcp.json`.
pub fn cursor_config_path() -> PathBuf {
    config::home_dir().join(".cursor/mcp.json")
}

/// `~/.codex/config.toml` on every OS (Windows: `%USERPROFILE%\.codex\config.toml`).
/// `CODEX_HOME` relocates the home — the Codex CLI honours it too (its
/// `find_codex_home` requires the directory to exist; we only resolve).
pub fn codex_config_path() -> PathBuf {
    match non_empty_env("CODEX_HOME") {
        Some(home) => PathBuf::from(home).join("config.toml"),
        None => config::home_dir().join(".codex/config.toml"),
    }
}

/// Hermes Agent config — per documented locations (hermes-agent.ai, "Where
/// Hermes reads it from"): `~/.hermes/config.yaml` on macOS/Linux/WSL2,
/// `%LOCALAPPDATA%\hermes\config.yaml` on NATIVE Windows; `HERMES_HOME`
/// overrides everywhere. SPEC-019: ≤ 2.10.4 always returned `~/.hermes/…`,
/// which native Windows Hermes never reads (file written, `hermes mcp list`
/// empty — reproduced on the SPEC-017 test machine).
pub fn hermes_config_path() -> PathBuf {
    if let Some(home) = non_empty_env("HERMES_HOME") {
        return PathBuf::from(home).join("config.yaml");
    }
    if cfg!(target_os = "windows") {
        // LOCALAPPDATA is standard in every real Windows session; the
        // home-relative fallback is purely defensive.
        return match non_empty_env("LOCALAPPDATA") {
            Some(local) => PathBuf::from(local).join("hermes/config.yaml"),
            None => config::home_dir().join("AppData/Local/hermes/config.yaml"),
        };
    }
    config::home_dir().join(".hermes/config.yaml")
}

/// `~/.config/opencode/opencode.json` — on EVERY OS, Windows included
/// (opencode.ai/docs/config: `~/.config/opencode/opencode.json` heads the
/// precedence chain; Windows: `%USERPROFILE%\.config\opencode\`;
/// `XDG_CONFIG_HOME` is honoured by opencode itself). The home `~/.opencode/`
/// folder is a PROJECT-level location (agents/, commands/, plugins/) — it is
/// NOT part of opencode's global lookup. SPEC-019: ≤ 2.10.4 wrote there, so
/// opencode never saw the server (stray files warn — `opencode_legacy_note`).
pub fn opencode_global_path() -> PathBuf {
    if let Some(xdg) = non_empty_env("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg).join("opencode/opencode.json");
    }
    config::home_dir().join(".config/opencode/opencode.json")
}

/// `./opencode.json` (current directory).
pub fn opencode_project_path() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("opencode.json")
}

/// Env var set to a non-empty value (empty-string states happen on Windows).
fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// SPEC-019: ≤ 2.10.4 wrote the opencode global config to
/// `~/.opencode/opencode.json` — a path opencode has never read. Warn-only:
/// never deleted, never merged silently.
fn opencode_legacy_note() -> Option<String> {
    let legacy = config::home_dir().join(".opencode/opencode.json");
    if legacy != opencode_global_path() && legacy.exists() {
        return Some(format!(
            "\n! Note: found a config at {} — written by leantime-mcp ≤ 2.10.4, but opencode never reads it there (global configs live in ~/.config/opencode/). Check it and delete it.",
            legacy.display()
        ));
    }
    None
}

/// SPEC-019: on native Windows, ≤ 2.10.4 wrote `~/.hermes/config.yaml` —
/// native Hermes only reads `%LOCALAPPDATA%\hermes\`. Warn-only.
fn hermes_legacy_note() -> Option<String> {
    let legacy = config::home_dir().join(".hermes/config.yaml");
    if legacy != hermes_config_path() && legacy.exists() {
        return Some(format!(
            "\n! Note: found a config at {} — written by leantime-mcp ≤ 2.10.4, but this Hermes install never reads it there (native Windows reads %LOCALAPPDATA%\\hermes\\). Check it and delete it.",
            legacy.display()
        ));
    }
    None
}

// ---------------------------------------------------------------- writers

fn read_json(path: &std::path::Path) -> Value {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}))
}

/// Write a file with mode 0600 from the first byte (no 0644 window —
/// harness configs are private too). Belt-and-braces chmod enforces 0600
/// even on pre-existing files. (Shared implementation in config.)
fn write_private_file(path: &std::path::Path, content: &str) -> std::io::Result<()> {
    config::write_private_file(path, content)
}

fn write_json_0600(path: &std::path::Path, v: &Value) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    write_private_file(path, &(serde_json::to_string_pretty(v).unwrap() + "\n"))
}

/// Merge `mcpServers.<name> = { command, env? }` into a JSON config (bare
/// command — the binary resolves credentials from the keyring at startup).
/// Writes are 0600 from the first byte (shared private-file helper).
pub fn write_mcp_json(
    path: &std::path::Path,
    name: &str,
    command: &str,
    env: &[(&str, &str)],
) -> HarnessResult {
    let mut config = read_json(path);
    if !config.is_object() {
        return HarnessResult::err(format!(
            "{} exists but is not a JSON object — inspect it manually.",
            path.display()
        ));
    }
    let servers = config
        .as_object_mut()
        .unwrap()
        .entry("mcpServers")
        .or_insert_with(|| json!({}));
    if !servers.is_object() {
        return HarnessResult::err(format!(
            "{} has a non-object 'mcpServers' — inspect it manually.",
            path.display()
        ));
    }
    let mut entry = json!({ "command": command });
    if !env.is_empty() {
        let env_map: serde_json::Map<String, Value> =
            env.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
        entry["env"] = Value::Object(env_map);
    }
    servers.as_object_mut().unwrap().insert(name.into(), entry);
    if write_json_0600(path, &config).is_err() {
        return HarnessResult::err(format!("Could not write {}", path.display()));
    }
    HarnessResult::ok(format!(
        "Written to {} — bare command, no secrets (the binary reads ~/.config/leantime/ itself).",
        path.display()
    ))
}

/// Append `[mcp_servers.<name>]` to a TOML config (idempotent-guarded).
pub fn append_codex_toml(
    path: &std::path::Path,
    name: &str,
    command: &str,
    env: &[(&str, &str)],
) -> HarnessResult {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let section = format!("[mcp_servers.{name}]");
    if existing.contains(&section) {
        return HarnessResult::ok(format!(
            "{} already has a {section} section — left untouched. Remove it first to regenerate.",
            path.display()
        ));
    }
    if let Some(dir) = path.parent() {
        if std::fs::create_dir_all(dir).is_err() {
            return HarnessResult::err(format!("Could not create {}", dir.display()));
        }
    }
    let mut out = existing.clone();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&format!(
        "\n{section}\ncommand = {}\n",
        serde_json::to_string(command).unwrap() // JSON string escaping is valid TOML
    ));
    if !env.is_empty() {
        out.push_str(&format!("\n[mcp_servers.{name}.env]\n"));
        for (k, v) in env {
            out.push_str(&format!("{k} = {}\n", serde_json::to_string(v).unwrap()));
        }
    }
    if write_private_file(path, &out).is_err() {
        return HarnessResult::err(format!("Could not write {}", path.display()));
    }
    HarnessResult::ok(format!(
        "Appended {section} to {} — bare command, no secrets.",
        path.display()
    ))
}

// ---------------------------------------------------------------- hermes

/// YAML-escape a scalar for embedding as a double-quoted value.
fn yaml_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Setup for Hermes Agent (`~/.hermes/config.yaml`, global only). Safety
/// first: a config that ALREADY exists is never rewritten (live user YAML
/// with comments and formatting would be destroyed by a naive dump) — the
/// exact block is printed for manual insertion, alongside the
/// `hermes mcp add` equivalent which performs its own safe merge. A
/// MISSING file gets a minimal valid config written directly. Bare
/// command only — the binary resolves credentials from the keyring at
/// startup, so no secret ever lands in the file.
pub fn setup_hermes(server_name: &str, pinned: &Option<String>) -> HarnessResult {
    let path = hermes_config_path();
    let existing = std::fs::read_to_string(&path);

    match existing {
        Err(_) => {
            // No config yet — write a minimal valid one (0600).
            let mut out = String::from("mcp_servers:\n");
            out.push_str(&format!("  {server_name}:\n"));
            out.push_str(&format!("    command: {}\n", yaml_quote(&server_command())));
            out.push_str("    args:\n      - serve\n");
            if let Some(profile) = pinned {
                out.push_str("    env:\n");
                out.push_str(&format!(
                    "      LEANTIME_INSTANCE: {}\n",
                    yaml_quote(profile)
                ));
            }
            if let Some(dir) = path.parent() {
                if std::fs::create_dir_all(dir).is_err() {
                    return HarnessResult::err(format!("Could not create {}", dir.display()));
                }
            }
            if write_private_file(&path, &out).is_err() {
                return HarnessResult::err(format!("Could not write {}", path.display()));
            }
            let mut message = format!(
                "Written to {} — bare command, no secrets (the binary reads the keyring itself). Start a new Hermes session or run /reload mcp.",
                path.display()
            );
            if let Some(note) = hermes_legacy_note() {
                message.push_str(&note);
            }
            HarnessResult::ok(message)
        }
        Ok(content) => {
            // Idempotence guard: an existing entry for this server is left
            // untouched, whoever wrote it (us or hermes mcp add).
            let entry_key = format!("  {server_name}:");
            if content.lines().any(|l| l.trim_end() == entry_key) {
                let mut result = HarnessResult::ok(format!(
                    "{} already declares a '{server_name}' server — left untouched. Start a new session or run /reload mcp to pick it up.",
                    path.display()
                ));
                if let Some(note) = hermes_legacy_note() {
                    result.message.push_str(&note);
                }
                return result;
            }
            // Existing file without the entry: never rewrite live user YAML
            // (comments and formatting would be lost) — print the block for
            // manual insertion instead, with the official merge command
            // alongside.
            let mut block = format!("  {server_name}:\n");
            block.push_str(&format!(
                "    command: {}\n    args:\n      - serve\n",
                yaml_quote(&server_command())
            ));
            if let Some(profile) = pinned {
                block.push_str("    env:\n");
                block.push_str(&format!(
                    "      LEANTIME_INSTANCE: {}\n",
                    yaml_quote(profile)
                ));
            }
            let cmd = format!(
                "hermes mcp add {server_name} --command {} --args serve",
                server_command()
            );
            let mut result = HarnessResult::ok(format!(
                "{} exists but was not written (live user configs must not be rewritten).\n\nInsert under 'mcp_servers:' in {}:\n\n{block}\nOr let Hermes merge it safely:\n  {cmd}\nThen verify: hermes mcp test {server_name}",
                path.display(),
                path.display()
            ));
            if let Some(note) = hermes_legacy_note() {
                result.message.push_str(&note);
            }
            result
        }
    }
}

// ---------------------------------------------------------------- opencode

/// Setup for opencode (global or project scope). Without `--instance`,
/// resolves URL and key (env > keyring > prompt), persists both in the
/// keyring (0600) and writes only `{file:...}` pointers — no secret ever
/// lands in the config. With `--instance PROFILE`, emits a bare command +
/// `LEANTIME_INSTANCE` env: the binary resolves the pinned keyring profile
/// at startup.
pub fn setup_opencode(global: bool, server_name: &str, pinned: &Option<String>) -> HarnessResult {
    if let Some(profile) = pinned {
        // Pinned-instance form: bare command + env (no key material involved).
        let path = if global {
            opencode_global_path()
        } else {
            opencode_project_path()
        };
        let mut existing = read_json(&path);
        if !existing.is_object() {
            return HarnessResult::err(format!(
                "{} exists but is not a JSON object — inspect it manually.",
                path.display()
            ));
        }
        let mcp = existing
            .as_object_mut()
            .unwrap()
            .entry("mcp")
            .or_insert_with(|| json!({}));
        if !mcp.is_object() {
            return HarnessResult::err(format!(
                "{} has a non-object 'mcp' — inspect it manually.",
                path.display()
            ));
        }
        mcp.as_object_mut().unwrap().insert(
            server_name.into(),
            json!({
                "type": "local",
                "command": [server_command()],
                "environment": { "LEANTIME_INSTANCE": profile }
            }),
        );
        if write_json_0600(&path, &existing).is_err() {
            return HarnessResult::err(format!("Could not write {}", path.display()));
        }
        let mut result = HarnessResult::ok(format!(
            "Written to {} — server {server_name:?} pinned to keyring instance {profile:?}, no secrets.",
            path.display()
        ));
        if let Some(note) = opencode_legacy_note() {
            result.message.push_str(&note);
        }
        return result;
    }

    // Gather URL and key (env > prompt > existing keyring).
    let mut url = std::env::var("LEANTIME_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_default();
    let mut api_key = std::env::var("LEANTIME_API_KEY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_default();

    if url.is_empty() {
        if let Some(stored) = config::read_url() {
            url = stored;
        } else {
            url = prompt("Leantime instance URL: ");
        }
    }
    if api_key.is_empty() && config::read_key().is_none() {
        api_key = prompt_hidden("API Key (input hidden): ");
    }
    if url.is_empty() || (api_key.is_empty() && config::read_key().is_none()) {
        return HarnessResult::err("Leantime URL and API key are required.");
    }
    let url = url.trim_end_matches('/').to_string();

    // The URL becomes the single source of truth in the keyring;
    // the config only gets a {file:...} pointer.
    if config::write_url(&url).is_err() {
        return HarnessResult::err("Could not write the instance URL to the keyring.");
    }

    // Keyring-first: whatever setup resolved for the key (env > prompt >
    // existing keyring) is persisted in the 0600 keyring before any config
    // is written. The config only ever holds a {file:...} pointer — no
    // plaintext fallback. A different key supplied via env replaces the
    // stored one (what setup resolves is what it persists).
    let mut key_note = String::new();
    if !api_key.is_empty() {
        let stored_key = config::read_key();
        if stored_key.as_deref() != Some(api_key.as_str()) {
            if let Err(e) = config::write_key(&api_key) {
                return HarnessResult::err(format!(
                    "Could not write the API key to the keyring ({}).",
                    e
                ));
            }
            key_note = if stored_key.is_some() {
                format!(
                    "\n✓ API key replaced in the keyring ({}).",
                    config::mask_key(&api_key)
                )
            } else {
                format!(
                    "\n✓ API key stored in the keyring ({}).",
                    config::mask_key(&api_key)
                )
            };
        }
    }

    // Pointers resolve through the ACTIVE instance (created above by write_url).
    let inst = config::active_instance();
    let key_value = format!(
        "{{file:{}}}",
        config::secret_path(inst.as_deref()).display()
    );
    let url_value = format!(
        "{{file:{}}}",
        config::instance_url_path(inst.as_deref()).display()
    );

    let path = if global {
        opencode_global_path()
    } else {
        opencode_project_path()
    };
    let mut existing = read_json(&path);
    if !existing.is_object() {
        return HarnessResult::err(format!(
            "{} exists but is not a JSON object — inspect it manually.",
            path.display()
        ));
    }
    let mcp = existing
        .as_object_mut()
        .unwrap()
        .entry("mcp")
        .or_insert_with(|| json!({}));
    if !mcp.is_object() {
        return HarnessResult::err(format!(
            "{} has a non-object 'mcp' — inspect it manually.",
            path.display()
        ));
    }
    mcp.as_object_mut().unwrap().insert(
        server_name.into(),
        json!({
            "type": "local",
            "command": [server_command()],
            "environment": {
                "LEANTIME_URL": url_value,
                "LEANTIME_API_KEY": key_value,
            }
        }),
    );
    if write_json_0600(&path, &existing).is_err() {
        return HarnessResult::err(format!("Could not write {}", path.display()));
    }

    let mut message = format!(
        "Written to {} — keyring-first: config holds only {{file:}} pointers, no secret.",
        path.display()
    );
    message.push_str(&key_note);

    if let Some(note) = opencode_legacy_note() {
        message.push_str(&note);
    }
    HarnessResult::ok(message)
}

// ---------------------------------------------------------------- entry

/// Options accepted by every `setup <harness>` invocation.
#[derive(Default)]
pub struct SetupOptions<'a> {
    /// `--scope global|project` (None = harness default).
    pub scope: Option<&'a str>,
    /// `--instance PROFILE`: pin a keyring profile via `LEANTIME_INSTANCE`.
    pub instance: Option<&'a str>,
    /// `--name SERVER`: config key for the server (default: leantime).
    pub name: Option<&'a str>,
}

/// Server names become config keys — keep them conservative identifiers.
fn validate_server_name(name: &str) -> Result<(), String> {
    let n = name.chars().count();
    if n == 0 || n > 64 {
        return Err(format!(
            "Invalid server name {name:?}: must be 1-64 characters"
        ));
    }
    let ok = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "Invalid server name {name:?}: allowed characters are letters, digits, '-' and '_'"
        ))
    }
}

/// Resolve `--instance` into a validated existing keyring profile.
fn resolve_instance(instance: Option<&str>) -> Result<Option<String>, String> {
    match instance {
        None => Ok(None),
        Some(name) => {
            config::validate_instance_name(name)?;
            let names = config::instance_names();
            if !names.contains(&name.to_string()) {
                return Err(format!(
                    "Instance profile {name:?} not found. Available: {}",
                    names.join(", ")
                ));
            }
            Ok(Some(name.to_string()))
        }
    }
}

/// Dispatch a `setup <harness>` command.
pub fn setup_harness(harness: &str, opts: &SetupOptions<'_>) -> HarnessResult {
    // Common validation and derived values.
    let server_name = match opts.name {
        None => "leantime".to_string(),
        Some(n) => match validate_server_name(n) {
            Ok(()) => n.to_string(),
            Err(e) => return HarnessResult::err(e),
        },
    };
    let pinned = match resolve_instance(opts.instance) {
        Ok(p) => p,
        Err(e) => return HarnessResult::err(e),
    };
    // With --instance, every harness gets a bare command + LEANTIME_INSTANCE
    // env block — the binary resolves the keyring profile at startup.
    let env: Vec<(String, String)> = pinned
        .as_ref()
        .map(|p| vec![("LEANTIME_INSTANCE".to_string(), p.clone())])
        .unwrap_or_default();
    let env_ref: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();

    match harness {
        "opencode" => {
            let scope = opts.scope.unwrap_or("global");
            setup_opencode(scope == "global", &server_name, &pinned)
        }
        "claude-code" => {
            // Project scope by default (.mcp.json in cwd) — the committed, shared form.
            if opts.scope == Some("global") {
                return HarnessResult::ok(format!(
                    "User-scoped Claude Code servers are managed by the claude CLI itself. Run:\n  claude mcp add {name} --scope user -- {cmd}",
                    name = server_name,
                    cmd = server_command()
                ));
            }
            let path = std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(".mcp.json");
            let r = write_mcp_json(&path, &server_name, &server_command(), &env_ref);
            HarnessResult {
                ok: r.ok,
                message: format!(
                    "{}\nFor a user-scoped server instead, run:\n  claude mcp add {name} --scope user -- {cmd}",
                    r.message,
                    name = server_name,
                    cmd = server_command()
                ),
            }
        }
        "claude-desktop" => {
            if opts.scope == Some("project") {
                return HarnessResult::err(
                    "Claude Desktop has no project scope — it is a GUI app with a single global config.",
                );
            }
            if pinned.is_none() {
                let keyring = ensure_keyring();
                if !keyring.ok {
                    return keyring;
                }
            }
            write_mcp_json(
                &claude_desktop_config_path(),
                &server_name,
                &server_command(),
                &env_ref,
            )
        }
        "cursor" => {
            let path = match opts.scope.unwrap_or("global") {
                "project" => std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .join(".cursor")
                    .join("mcp.json"),
                _ => cursor_config_path(),
            };
            if pinned.is_none() {
                let keyring = ensure_keyring();
                if !keyring.ok {
                    return keyring;
                }
            }
            write_mcp_json(&path, &server_name, &server_command(), &env_ref)
        }
        "codex" => {
            let path = match opts.scope.unwrap_or("global") {
                "project" => std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .join(".codex")
                    .join("config.toml"),
                _ => codex_config_path(),
            };
            if pinned.is_none() {
                let keyring = ensure_keyring();
                if !keyring.ok {
                    return keyring;
                }
            }
            append_codex_toml(&path, &server_name, &server_command(), &env_ref)
        }
        "hermes" => {
            if opts.scope == Some("project") {
                return HarnessResult::err(
                    "Hermes has no project scope — ~/.hermes/config.yaml is global (per-profile via 'hermes -p').",
                );
            }
            if pinned.is_none() {
                let keyring = ensure_keyring();
                if !keyring.ok {
                    return keyring;
                }
            }
            setup_hermes(&server_name, &pinned)
        }
        other => HarnessResult::err(format!("Unknown harness: {other}")),
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    /// HOME is process-global — serialize every test that overrides it.
    /// Both HOME and USERPROFILE are overridden: on Windows,
    /// `config::home_dir()` reads USERPROFILE FIRST, so a HOME-only
    /// sandbox would silently let `setup hermes` write the REAL user's
    /// config. SPEC-019: the harness paths now also read env overrides —
    /// `HERMES_HOME` is pointed INTO the sandbox (it wins over
    /// LOCALAPPDATA, so native Windows stays hermetic) and
    /// `XDG_CONFIG_HOME`/`CODEX_HOME` are cleared, or `opencode_global_path()`
    /// /`codex_config_path()` would escape the sandbox on runners that
    /// export XDG_CONFIG_HOME.
    static HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct SandboxedHome {
        old_home: Option<std::ffi::OsString>,
        old_userprofile: Option<std::ffi::OsString>,
        old_hermes_home: Option<std::ffi::OsString>,
        old_xdg_config: Option<std::ffi::OsString>,
        old_codex_home: Option<std::ffi::OsString>,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl SandboxedHome {
        fn new(tag: &str) -> Self {
            let guard = HOME_LOCK.lock().unwrap();
            let old_home = std::env::var_os("HOME");
            let old_userprofile = std::env::var_os("USERPROFILE");
            let old_hermes_home = std::env::var_os("HERMES_HOME");
            let old_xdg_config = std::env::var_os("XDG_CONFIG_HOME");
            let old_codex_home = std::env::var_os("CODEX_HOME");
            let home = std::env::temp_dir().join(format!(
                "leantmcp-harness-test-{tag}-{}/",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(home.join(".hermes")).expect("sandbox .hermes dir");
            std::env::set_var("HOME", &home);
            std::env::set_var("USERPROFILE", &home);
            std::env::set_var("HERMES_HOME", &home);
            std::env::remove_var("XDG_CONFIG_HOME");
            std::env::remove_var("CODEX_HOME");
            Self {
                old_home,
                old_userprofile,
                old_hermes_home,
                old_xdg_config,
                old_codex_home,
                _guard: guard,
            }
        }
    }

    impl Drop for SandboxedHome {
        fn drop(&mut self) {
            if let Some(h) = &self.old_home {
                std::env::set_var("HOME", h);
            }
            if let Some(up) = &self.old_userprofile {
                std::env::set_var("USERPROFILE", up);
            }
            if let Some(h) = &self.old_hermes_home {
                std::env::set_var("HERMES_HOME", h);
            } else {
                std::env::remove_var("HERMES_HOME");
            }
            if let Some(x) = &self.old_xdg_config {
                std::env::set_var("XDG_CONFIG_HOME", x);
            } else {
                std::env::remove_var("XDG_CONFIG_HOME");
            }
            if let Some(c) = &self.old_codex_home {
                std::env::set_var("CODEX_HOME", c);
            } else {
                std::env::remove_var("CODEX_HOME");
            }
        }
    }

    #[test]
    fn hermes_absent_config_writes_minimal_bare_command() {
        let _home = SandboxedHome::new("fresh");
        let r = setup_hermes("leantime", &None);
        assert!(r.ok, "{}", r.message);
        let path = hermes_config_path();
        let content = std::fs::read_to_string(&path).expect("config written");
        assert_eq!(
            content,
            format!(
                "mcp_servers:\n  leantime:\n    command: {}\n    args:\n      - serve\n",
                yaml_quote(&server_command())
            ),
            "generated config must be the deterministic minimal bare command"
        );
        // SECURITY: no credential material may ever appear.
        assert!(!content.contains("lt_"), "no API key literal");
        assert!(!content.contains("LEANTIME_API"), "no API key variable");
        assert!(!content.contains("https://"), "no instance URL");
    }

    #[test]
    fn hermes_absent_config_with_pinned_instance_emits_profile_name_only() {
        let _home = SandboxedHome::new("pinned");
        let r = setup_hermes("leantime", &Some("staging".to_string()));
        assert!(r.ok, "{}", r.message);
        let content = std::fs::read_to_string(hermes_config_path()).expect("config written");
        assert!(
            content.contains("LEANTIME_INSTANCE: \"staging\""),
            "{}",
            content
        );
        // SECURITY: the env block carries the PROFILE NAME, never a secret.
        assert!(!content.contains("lt_"));
    }

    #[test]
    fn hermes_existing_config_is_never_rewritten() {
        let _home = SandboxedHome::new("existing");
        let path = hermes_config_path();
        let original =
            "# my comments must survive\nmcp_servers:\n  other-server:\n    command: foo\n";
        std::fs::write(&path, original).expect("seed existing config");

        let r = setup_hermes("leantime", &None);
        assert!(r.ok, "{}", r.message);
        assert!(
            r.message.contains("was not written"),
            "must not rewrite a live user config: {}",
            r.message
        );
        assert!(r.message.contains("hermes mcp add"), "{}", r.message);
        assert!(
            std::fs::read_to_string(&path).expect("read back") == original,
            "the user's file must be byte-identical"
        );
    }

    #[test]
    fn hermes_existing_entry_is_idempotent() {
        let _home = SandboxedHome::new("idempotent");
        let path = hermes_config_path();
        std::fs::write(
            &path,
            "mcp_servers:\n  leantime:\n    command: /some/leantmcp\n",
        )
        .expect("seed config");

        let r = setup_hermes("leantime", &None);
        assert!(r.ok, "{}", r.message);
        assert!(
            r.message.contains("already declares"),
            "must detect the existing entry: {}",
            r.message
        );
        // And no rewrite happened.
        assert!(
            std::fs::read_to_string(&path)
                .expect("read back")
                .contains("command: /some/leantmcp"),
            "original entry preserved"
        );
    }

    #[test]
    fn hermes_project_scope_is_rejected() {
        let _home = SandboxedHome::new("scope");
        let r = setup_harness(
            "hermes",
            &SetupOptions {
                scope: Some("project"),
                instance: None,
                name: None,
            },
        );
        assert!(!r.ok, "project scope must be rejected");
        assert!(r.message.contains("no project scope"), "{}", r.message);
    }

    /// G3 — yaml_quote must keep the generated YAML valid for hostile-ish
    /// real-world command paths: spaces (common install layouts), Windows
    /// backslashes, embedded quotes and colons (a bare colon would break
    /// the key: value mapping).
    #[test]
    fn hermes_command_path_with_spaces_and_backslashes_stays_quoted() {
        for p in [
            "/opt/My Tools/leantmcp",
            "C:\\Users\\me\\bin\\leantmcp.exe",
            "/weird\"quote\"/leantmcp",
            "/a:b/leantmcp",
        ] {
            let q = yaml_quote(p);
            assert!(q.starts_with('"') && q.ends_with('"'), "{p} → {q}");
            // The unquoted, escaped form must round-trip back to the input.
            let unescaped = q[1..q.len() - 1]
                .replace("\\\\", "\\")
                .replace("\\\"", "\"");
            assert_eq!(unescaped, p, "round-trip failed for {p}");
        }
    }

    #[test]
    fn hermes_custom_server_name_is_used_as_the_config_key() {
        let _home = SandboxedHome::new("custom-name");
        let r = setup_hermes("leantime-staging", &None);
        assert!(r.ok, "{}", r.message);
        let content = std::fs::read_to_string(hermes_config_path()).expect("config written");
        assert!(
            content.contains("  leantime-staging:\n"),
            "custom server name must be the config key: {content}"
        );
        assert!(
            !content.contains("  leantime:\n"),
            "default key must not appear"
        );
    }

    /// An unknown --instance profile must fail LOUDLY (resolve_instance
    /// validates against the keyring) — never silently generate a config
    /// pointing at a profile that does not exist.
    #[test]
    fn hermes_unknown_instance_profile_is_rejected() {
        let _home = SandboxedHome::new("unknown-profile");
        let r = setup_harness(
            "hermes",
            &SetupOptions {
                scope: None,
                instance: Some("no-such-profile"),
                name: None,
            },
        );
        assert!(!r.ok, "unknown profile must be rejected: {}", r.message);
        let msg = r.message.to_lowercase();
        assert!(
            msg.contains("not found") || msg.contains("not available"),
            "expected a profile-not-found error: {}",
            r.message
        );
    }
}
