//! SPEC-022 — unit tests for the update check, cache, notice state, doctor
//! row, install-mode detection, checksum/replacement and the full explicit
//! update flow. Mockito-backed, hermetic (no real network, temp paths only).

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use mockito::Server;
use serde_json::json;

use leantmcp::compat::Version;
use leantmcp::update::{
    self, CacheState, Endpoints, InstallMode, NoticeState, UpdateError, UpdateOutcome,
};

fn v(major: u64, minor: u64, patch: u64) -> Version {
    Version {
        major,
        minor,
        patch,
    }
}

fn tmpdir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "leantmcp-update-test-{}-{}",
        tag,
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

async fn latest_mock(server: &mut Server, tag: &str) -> mockito::Mock {
    server
        .mock("GET", "/latest")
        .match_header(
            "user-agent",
            concat!("leantmcp/", env!("CARGO_PKG_VERSION")),
        )
        .match_header("accept", "application/vnd.github+json")
        .match_header("authorization", mockito::Matcher::Missing)
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(json!({ "tag_name": tag }).to_string())
        .create_async()
        .await
}

fn endpoints(server: &Server) -> Endpoints {
    Endpoints {
        latest_url: format!("{}/latest", server.url()),
        downloads_base: server.url(),
    }
}

// ---------------------------------------------------------------- parsing

#[test]
fn parse_release_tag_strict_stable_only() {
    assert_eq!(update::parse_release_tag("v2.11.0"), Some(v(2, 11, 0)));
    assert_eq!(update::parse_release_tag("2.11.0"), Some(v(2, 11, 0)));
    assert_eq!(update::parse_release_tag("  v2.10.7  "), Some(v(2, 10, 7)));
    for bad in [
        "v2.11.0-rc1",
        "2.11.0-beta.1",
        "v2.11",
        "v2",
        "latest",
        "",
        "vx.y.z",
        "v2.11.0.1",
        "v 2.11.0",
    ] {
        assert_eq!(
            update::parse_release_tag(bad),
            None,
            "tag {bad:?} must be rejected"
        );
    }
}

#[test]
fn asset_names_match_release_assets() {
    assert_eq!(
        update::asset_name("linux", "x86_64"),
        Some("leantmcp-linux-x86_64")
    );
    assert_eq!(
        update::asset_name("linux", "aarch64"),
        Some("leantmcp-linux-aarch64")
    );
    assert_eq!(
        update::asset_name("macos", "x86_64"),
        Some("leantmcp-darwin-x86_64")
    );
    assert_eq!(
        update::asset_name("macos", "aarch64"),
        Some("leantmcp-darwin-aarch64")
    );
    assert_eq!(
        update::asset_name("windows", "x86_64"),
        Some("leantmcp-windows-x86_64.exe")
    );
    assert_eq!(update::asset_name("sunos", "sparc"), None);
    assert_eq!(update::asset_name("linux", "riscv64"), None);
}

#[test]
fn checksum_helpers() {
    // Known SHA-256 of "abc".
    assert_eq!(
        update::sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let digest = update::sha256_hex(b"abc");
    assert_eq!(
        update::parse_sha256_file(&format!("{digest}  leantmcp-linux-x86_64\n")),
        Some(digest.clone())
    );
    assert_eq!(
        update::parse_sha256_file(&digest.to_uppercase()),
        Some(digest)
    );
    assert_eq!(update::parse_sha256_file(""), None);
    assert_eq!(update::parse_sha256_file("not-a-hash  file"), None);
    assert_eq!(update::parse_sha256_file(&"g".repeat(64)), None);
    assert_eq!(update::parse_sha256_file(&"a".repeat(63)), None);
}

// ---------------------------------------------------------------- fetch

#[tokio::test]
async fn fetch_latest_hits_the_api_without_credentials() {
    let mut server = Server::new_async().await;
    let m = latest_mock(&mut server, "v9.9.9").await;
    let ep = endpoints(&server);
    let latest = update::fetch_latest(Duration::from_secs(2), &ep)
        .await
        .expect("fetch");
    assert_eq!(latest.version, v(9, 9, 9));
    assert_eq!(latest.tag, "v9.9.9");
    m.assert();
}

#[tokio::test]
async fn fetch_latest_rejects_bad_http_json_and_unstable_tags() {
    for (status, body, needle) in [
        (500u16, "oops".to_string(), "HTTP 500"),
        (404, "".to_string(), "HTTP 404"),
        (200, "not json".to_string(), "invalid release JSON"),
        (200, "{}".to_string(), "no tag_name"),
        (
            200,
            json!({"tag_name": "v2.11.0-rc1"}).to_string(),
            "not a stable",
        ),
    ] {
        let mut server = Server::new_async().await;
        let _m = server
            .mock("GET", "/latest")
            .with_status(status as usize)
            .with_header("Content-Type", "application/json")
            .with_body(body)
            .create_async()
            .await;
        let ep = endpoints(&server);
        let err = update::fetch_latest(Duration::from_secs(2), &ep)
            .await
            .expect_err("must fail");
        assert!(err.contains(needle), "expected {needle:?} in {err:?}");
    }
}

#[tokio::test]
async fn fetch_latest_times_out_without_hanging() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hold = tokio::spawn(async move {
        if let Ok((_stream, _peer)) = listener.accept().await {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
    let ep = Endpoints {
        latest_url: format!("http://{addr}/latest"),
        downloads_base: "http://127.0.0.1".into(),
    };
    let started = std::time::Instant::now();
    let err = update::fetch_latest(Duration::from_millis(150), &ep)
        .await
        .expect_err("request must time out");
    assert!(err.contains("network error"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(1));
    hold.abort();
}

// ---------------------------------------------------------------- cache

#[tokio::test]
async fn fresh_cache_answers_with_zero_requests() {
    let mut server = Server::new_async().await;
    let never = server
        .mock("GET", mockito::Matcher::Any)
        .expect(0)
        .create_async()
        .await;
    let dir = tmpdir("fresh");
    let path = dir.join("update-check.json");
    update::write_cache(
        &path,
        &CacheState {
            checked_at: 1_000,
            latest: Some("2.11.0".into()),
        },
    )
    .unwrap();

    let ep = endpoints(&server);
    let out = update::check_with_cache(
        1_000 + 3600,
        false,
        Some(&path),
        &ep,
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(out.latest, Some(v(2, 11, 0)));
    assert!(!out.refreshed);
    assert_eq!(out.checked_at, 1_000);
    never.assert();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn stale_cache_makes_one_request_and_rewrites() {
    let mut server = Server::new_async().await;
    // Exactly 24h old exercises the TTL bound.
    let ttl = 24 * 60 * 60;
    let m = server
        .mock("GET", "/latest")
        .match_header(
            "user-agent",
            concat!("leantmcp/", env!("CARGO_PKG_VERSION")),
        )
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(json!({"tag_name": "v2.11.5"}).to_string())
        .expect(1)
        .create_async()
        .await;
    let dir = tmpdir("stale");
    let path = dir.join("update-check.json");
    update::write_cache(
        &path,
        &CacheState {
            checked_at: 1_000,
            latest: Some("2.10.7".into()),
        },
    )
    .unwrap();
    let ep = endpoints(&server);
    let now = 1_000 + ttl; // exactly 24h -> stale
    let out = update::check_with_cache(now, false, Some(&path), &ep, Duration::from_secs(2)).await;
    assert_eq!(out.latest, Some(v(2, 11, 5)));
    assert!(out.refreshed);
    assert_eq!(out.checked_at, now);
    let cached = update::read_cache(&path).expect("cache rewritten");
    assert_eq!(cached.checked_at, now);
    assert_eq!(cached.latest.as_deref(), Some("2.11.5"));
    m.assert();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn failed_check_is_stamped_and_not_retried_within_ttl() {
    let mut server = Server::new_async().await;
    let failing = server
        .mock("GET", "/latest")
        .with_status(500)
        .expect(1)
        .create_async()
        .await;
    let dir = tmpdir("fail-stamp");
    let path = dir.join("update-check.json");
    let ep = endpoints(&server);

    let first =
        update::check_with_cache(1_000, false, Some(&path), &ep, Duration::from_secs(2)).await;
    assert!(first.latest.is_none());
    assert!(first.refreshed);
    let cached = update::read_cache(&path).expect("failure is cached too");
    assert_eq!(cached.checked_at, 1_000);
    assert_eq!(cached.latest, None);

    let second =
        update::check_with_cache(2_000, false, Some(&path), &ep, Duration::from_secs(2)).await;
    assert!(second.latest.is_none());
    assert!(!second.refreshed);
    assert_eq!(second.checked_at, 1_000);
    failing.assert();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn corrupted_cache_is_stale_and_future_checked_at_is_fresh() {
    let mut server = Server::new_async().await;
    let m = latest_mock(&mut server, "v2.11.0").await;
    let dir = tmpdir("corrupt");
    let path = dir.join("update-check.json");
    fs::write(&path, b"{not json").unwrap();
    let ep = endpoints(&server);
    let out =
        update::check_with_cache(10_000, false, Some(&path), &ep, Duration::from_secs(2)).await;
    assert!(out.refreshed);
    assert_eq!(out.latest, Some(v(2, 11, 0)));
    m.assert();

    // Future checked_at counts as fresh (clock-skew safety).
    update::write_cache(
        &path,
        &CacheState {
            checked_at: 20_000_000,
            latest: Some("2.11.0".into()),
        },
    )
    .unwrap();
    let fresh =
        update::check_with_cache(10_000, false, Some(&path), &ep, Duration::from_secs(2)).await;
    assert!(!fresh.refreshed);
    assert_eq!(fresh.latest, Some(v(2, 11, 0)));
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn forced_check_ignores_fresh_cache_and_updates_it() {
    let mut server = Server::new_async().await;
    let m = latest_mock(&mut server, "v2.12.0").await;
    let dir = tmpdir("forced");
    let path = dir.join("update-check.json");
    update::write_cache(
        &path,
        &CacheState {
            checked_at: 1_000,
            latest: Some("2.11.0".into()),
        },
    )
    .unwrap();
    let ep = endpoints(&server);
    let out = update::check_with_cache(1_100, true, Some(&path), &ep, Duration::from_secs(2)).await;
    assert!(out.refreshed);
    assert_eq!(out.latest, Some(v(2, 12, 0)));
    assert_eq!(
        update::read_cache(&path).unwrap().latest.as_deref(),
        Some("2.12.0")
    );
    m.assert();
    let _ = fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------- notice

#[test]
fn notice_state_is_taken_once_per_process() {
    let mut state = NoticeState::default();
    state.arm(Some(v(2, 11, 0)));
    let text = state.take(v(2, 10, 7)).expect("notice");
    assert!(text.contains("[leantmcp] update available"), "{text}");
    assert!(text.contains("installed 2.10.7"), "{text}");
    assert!(text.contains("latest 2.11.0"), "{text}");
    assert!(text.contains("leantmcp update"), "{text}");
    assert!(state.is_shown());
    assert!(state.take(v(2, 10, 7)).is_none());
    state.arm(Some(v(9, 0, 0)));
    assert!(state.take(v(2, 10, 7)).is_none());
}

#[test]
fn notice_state_ignores_older_and_shows_later_armed_newer() {
    let mut state = NoticeState::default();
    state.arm(Some(v(2, 10, 7)));
    assert!(state.take(v(2, 10, 7)).is_none());
    assert!(!state.is_shown());
    state.arm(Some(v(2, 11, 0)));
    assert!(state.take(v(2, 10, 7)).is_some());
    let mut old = NoticeState::default();
    old.arm(Some(v(2, 0, 0)));
    assert!(old.take(v(2, 10, 7)).is_none());
    assert!(!old.is_shown());
}

#[test]
fn attach_notice_preserves_the_handler_block_and_is_error() {
    let mut result = json!({
        "content": [{ "type": "text", "text": "{\"ok\":true}" }],
        "isError": true
    });
    let block0 = result["content"][0].clone();
    update::attach_notice(&mut result, "[leantmcp] update available: note");
    assert_eq!(result["content"][0], block0);
    assert_eq!(result["content"].as_array().unwrap().len(), 2);
    assert_eq!(result["content"][1]["type"], json!("text"));
    assert_eq!(
        result["content"][1]["text"],
        json!("[leantmcp] update available: note")
    );
    assert_eq!(result["isError"], json!(true));

    let mut ok = json!({ "content": [{ "type": "text", "text": "{}" }] });
    update::attach_notice(&mut ok, "note");
    assert!(ok.get("isError").is_none());
    assert_eq!(ok["content"].as_array().unwrap().len(), 2);

    let mut empty = json!({});
    update::attach_notice(&mut empty, "note");
    assert_eq!(empty["content"][0]["text"], json!("note"));
}

#[test]
fn notifier_is_clone_shared_and_once_only() {
    let notifier = update::Notifier::new();
    notifier.arm(Some(v(99, 0, 0)));
    let cloned = notifier.clone();
    assert!(notifier.take_notice().is_some());
    assert!(cloned.take_notice().is_none());
    assert!(notifier.is_shown());
}

// ---------------------------------------------------------------- doctor row

#[tokio::test]
async fn doctor_row_states() {
    let mut server = Server::new_async().await;
    let m = latest_mock(&mut server, "v2.11.0").await;
    let dir = tmpdir("doctor-row");
    let cache = dir.join("cache.json");
    let ep = endpoints(&server);
    let (label, status, detail) =
        update::update_row_for(v(2, 10, 7), &ep, Some(&cache), false, 1_000).await;
    assert_eq!(label, "connector version");
    assert_eq!(status, "warn");
    assert!(
        detail.contains("2.10.7 → 2.11.0 available — run: leantmcp update"),
        "{detail}"
    );
    m.assert();

    let up_to_date = latest_mock(&mut server, &format!("v{}", env!("CARGO_PKG_VERSION"))).await;
    let (_, status, detail) =
        update::update_row_for(update::installed_version(), &ep, Some(&cache), false, 2_000).await;
    assert_eq!(status, "ok");
    assert!(detail.contains("(up to date)"), "{detail}");
    up_to_date.assert();

    let offline = server
        .mock("GET", "/latest")
        .with_status(500)
        .create_async()
        .await;
    let (_, status, detail) =
        update::update_row_for(v(2, 10, 7), &ep, Some(&cache), false, 3_000).await;
    assert_eq!(status, "warn");
    assert!(detail.contains("latest unknown — offline?"), "{detail}");
    offline.assert();

    // Disabled: zero request, ok status, explicit wording.
    let never = server
        .mock("GET", mockito::Matcher::Any)
        .expect(0)
        .create_async()
        .await;
    let (_, status, detail) =
        update::update_row_for(v(2, 10, 7), &ep, Some(&cache), true, 4_000).await;
    assert_eq!(status, "ok");
    assert!(detail.contains("(update check disabled)"), "{detail}");
    never.assert();
    let _ = fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------- install mode

#[test]
fn install_mode_detects_cargo_home_bin() {
    let dir = tmpdir("mode");
    let cargo = dir.join("cargo");
    let bin = cargo.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let exe = bin.join("leantmcp");
    fs::write(&exe, b"x").unwrap();
    assert_eq!(
        update::install_mode_for(&exe, Some(&cargo)),
        InstallMode::CargoManaged
    );

    let other = dir.join("other");
    fs::create_dir_all(&other).unwrap();
    let local = other.join("leantmcp");
    fs::write(&local, b"x").unwrap();
    assert_eq!(
        update::install_mode_for(&local, Some(&cargo)),
        InstallMode::SelfManaged
    );
    assert_eq!(
        update::install_mode_for(&local, None),
        InstallMode::SelfManaged
    );

    #[cfg(unix)]
    {
        let link = dir.join("link-leantmcp");
        std::os::unix::fs::symlink(&exe, &link).unwrap();
        assert_eq!(
            update::install_mode_for(&link, Some(&cargo)),
            InstallMode::CargoManaged
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------- replace

#[test]
fn replace_binary_replaces_and_leaves_no_temp() {
    let dir = tmpdir("replace");
    let target = dir.join(if cfg!(windows) {
        "leantmcp.exe"
    } else {
        "leantmcp"
    });
    fs::write(&target, b"old-bytes").unwrap();
    update::replace_binary(&target, b"new-bytes").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"new-bytes");
    let leftovers: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with('.') || n.ends_with(".old") || n.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "leftovers: {leftovers:?}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&target).unwrap().permissions().mode();
        assert_ne!(
            mode & 0o111,
            0,
            "binary must stay executable (mode {mode:o})"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn replace_binary_reports_non_writable_directory() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tmpdir("ro");
    let target = dir.join("leantmcp");
    fs::write(&target, b"old").unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    // Root bypasses permission bits: detect and skip rather than fail.
    let probe = dir.join("probe");
    if fs::write(&probe, b"x").is_ok() {
        let _ = fs::remove_file(&probe);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_dir_all(&dir);
        return;
    }
    let err = update::replace_binary(&target, b"new").unwrap_err();
    assert!(err.contains(&dir.display().to_string()), "{err}");
    assert_eq!(fs::read(&target).unwrap(), b"old");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    let _ = fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------- full flow

async fn download_mocks(
    server: &mut Server,
    tag: &str,
    asset: &str,
    bytes: &[u8],
    sha_body: String,
) -> (mockito::Mock, mockito::Mock) {
    let base = server.url();
    let asset_mock = server
        .mock("GET", format!("/{tag}/{asset}").as_str())
        .with_status(200)
        .with_body(bytes)
        .create_async()
        .await;
    let sha_mock = server
        .mock("GET", format!("/{tag}/{asset}.sha256").as_str())
        .with_status(200)
        .with_body(sha_body)
        .create_async()
        .await;
    let _ = base;
    (asset_mock, sha_mock)
}

#[tokio::test]
async fn perform_update_replaces_verifies_and_updates_cache() {
    let mut server = Server::new_async().await;
    let latest = latest_mock(&mut server, "v9.9.9").await;
    let asset = update::asset_name(std::env::consts::OS, std::env::consts::ARCH).unwrap();
    let payload = b"new-binary-payload";
    let sha_body = format!("{}  {asset}\n", update::sha256_hex(payload));
    let (asset_mock, sha_mock) =
        download_mocks(&mut server, "v9.9.9", asset, payload, sha_body).await;

    let dir = tmpdir("flow");
    let target = dir.join(if cfg!(windows) {
        "leantmcp.exe"
    } else {
        "leantmcp"
    });
    fs::write(&target, b"old").unwrap();
    let cache = dir.join("cache/update-check.json");
    let cargo = dir.join("cargo");
    let ep = endpoints(&server);

    let outcome = update::perform_update(
        v(2, 10, 7),
        &target,
        Some(&cargo),
        &ep,
        Some(&cache),
        12_345,
    )
    .await
    .expect("update should succeed");
    assert_eq!(
        outcome,
        UpdateOutcome::Updated {
            installed: v(2, 10, 7),
            latest: v(9, 9, 9),
            path: target.clone(),
        }
    );
    assert_eq!(fs::read(&target).unwrap(), payload);
    let cached = update::read_cache(&cache).expect("cache updated");
    assert_eq!(cached.checked_at, 12_345);
    assert_eq!(cached.latest.as_deref(), Some("9.9.9"));
    latest.assert();
    asset_mock.assert();
    sha_mock.assert();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn perform_update_up_to_date_downloads_nothing() {
    let mut server = Server::new_async().await;
    let never = server
        .mock("GET", mockito::Matcher::Any)
        .expect(0)
        .create_async()
        .await;
    let latest = latest_mock(&mut server, &format!("v{}", env!("CARGO_PKG_VERSION"))).await;
    let dir = tmpdir("uptodate");
    let target = dir.join("leantmcp");
    fs::write(&target, b"old").unwrap();
    let ep = endpoints(&server);
    let outcome = update::perform_update(update::installed_version(), &target, None, &ep, None, 1)
        .await
        .unwrap();
    assert!(matches!(outcome, UpdateOutcome::UpToDate { .. }));
    assert_eq!(fs::read(&target).unwrap(), b"old");
    latest.assert();
    never.assert();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn perform_update_cargo_managed_only_prints_the_command() {
    let mut server = Server::new_async().await;
    let never = server
        .mock("GET", mockito::Matcher::Any)
        .expect(0)
        .create_async()
        .await;
    let latest = latest_mock(&mut server, "v9.9.9").await;
    let dir = tmpdir("cargo");
    let cargo_home = dir.join("cargo");
    let bin = cargo_home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let exe = bin.join("leantmcp");
    fs::write(&exe, b"old").unwrap();
    let ep = endpoints(&server);
    let outcome = update::perform_update(
        v(2, 10, 7),
        &exe,
        Some(&cargo_home),
        &ep,
        Some(&dir.join("cache.json")),
        1,
    )
    .await
    .unwrap();
    assert_eq!(
        outcome,
        UpdateOutcome::Managed {
            command: "cargo install leantime-mcp --force"
        }
    );
    assert_eq!(fs::read(&exe).unwrap(), b"old");
    latest.assert();
    never.assert();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn perform_update_checksum_mismatch_leaves_target_untouched() {
    let mut server = Server::new_async().await;
    let latest = latest_mock(&mut server, "v9.9.9").await;
    let asset = update::asset_name(std::env::consts::OS, std::env::consts::ARCH).unwrap();
    let payload = b"payload-A";
    let wrong_sha = format!("{}  {asset}\n", update::sha256_hex(b"payload-B"));
    let (asset_mock, sha_mock) =
        download_mocks(&mut server, "v9.9.9", asset, payload, wrong_sha).await;

    let dir = tmpdir("mismatch");
    let target = dir.join("leantmcp");
    fs::write(&target, b"old").unwrap();
    let ep = endpoints(&server);
    let err = update::perform_update(v(2, 10, 7), &target, None, &ep, None, 1)
        .await
        .expect_err("checksum mismatch must fail");
    assert!(matches!(err, UpdateError::Install(_)), "{err:?}");
    assert_eq!(err.exit_code(), 1);
    let msg = err.to_string();
    assert!(msg.contains("checksum mismatch"), "{msg}");
    assert!(msg.contains("nothing replaced"), "{msg}");
    assert_eq!(fs::read(&target).unwrap(), b"old");
    let leftovers: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with('.') || n.ends_with(".tmp") || n.ends_with(".old"))
        .collect();
    assert!(leftovers.is_empty(), "leftovers: {leftovers:?}");
    latest.assert();
    asset_mock.assert();
    sha_mock.assert();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn perform_update_rejects_malformed_checksum_file() {
    let mut server = Server::new_async().await;
    let _latest = latest_mock(&mut server, "v9.9.9").await;
    let asset = update::asset_name(std::env::consts::OS, std::env::consts::ARCH).unwrap();
    let sha_mock = server
        .mock("GET", format!("/v9.9.9/{asset}.sha256").as_str())
        .with_status(200)
        .with_body("not-a-checksum")
        .create_async()
        .await;
    let dir = tmpdir("badsha");
    let target = dir.join("leantmcp");
    fs::write(&target, b"old").unwrap();
    let ep = endpoints(&server);
    let err = update::perform_update(v(2, 10, 7), &target, None, &ep, None, 1)
        .await
        .expect_err("malformed checksum must fail");
    assert!(err.to_string().contains("invalid .sha256"), "{err}");
    assert_eq!(fs::read(&target).unwrap(), b"old");
    sha_mock.assert();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn perform_update_reports_latest_connectivity_error_with_exit_2() {
    let mut server = Server::new_async().await;
    let latest = server
        .mock("GET", "/latest")
        .with_status(500)
        .with_body("down")
        .create_async()
        .await;
    let dir = tmpdir("connfail");
    let target = dir.join("leantmcp");
    fs::write(&target, b"old").unwrap();
    let ep = endpoints(&server);
    let err = update::perform_update(v(2, 10, 7), &target, None, &ep, None, 1)
        .await
        .expect_err("API failure");
    assert!(matches!(err, UpdateError::Latest(_)), "{err:?}");
    assert_eq!(err.exit_code(), 2);
    assert!(err.to_string().contains("HTTP 500"), "{err}");
    latest.assert();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn background_refresh_fetches_once_and_arms_notifier() {
    let mut server = Server::new_async().await;
    let latest = latest_mock(&mut server, "v99.0.0").await;
    let dir = tmpdir("bg");
    let cache = dir.join("update-check.json");
    let ep = endpoints(&server);
    let notifier = update::Notifier::new();
    update::background_refresh(notifier.clone(), ep, Some(cache.clone())).await;
    assert!(notifier.take_notice().is_some());
    latest.assert();
    assert_eq!(
        update::read_cache(&cache).unwrap().latest.as_deref(),
        Some("99.0.0")
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn version_from_cache_accepts_cached_strings() {
    // Round-trip through the actual cache helper used by doctor/background.
    let dir = tmpdir("cache-ver");
    let path = dir.join("cache.json");
    for (stored, expect) in [
        ("2.11.0", Some(v(2, 11, 0))),
        ("v2.11.0", Some(v(2, 11, 0))),
        ("garbage", None),
    ] {
        update::write_cache(
            &path,
            &CacheState {
                checked_at: 1,
                latest: Some(stored.into()),
            },
        )
        .unwrap();
        let state = update::read_cache(&path).unwrap();
        let got = state.latest.as_deref().and_then(|v| {
            update::parse_release_tag(v)
                .or_else(|| v.strip_prefix('v').and_then(update::parse_release_tag))
        });
        assert_eq!(got, expect, "stored {stored:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}
