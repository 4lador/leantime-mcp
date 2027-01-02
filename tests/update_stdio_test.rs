//! SPEC-022 — binary-level (stdio/CLI) tests for the update notice,
//! `doctor` row, `update --check` exit codes, cargo-managed detection and
//! the non-blocking guarantee. Hermetic: mockito loopback, temp HOME/cache.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use mockito::Server;
use serde_json::{json, Value};

use leantmcp::update;

fn tmpdir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "leantmcp-update-stdio-{}-{}",
        tag,
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn sanitized_command(home: &Path) -> Command {
    sanitized_program(Path::new(env!("CARGO_BIN_EXE_leantmcp")), home)
}

fn sanitized_program(program: &Path, home: &Path) -> Command {
    let mut cmd = Command::new(program);
    for var in [
        "LEANTIME_URL",
        "LEANTIME_API_KEY",
        "LEANTIME_INSTANCE",
        "LEANTMCP_NO_UPDATE_CHECK",
        "LEANTMCP_CACHE_DIR",
        "LEANTMCP_UPDATE_API_URL",
        "LEANTMCP_UPDATE_DOWNLOAD_BASE",
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
        "CARGO_HOME",
    ] {
        cmd.env_remove(var);
    }
    cmd.env("HOME", home);
    #[cfg(windows)]
    cmd.env("USERPROFILE", home);
    cmd
}

struct Serve {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Serve {
    fn start(home: &Path, cache_dir: &Path, latest_url: &str, opt_out: bool) -> Self {
        let mut cmd = sanitized_command(home);
        cmd.arg("serve")
            .env("LEANTIME_URL", "http://127.0.0.1:9")
            .env("LEANTIME_API_KEY", "lt_test_key")
            .env(update::CACHE_DIR_ENV, cache_dir)
            .env(update::API_URL_ENV, latest_url)
            .env(update::DOWNLOAD_BASE_ENV, latest_url)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if opt_out {
            cmd.env(update::NO_CHECK_ENV, "1");
        }
        let mut child = cmd.spawn().expect("spawn leantmcp serve");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let mut serve = Self {
            child,
            stdin,
            stdout,
        };
        serve.send(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "update-stdio-test", "version": "0" }
            }
        }));
        let init = serve.read_response(1);
        assert!(init["result"]["serverInfo"]["name"].is_string(), "{init}");
        serve.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        serve
    }

    fn send(&mut self, value: &Value) {
        writeln!(self.stdin, "{}", value).expect("write stdin");
        self.stdin.flush().expect("flush stdin");
    }

    fn read_response(&mut self, id: u64) -> Value {
        loop {
            let mut line = String::new();
            let n = self.stdout.read_line(&mut line).expect("read stdout");
            assert!(n > 0, "server closed stdout before answering id {id}");
            let msg: Value = serde_json::from_str(line.trim()).expect("JSON-RPC line");
            if msg.get("id") == Some(&json!(id)) {
                return msg;
            }
        }
    }

    fn tool_call(&mut self, id: u64, name: &str) -> Value {
        self.send(&json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": name, "arguments": {} }
        }));
        self.read_response(id)["result"].clone()
    }

    fn finish(self) {
        let Self {
            mut child,
            stdin,
            stdout,
        } = self;
        drop(stdin);
        drop(stdout);
        let _ = child.wait();
    }
}

fn latest_mock(server: &mut Server, tag: &str) -> mockito::Mock {
    server
        .mock("GET", "/latest")
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(json!({ "tag_name": tag }).to_string())
        .create()
}

/// Wait (bounded) for the background refresh to write the cache file.
fn wait_for_cache(path: &Path) -> Option<update::CacheState> {
    for _ in 0..100 {
        if let Some(state) = update::read_cache(path) {
            return Some(state);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

#[test]
fn serve_notice_from_fresh_cache_without_network() {
    let dir = tmpdir("fresh");
    let cache_dir = dir.join("cache");
    fs::create_dir_all(&cache_dir).unwrap();
    update::write_cache(
        &cache_dir.join("update-check.json"),
        &update::CacheState {
            checked_at: update::now_secs(),
            latest: Some("99.0.0".into()),
        },
    )
    .unwrap();

    let mut server = Server::new();
    let never = server.mock("GET", mockito::Matcher::Any).expect(0).create();
    let latest_url = format!("{}/latest", server.url());

    let mut serve = Serve::start(&dir, &cache_dir, &latest_url, false);
    let first = serve.tool_call(2, "nope");
    assert_eq!(first["isError"], json!(true));
    let content = first["content"].as_array().expect("content array");
    assert_eq!(
        content.len(),
        2,
        "error result must keep its block + notice"
    );
    assert!(content[0]["text"]
        .as_str()
        .unwrap()
        .contains("Unknown tool: nope"));
    let notice = content[1]["text"].as_str().unwrap();
    assert!(notice.contains("[leantmcp] update available"), "{notice}");
    assert!(notice.contains("99.0.0"), "{notice}");
    assert!(notice.contains("leantmcp update"), "{notice}");

    let second = serve.tool_call(3, "nope");
    assert_eq!(
        second["content"].as_array().unwrap().len(),
        1,
        "notice must be shown once per process"
    );
    serve.finish();
    never.assert();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn serve_fetches_stale_cache_once_and_second_process_reuses_cache() {
    let dir = tmpdir("stale");
    let cache_dir = dir.join("cache");
    fs::create_dir_all(&cache_dir).unwrap();
    let mut server = Server::new();
    let m = latest_mock(&mut server, "v99.0.0").expect(1);
    let latest_url = format!("{}/latest", server.url());

    let mut serve = Serve::start(&dir, &cache_dir, &latest_url, false);
    let cache_file = cache_dir.join("update-check.json");
    let state = wait_for_cache(&cache_file).expect("background check writes cache");
    assert_eq!(state.latest.as_deref(), Some("99.0.0"));
    let first = serve.tool_call(2, "nope");
    assert_eq!(first["content"].as_array().unwrap().len(), 2);
    assert!(first["content"][1]["text"]
        .as_str()
        .unwrap()
        .contains("99.0.0"));
    let second = serve.tool_call(3, "nope");
    assert_eq!(second["content"].as_array().unwrap().len(), 1);
    serve.finish();
    m.assert();

    // A second process (fresh cache) shows the notice on the FIRST call and
    // makes zero requests.
    let never = server.mock("GET", mockito::Matcher::Any).expect(0).create();
    let mut serve2 = Serve::start(&dir, &cache_dir, &latest_url, false);
    let first2 = serve2.tool_call(2, "nope");
    assert_eq!(
        first2["content"].as_array().unwrap().len(),
        2,
        "cached notice must be available synchronously at startup"
    );
    let second2 = serve2.tool_call(3, "nope");
    assert_eq!(second2["content"].as_array().unwrap().len(), 1);
    serve2.finish();
    never.assert();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn serve_opt_out_makes_zero_requests_and_no_notice() {
    let dir = tmpdir("optout");
    let cache_dir = dir.join("cache");
    fs::create_dir_all(&cache_dir).unwrap();
    let mut server = Server::new();
    let never = server.mock("GET", mockito::Matcher::Any).expect(0).create();
    let latest_url = format!("{}/latest", server.url());

    let mut serve = Serve::start(&dir, &cache_dir, &latest_url, true);
    let res = serve.tool_call(2, "nope");
    assert_eq!(
        res["content"].as_array().unwrap().len(),
        1,
        "opt-out must not attach any notice"
    );
    serve.finish();
    never.assert();
    assert!(
        !cache_dir.join("update-check.json").exists(),
        "opt-out must not write the cache"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn serve_tools_call_is_never_blocked_by_a_slow_update_endpoint() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let slow = std::thread::spawn(move || {
        if let Ok((_stream, _)) = listener.accept() {
            std::thread::sleep(Duration::from_millis(1500));
        }
    });
    let dir = tmpdir("slow");
    let cache_dir = dir.join("cache");
    fs::create_dir_all(&cache_dir).unwrap();
    let latest_url = format!("http://{addr}/latest");

    let mut serve = Serve::start(&dir, &cache_dir, &latest_url, false);
    let started = Instant::now();
    let res = serve.tool_call(2, "nope");
    let elapsed = started.elapsed();
    assert_eq!(res["content"].as_array().unwrap().len(), 1);
    assert!(
        elapsed < Duration::from_millis(900),
        "tools/call waited on the update endpoint: {elapsed:?}"
    );
    serve.finish();
    let _ = slow.join();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn doctor_shows_connector_version_rows() {
    // Opt-out: explicit wording, zero request.
    let dir = tmpdir("doctor-optout");
    let mut server = Server::new();
    let never = server.mock("GET", mockito::Matcher::Any).expect(0).create();
    let out = sanitized_command(&dir)
        .arg("doctor")
        .env(update::NO_CHECK_ENV, "1")
        .env(update::CACHE_DIR_ENV, dir.join("cache"))
        .env(update::API_URL_ENV, format!("{}/latest", server.url()))
        .output()
        .expect("doctor");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("connector version:"), "{stdout}");
    assert!(stdout.contains("(update check disabled)"), "{stdout}");
    never.assert();

    // Stale connector: warn row naming installed -> latest and the command.
    let dir2 = tmpdir("doctor-stale");
    let mut server2 = Server::new();
    let m = latest_mock(&mut server2, "v99.0.0").expect(1);
    let out = sanitized_command(&dir2)
        .arg("doctor")
        .env(update::CACHE_DIR_ENV, dir2.join("cache"))
        .env(update::API_URL_ENV, format!("{}/latest", server2.url()))
        .output()
        .expect("doctor");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("connector version:"), "{stdout}");
    assert!(
        stdout.contains("→ 99.0.0 available — run: leantmcp update"),
        "{stdout}"
    );
    m.assert();
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&dir2);
}

#[test]
fn update_check_exit_codes_and_forced_refresh() {
    // Up to date -> exit 0.
    let dir = tmpdir("check-uptodate");
    let mut server = Server::new();
    let m = latest_mock(&mut server, &format!("v{}", env!("CARGO_PKG_VERSION"))).expect(1);
    let out = sanitized_command(&dir)
        .args(["update", "--check"])
        .env(update::CACHE_DIR_ENV, dir.join("cache"))
        .env(update::API_URL_ENV, format!("{}/latest", server.url()))
        .output()
        .expect("update --check");
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("is up to date"));
    m.assert();

    // Update available -> exit 1; a fresh cache saying otherwise is ignored.
    let dir2 = tmpdir("check-avail");
    let cache = dir2.join("cache");
    fs::create_dir_all(&cache).unwrap();
    update::write_cache(
        &cache.join("update-check.json"),
        &update::CacheState {
            checked_at: update::now_secs(),
            latest: Some("0.0.1".into()),
        },
    )
    .unwrap();
    let mut server2 = Server::new();
    let m = latest_mock(&mut server2, "v99.0.0").expect(1);
    let out = sanitized_command(&dir2)
        .args(["update", "--check"])
        .env(update::CACHE_DIR_ENV, &cache)
        .env(update::API_URL_ENV, format!("{}/latest", server2.url()))
        .output()
        .expect("update --check");
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("-> 99.0.0 available"), "{stdout}");
    assert!(stdout.contains("leantmcp update"), "{stdout}");
    m.assert();

    // Network/API error -> exit 2.
    let dir3 = tmpdir("check-error");
    let mut server3 = Server::new();
    let _err = server3.mock("GET", "/latest").with_status(500).create();
    let out = sanitized_command(&dir3)
        .args(["update", "--check"])
        .env(update::CACHE_DIR_ENV, dir3.join("cache"))
        .env(update::API_URL_ENV, format!("{}/latest", server3.url()))
        .output()
        .expect("update --check");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("could not determine latest version"));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&dir2);
    let _ = fs::remove_dir_all(&dir3);
}

#[test]
fn update_reports_cargo_managed_without_downloading() {
    let dir = tmpdir("cargo-managed");
    let cargo_home = dir.join("cargo");
    let bin = cargo_home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let name = if cfg!(windows) {
        "leantmcp.exe"
    } else {
        "leantmcp"
    };
    let exe = bin.join(name);
    fs::copy(env!("CARGO_BIN_EXE_leantmcp"), &exe).expect("copy binary");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let mut server = Server::new();
    let never = server.mock("GET", mockito::Matcher::Any).expect(0).create();
    let latest = latest_mock(&mut server, "v99.0.0").expect(1);
    let out = sanitized_program(&exe, &dir)
        .arg("update")
        .env("CARGO_HOME", &cargo_home)
        .env(update::CACHE_DIR_ENV, dir.join("cache"))
        .env(update::API_URL_ENV, format!("{}/latest", server.url()))
        .env(update::DOWNLOAD_BASE_ENV, server.url())
        .output()
        .expect("run copied binary");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("cargo install leantime-mcp --force"),
        "{stdout}"
    );
    latest.assert();
    never.assert();
    let _ = fs::remove_dir_all(&dir);
}
