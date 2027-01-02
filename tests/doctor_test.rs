//! SPEC-021 — `leantmcp doctor` local checks: real opencode config path
//! (`~/.config/opencode/opencode.json`, `XDG_CONFIG_HOME` honoured),
//! pointer/plaintext/bare/pinned classification, legacy stray config warning.

use std::path::PathBuf;

use leantmcp::config;
use leantmcp::doctor;
use leantmcp::harness;

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "leantmcp-doctor-test-{}-{}",
        tag,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn set_home(dir: &PathBuf) -> std::sync::MutexGuard<'static, ()> {
    let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("HOME", dir);
    #[cfg(windows)]
    if let Some(up) = dir.to_str() {
        std::env::set_var("USERPROFILE", up);
    }
    std::env::remove_var("LEANTIME_URL");
    std::env::remove_var("LEANTIME_API_KEY");
    std::env::remove_var("LEANTIME_INSTANCE");
    std::env::remove_var("XDG_CONFIG_HOME");
    std::env::remove_var("LEANTMCP_NO_UPDATE_CHECK");
    std::env::remove_var("LEANTMCP_CACHE_DIR");
    std::env::remove_var("LEANTMCP_UPDATE_API_URL");
    std::env::remove_var("LEANTMCP_UPDATE_DOWNLOAD_BASE");
    guard
}

fn row<'a>(checks: &'a [doctor::DoctorCheck], label: &str) -> &'a doctor::DoctorCheck {
    checks
        .iter()
        .find(|(l, _, _)| l == label)
        .unwrap_or_else(|| panic!("missing row {label:?} in {checks:?}"))
}

fn write_config(path: &std::path::Path, value: serde_json::Value) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, serde_json::to_string_pretty(&value).unwrap()).unwrap();
}

#[test]
fn doctor_finds_opencode_config_at_real_path() {
    let dir = scratch("real-path");
    let _guard = set_home(&dir);
    config::write_url("https://doctor.example").unwrap();
    config::write_key("lt_doctor_key").unwrap();
    let r = harness::setup_opencode(true, "leantime", &None);
    assert!(r.ok, "{}", r.message);

    let checks = doctor::local_checks();
    let (_, status, detail) = row(&checks, "global opencode config");
    assert_eq!(status, "ok", "{detail}");
    let expected = harness::opencode_global_path();
    assert_eq!(expected, dir.join(".config/opencode/opencode.json"));
    assert!(detail.contains(&expected.display().to_string()), "{detail}");
    assert!(detail.contains("key: pointer"), "{detail}");
    assert!(detail.contains("url: pointer"), "{detail}");
    assert!(!detail.contains(".opencode/opencode.json"), "{detail}");
    assert!(checks.iter().all(|(l, _, _)| l != "legacy opencode config"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn doctor_warns_on_plaintext_opencode_config() {
    let dir = scratch("plaintext");
    let _guard = set_home(&dir);
    write_config(
        &dir.join(".config/opencode/opencode.json"),
        serde_json::json!({
            "mcp": {
                "leantime": {
                    "type": "local",
                    "command": ["leantmcp"],
                    "environment": {
                        "LEANTIME_URL": "https://plain.example",
                        "LEANTIME_API_KEY": "lt_secret_literal"
                    }
                }
            }
        }),
    );

    let checks = doctor::local_checks();
    let (_, status, detail) = row(&checks, "global opencode config");
    assert_eq!(status, "warn", "{detail}");
    assert!(detail.contains("key: plaintext"), "{detail}");
    assert!(!detail.contains("lt_secret_literal"), "{detail}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn doctor_warns_when_opencode_config_missing() {
    let dir = scratch("missing");
    let _guard = set_home(&dir);
    let checks = doctor::local_checks();
    let (_, status, detail) = row(&checks, "global opencode config");
    assert_eq!(status, "warn", "{detail}");
    assert!(detail.contains("not found"), "{detail}");
    assert!(
        detail.contains(&harness::opencode_global_path().display().to_string()),
        "{detail}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn doctor_honours_xdg_config_home() {
    let dir = scratch("xdg");
    let _guard = set_home(&dir);
    let custom = dir.join("custom-xdg");
    std::env::set_var("XDG_CONFIG_HOME", &custom);
    config::write_url("https://xdg.example").unwrap();
    config::write_key("lt_xdg_key").unwrap();
    let r = harness::setup_opencode(true, "leantime", &None);
    assert!(r.ok, "{}", r.message);
    assert!(custom.join("opencode/opencode.json").exists());
    assert!(!dir.join(".config/opencode/opencode.json").exists());

    let checks = doctor::local_checks();
    let (_, status, detail) = row(&checks, "global opencode config");
    std::env::remove_var("XDG_CONFIG_HOME");
    assert_eq!(status, "ok", "{detail}");
    assert!(
        detail.contains(&custom.join("opencode/opencode.json").display().to_string()),
        "{detail}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn doctor_warns_about_legacy_stray_config() {
    let dir = scratch("legacy");
    let _guard = set_home(&dir);
    config::write_url("https://legacy-check.example").unwrap();
    config::write_key("lt_legacy_check_key").unwrap();
    assert!(harness::setup_opencode(true, "leantime", &None).ok);

    let legacy = dir.join(".opencode/opencode.json");
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(&legacy, "{}").unwrap();

    let checks = doctor::local_checks();
    let (_, status, detail) = row(&checks, "global opencode config");
    assert_eq!(status, "ok", "{detail}");
    assert!(
        detail.contains(
            &dir.join(".config/opencode/opencode.json")
                .display()
                .to_string()
        ),
        "{detail}"
    );
    let (_, status, detail) = row(&checks, "legacy opencode config");
    assert_eq!(status, "warn", "{detail}");
    assert!(detail.contains(&legacy.display().to_string()), "{detail}");
    assert!(detail.contains("never reads it there"), "{detail}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn doctor_bare_or_pinned_opencode_config_not_plaintext() {
    let dir = scratch("bare-pinned");
    let _guard = set_home(&dir);
    let path = dir.join(".config/opencode/opencode.json");

    write_config(
        &path,
        serde_json::json!({
            "mcp": { "leantime": { "type": "local", "command": ["leantmcp"] } }
        }),
    );
    let checks = doctor::local_checks();
    let (_, status, detail) = row(&checks, "global opencode config");
    assert_eq!(status, "ok", "{detail}");
    assert!(detail.contains("bare command"), "{detail}");
    assert!(!detail.contains("plaintext"), "{detail}");

    write_config(
        &path,
        serde_json::json!({
            "mcp": {
                "leantime": {
                    "type": "local",
                    "command": ["leantmcp"],
                    "environment": { "LEANTIME_INSTANCE": "prod" }
                }
            }
        }),
    );
    let checks = doctor::local_checks();
    let (_, status, detail) = row(&checks, "global opencode config");
    assert_eq!(status, "ok", "{detail}");
    assert!(detail.contains("pinned instance prod"), "{detail}");
    assert!(!detail.contains("plaintext"), "{detail}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn doctor_warns_when_server_entry_missing() {
    let dir = scratch("no-entry");
    let _guard = set_home(&dir);
    write_config(
        &dir.join(".config/opencode/opencode.json"),
        serde_json::json!({ "mcp": { "other": { "command": ["x"] } } }),
    );
    let checks = doctor::local_checks();
    let (_, status, detail) = row(&checks, "global opencode config");
    assert_eq!(status, "warn", "{detail}");
    assert!(detail.contains("no 'leantime' server entry"), "{detail}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn doctor_cli_reports_real_opencode_path() {
    let dir = scratch("cli");
    let _guard = set_home(&dir);
    let cfg_path = dir.join(".config/opencode/opencode.json");
    write_config(
        &cfg_path,
        serde_json::json!({
            "mcp": {
                "leantime": {
                    "type": "local",
                    "command": ["leantmcp"],
                    "environment": {
                        "LEANTIME_URL": "{file:/tmp/instance-url}",
                        "LEANTIME_API_KEY": "{file:/tmp/api-key}"
                    }
                }
            }
        }),
    );

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_leantmcp"))
        .arg("doctor")
        .env_remove("LEANTIME_URL")
        .env_remove("LEANTIME_API_KEY")
        .env_remove("LEANTIME_INSTANCE")
        .env_remove("XDG_CONFIG_HOME")
        .env("HOME", &dir)
        .env("LEANTMCP_NO_UPDATE_CHECK", "1")
        .output()
        .expect("spawn leantmcp doctor");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("global opencode config"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains(&cfg_path.display().to_string()),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("key: pointer"), "stdout: {stdout}");
    assert!(
        !stdout.contains(".opencode/opencode.json"),
        "stdout: {stdout}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn doctor_reports_auth_type_api_key_vs_personal_token() {
    let dir = scratch("auth-type");
    let _guard = set_home(&dir);
    config::write_url("https://auth.example").unwrap();
    config::write_key("lt_doctor_key").unwrap();

    let checks = doctor::local_checks();
    let (_, status, detail) = row(&checks, "auth type");
    assert_eq!(status, "ok", "{detail}");
    assert!(detail.contains("API key"), "{detail}");

    // SPEC-023: any non-`lt_` secret is a personal access token → Bearer.
    config::write_key("tok_personal_1234567890").unwrap();
    let checks = doctor::local_checks();
    let (_, status, detail) = row(&checks, "auth type");
    assert_eq!(status, "ok", "{detail}");
    assert!(detail.contains("Bearer"), "{detail}");
    assert!(!detail.contains("tok_"), "secret must never leak: {detail}");
    let _ = std::fs::remove_dir_all(&dir);
}
