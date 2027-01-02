//! SPEC-022 — update check, in-band agent notice, `doctor` row and
//! `leantmcp update`.
//!
//! One source (GitHub `releases/latest`), one state (a 24 h JSON cache), one
//! rule (`latest > installed`). The version comparison and parsing reuse
//! [`crate::compat::Version`] (SPEC-023). Nothing in the `tools/call` path
//! touches the file system or the network: the server reads the cache once at
//! startup (in memory afterwards) and refreshes it out of band.

use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::compat::Version;
use crate::doctor::DoctorCheck;

/// Environment variable that disables the automatic update checks (background
/// refresh, in-band notice, `doctor` row). The explicit `leantmcp update`
/// command still runs.
pub const NO_CHECK_ENV: &str = "LEANTMCP_NO_UPDATE_CHECK";
/// Optional cache directory override (default: `dirs::cache_dir()/leantmcp`).
pub const CACHE_DIR_ENV: &str = "LEANTMCP_CACHE_DIR";
/// Optional GitHub-API latest-release URL override (mirrors/tests).
pub const API_URL_ENV: &str = "LEANTMCP_UPDATE_API_URL";
/// Optional GitHub releases download base override (mirrors/tests).
pub const DOWNLOAD_BASE_ENV: &str = "LEANTMCP_UPDATE_DOWNLOAD_BASE";

const DEFAULT_API_URL: &str = "https://api.github.com/repos/4lador/leantime-mcp/releases/latest";
const DEFAULT_DOWNLOAD_BASE: &str = "https://github.com/4lador/leantime-mcp/releases/download";
const CACHE_FILE_NAME: &str = "update-check.json";
const TTL_SECS: i64 = 24 * 60 * 60;
const USER_AGENT: &str = concat!("leantmcp/", env!("CARGO_PKG_VERSION"));

/// Timeout for the passive/doctor latest check (seconds-scale upper bound).
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(3);
/// Timeout for an explicit `leantmcp update` / `update --check` latest query.
pub const EXPLICIT_TIMEOUT: Duration = Duration::from_secs(10);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// HTTP endpoints for the release metadata and assets (overridable for a
/// mirror or a hermetic test).
#[derive(Debug, Clone)]
pub struct Endpoints {
    /// JSON endpoint answering the latest release (`{"tag_name": "v…"}`).
    pub latest_url: String,
    /// Base URL for release downloads; assets are `{base}/{tag}/{asset}`.
    pub downloads_base: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            latest_url: DEFAULT_API_URL.to_string(),
            downloads_base: DEFAULT_DOWNLOAD_BASE.to_string(),
        }
    }
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

impl Endpoints {
    /// Default endpoints with optional environment overrides
    /// (`LEANTMCP_UPDATE_API_URL`, `LEANTMCP_UPDATE_DOWNLOAD_BASE`).
    pub fn from_env() -> Self {
        let default = Self::default();
        Self {
            latest_url: env_nonempty(API_URL_ENV).unwrap_or(default.latest_url),
            downloads_base: env_nonempty(DOWNLOAD_BASE_ENV).unwrap_or(default.downloads_base),
        }
    }
}

/// Whether the automatic checks are disabled (`LEANTMCP_NO_UPDATE_CHECK`
/// non-empty).
pub fn checks_disabled() -> bool {
    env_nonempty(NO_CHECK_ENV).is_some()
}

/// Cache directory: `LEANTMCP_CACHE_DIR` override or `dirs::cache_dir()/leantmcp`.
pub fn cache_dir() -> Option<PathBuf> {
    if let Some(dir) = env_nonempty(CACHE_DIR_ENV) {
        return Some(PathBuf::from(dir));
    }
    dirs::cache_dir().map(|d| d.join("leantmcp"))
}

/// Full path of the update-check cache file, when a cache directory exists.
pub fn cache_path() -> Option<PathBuf> {
    cache_dir().map(|d| d.join(CACHE_FILE_NAME))
}

/// Current wall-clock time (Unix seconds), clamped to 0 before the epoch.
pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The installed binary's version (from Cargo), parsed with the shared
/// [`Version`] type.
pub fn installed_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Version {
        major: 0,
        minor: 0,
        patch: 0,
    })
}

// ---------------------------------------------------------------------------
// Release tag parsing and fetch
// ---------------------------------------------------------------------------

/// Parse a stable release tag (`vX.Y.Z` or `X.Y.Z`). Pre-releases
/// (`-rc1`), shortened tags and non-numeric strings are rejected so they can
/// never produce a false notice.
pub fn parse_release_tag(tag: &str) -> Option<Version> {
    let trimmed = tag.trim();
    let core = trimmed.strip_prefix('v').unwrap_or(trimmed);
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    Version::parse(core)
}

/// Latest published release: its parsed [`Version`] and the original tag
/// (used to build download URLs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestRelease {
    /// Parsed stable version.
    pub version: Version,
    /// Original tag name (`v2.11.0`).
    pub tag: String,
}

fn http_client(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .unwrap_or_default()
}

/// Fetch the latest release from `endpoints.latest_url`. Network/HTTP/parse
/// errors and non-stable tags surface as an error (silent for passive
/// channels, reported by the explicit command).
pub async fn fetch_latest(
    timeout: Duration,
    endpoints: &Endpoints,
) -> Result<LatestRelease, String> {
    let client = http_client(timeout);
    let resp = client
        .get(&endpoints.latest_url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("network error: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("GitHub API answered HTTP {}", status.as_u16()));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("invalid release JSON: {e}"))?;
    let tag = body
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or_else(|| "release JSON has no tag_name".to_string())?
        .trim()
        .to_string();
    let version = parse_release_tag(&tag)
        .ok_or_else(|| format!("release tag {tag:?} is not a stable vX.Y.Z release"))?;
    Ok(LatestRelease { version, tag })
}

// ---------------------------------------------------------------------------
// Cache (24 h TTL)
// ---------------------------------------------------------------------------

/// On-disk cache state. `latest: None` records a failed attempt (offline) —
/// failure is stamped too so offline runs never retry in a loop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheState {
    /// Unix seconds of the last check.
    pub checked_at: i64,
    /// Latest version string seen (`null` on failure).
    pub latest: Option<String>,
}

/// Read the cache. Missing/corrupt files are treated as stale (`None`).
pub fn read_cache(path: &Path) -> Option<CacheState> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice::<CacheState>(&bytes).ok()
}

/// Write the cache atomically (temp file in the same directory + rename).
/// Best effort at call sites; an absent parent is created.
pub fn write_cache(path: &Path, state: &CacheState) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(CACHE_FILE_NAME);
    let tmp = path.with_file_name(format!(".{}.{}.tmp", name, std::process::id()));
    let encoded = serde_json::to_vec(state)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    if let Err(e) = std::fs::write(&tmp, &encoded) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Freshness: a cache entry is fresh when it is less than 24 h old (a
/// `checked_at` in the future counts as fresh — clock-skew safety).
pub fn cache_is_fresh(state: &CacheState, now: i64) -> bool {
    state.checked_at >= now || now.saturating_sub(state.checked_at) < TTL_SECS
}

fn version_from_cache(state: &CacheState) -> Option<Version> {
    state
        .latest
        .as_deref()
        .map(str::trim)
        .and_then(parse_release_tag)
}

/// Result of a passive/doctor check with cache.
#[derive(Debug, Clone)]
pub struct CheckOutcome {
    /// Latest published version, when known.
    pub latest: Option<Version>,
    /// Unix seconds the check was performed (or the cached timestamp).
    pub checked_at: i64,
    /// `true` when a network request was actually made.
    pub refreshed: bool,
}

/// Check latest version using the 24 h cache: a fresh cache answers without
/// any request (unless `force`); otherwise one request is made and the cache
/// rewritten — success or failure (stamped to avoid offline retry loops).
pub async fn check_with_cache(
    now: i64,
    force: bool,
    cache: Option<&Path>,
    endpoints: &Endpoints,
    timeout: Duration,
) -> CheckOutcome {
    if !force {
        if let Some(path) = cache {
            if let Some(state) = read_cache(path) {
                if cache_is_fresh(&state, now) {
                    return CheckOutcome {
                        latest: version_from_cache(&state),
                        checked_at: state.checked_at,
                        refreshed: false,
                    };
                }
            }
        }
    }
    let fetched = fetch_latest(timeout, endpoints).await;
    let state = CacheState {
        checked_at: now,
        latest: fetched.as_ref().ok().map(|l| l.version.to_string()),
    };
    if let Some(path) = cache {
        let _ = write_cache(path, &state);
    }
    CheckOutcome {
        latest: fetched.ok().map(|l| l.version),
        checked_at: now,
        refreshed: true,
    }
}

/// Compare a candidate latest version with the installed one.
pub fn is_newer(installed: Version, latest: Version) -> bool {
    latest > installed
}

/// One-line notice for the agent (MCP content block).
pub fn notice_text(installed: Version, latest: Version) -> String {
    format!(
        "[leantmcp] update available: installed {installed}, latest {latest} — run: leantmcp update (or: leantmcp doctor)"
    )
}

// ---------------------------------------------------------------------------
// In-band notice state (once per process)
// ---------------------------------------------------------------------------

/// Pure per-process notice state (the memo pattern of SPEC-011): armed with
/// the latest version, taken at most once when it is newer than the installed
/// binary.
#[derive(Debug, Default)]
pub struct NoticeState {
    latest: Option<Version>,
    shown: bool,
}

impl NoticeState {
    /// Arm with the latest known version (a newer value replaces the queued
    /// one; a shown notice stays shown).
    pub fn arm(&mut self, latest: Option<Version>) {
        if self.shown {
            return;
        }
        if let Some(v) = latest {
            self.latest = Some(v);
        }
    }

    /// Take the notice for this process exactly once. Returns `None` when no
    /// latest is known, the latest is not newer, or the notice was already
    /// shown.
    pub fn take(&mut self, installed: Version) -> Option<String> {
        if self.shown {
            return None;
        }
        let latest = self.latest?;
        if is_newer(installed, latest) {
            self.shown = true;
            Some(notice_text(installed, latest))
        } else {
            None
        }
    }

    /// Whether the notice was already shown in this process.
    pub fn is_shown(&self) -> bool {
        self.shown
    }
}

/// Append the notice as an extra MCP `content` block: the handler's first
/// block (its JSON payload) is never modified and `isError` is preserved.
pub fn attach_notice(result: &mut Value, text: &str) {
    let block = json!({ "type": "text", "text": text });
    if let Some(content) = result.get_mut("content").and_then(Value::as_array_mut) {
        content.push(block);
        return;
    }
    if let Some(obj) = result.as_object_mut() {
        obj.insert("content".to_string(), Value::Array(vec![block]));
    }
}

/// Cheap-to-clone shared notifier for the MCP server loop.
#[derive(Debug, Clone, Default)]
pub struct Notifier {
    state: std::sync::Arc<std::sync::Mutex<NoticeState>>,
}

impl Notifier {
    /// A fresh, unarmed notifier.
    pub fn new() -> Self {
        Self::default()
    }

    /// Arm with a latest version (ignored once shown).
    pub fn arm(&self, latest: Option<Version>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.arm(latest);
    }

    /// Take the notice for the installed version, at most once per process.
    pub fn take_notice(&self) -> Option<String> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.take(installed_version())
    }

    /// Whether the notice was already shown.
    pub fn is_shown(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_shown()
    }
}

/// Notifier armed from the cache (best effort, never network).
pub fn notifier_from_cache(cache: Option<&Path>) -> Notifier {
    let notifier = Notifier::new();
    if let Some(path) = cache {
        if let Some(state) = read_cache(path) {
            notifier.arm(version_from_cache(&state));
        }
    }
    notifier
}

/// Refresh the cache if stale (one request max) then arm the notifier.
/// Never panics, never propagates errors: passive channel = silence.
pub async fn background_refresh(notifier: Notifier, endpoints: Endpoints, cache: Option<PathBuf>) {
    let outcome = check_with_cache(
        now_secs(),
        false,
        cache.as_deref(),
        &endpoints,
        CHECK_TIMEOUT,
    )
    .await;
    notifier.arm(outcome.latest);
}

/// Serve-startup wiring: reads the cache once, arms the notifier, and spawns
/// the out-of-band refresh when automatic checks are enabled. No network or
/// file I/O happens in the `tools/call` path afterwards.
pub fn start_serve_updates() -> Notifier {
    if checks_disabled() {
        return Notifier::new();
    }
    let endpoints = Endpoints::from_env();
    let cache = cache_path();
    let notifier = notifier_from_cache(cache.as_deref());
    let refresh_notifier = notifier.clone();
    if tokio::runtime::Handle::try_current().is_ok() {
        tokio::spawn(async move {
            background_refresh(refresh_notifier, endpoints, cache).await;
        });
    }
    notifier
}

// ---------------------------------------------------------------------------
// `doctor` row
// ---------------------------------------------------------------------------

/// Compute the `connector version` doctor row (testable with injected
/// endpoints/cache/clock/disabled flag). Never a `fail`: a stale connector is
/// information, not a broken installation.
pub async fn update_row_for(
    installed: Version,
    endpoints: &Endpoints,
    cache: Option<&Path>,
    disabled: bool,
    now: i64,
) -> DoctorCheck {
    if disabled {
        return (
            "connector version".into(),
            "ok".into(),
            format!("{installed} (update check disabled)"),
        );
    }
    let outcome = check_with_cache(now, true, cache, endpoints, CHECK_TIMEOUT).await;
    match outcome.latest {
        Some(latest) if is_newer(installed, latest) => (
            "connector version".into(),
            "warn".into(),
            format!("{installed} → {latest} available — run: leantmcp update"),
        ),
        Some(_) => (
            "connector version".into(),
            "ok".into(),
            format!("{installed} (up to date)"),
        ),
        None => (
            "connector version".into(),
            "warn".into(),
            format!("{installed} (latest unknown — offline?)"),
        ),
    }
}

/// Live `connector version` row using the process environment (called by
/// `run_doctor`).
pub async fn update_row(installed: Version, endpoints: &Endpoints) -> DoctorCheck {
    let cache = cache_path();
    update_row_for(
        installed,
        endpoints,
        cache.as_deref(),
        checks_disabled(),
        now_secs(),
    )
    .await
}

// ---------------------------------------------------------------------------
// `leantmcp update` — install-mode detection, asset naming, checksum,
// atomic replacement
// ---------------------------------------------------------------------------

/// How the running binary was installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMode {
    /// The binary lives under `$CARGO_HOME/bin` (cargo owns it — never
    /// self-replace, print the cargo command instead).
    CargoManaged,
    /// Standalone binary (e.g. installed by `install.sh`) — self-update.
    SelfManaged,
}

/// Cargo home directory: `$CARGO_HOME` or `~/.cargo`.
pub fn cargo_home() -> Option<PathBuf> {
    env_nonempty("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".cargo")))
}

/// Classify the running executable: inside `{cargo_home}/bin` (paths
/// canonicalised to follow symlinks) → [`InstallMode::CargoManaged`].
pub fn install_mode_for(exe: &Path, cargo_home: Option<&Path>) -> InstallMode {
    let Some(home) = cargo_home else {
        return InstallMode::SelfManaged;
    };
    let bin = home.join("bin");
    let exe_real = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let bin_real = std::fs::canonicalize(&bin).unwrap_or(bin);
    if exe_real.starts_with(&bin_real) {
        InstallMode::CargoManaged
    } else {
        InstallMode::SelfManaged
    }
}

/// Release asset name for an OS/arch pair (matching `install.sh`).
pub fn asset_name(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("linux", "x86_64") => Some("leantmcp-linux-x86_64"),
        ("linux", "aarch64") => Some("leantmcp-linux-aarch64"),
        ("macos", "x86_64") => Some("leantmcp-darwin-x86_64"),
        ("macos", "aarch64") => Some("leantmcp-darwin-aarch64"),
        ("windows", "x86_64") => Some("leantmcp-windows-x86_64.exe"),
        _ => None,
    }
}

/// SHA-256 as lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Extract the expected digest from a `.sha256` file (first token, 64 hex).
pub fn parse_sha256_file(body: &str) -> Option<String> {
    let first = body.split_whitespace().next()?;
    if first.len() == 64 && first.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(first.to_ascii_lowercase())
    } else {
        None
    }
}

async fn download(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    let resp = client
        .get(url)
        .header("User-Agent", USER_AGENT)
        .send()
        .await
        .map_err(|e| format!("download failed ({url}): {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!(
            "download answered HTTP {} ({url})",
            status.as_u16()
        ));
    }
    resp.bytes()
        .await
        .map(|b| b.to_vec())
        .map_err(|e| format!("download failed ({url}): {e}"))
}

/// Replace `target` with `bytes` atomically (Unix: temp + rename; Windows:
/// rename current -> `.old`, temp -> current, rollback on failure, remove
/// `.old` best effort). Never leaves a temp file behind on error.
pub fn replace_binary(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = target
        .parent()
        .ok_or_else(|| format!("cannot determine the directory of {}", target.display()))?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("leantmcp");
    let tmp = dir.join(format!(".{name}.update.{}.tmp", std::process::id()));

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o755);
    }
    let mut file = opts.open(&tmp).map_err(|e| {
        format!(
            "cannot write to {}: {e} — check the directory permissions",
            dir.display()
        )
    })?;
    if let Err(e) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!(
            "cannot write to {}: {e} — check the directory permissions",
            dir.display()
        ));
    }
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
    }

    #[cfg(not(windows))]
    {
        if let Err(e) = std::fs::rename(&tmp, target) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("could not replace {}: {e}", target.display()));
        }
        Ok(())
    }

    #[cfg(windows)]
    {
        let old = dir.join(format!("{name}.old"));
        let _ = std::fs::remove_file(&old); // stale leftover from a previous run
        if let Err(e) = std::fs::rename(target, &old) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!(
                "could not replace {} ({e}) — re-run install.ps1",
                target.display()
            ));
        }
        if let Err(e) = std::fs::rename(&tmp, target) {
            let _ = std::fs::rename(&old, target);
            let _ = std::fs::remove_file(&tmp);
            return Err(format!(
                "could not replace {} ({e}) — re-run install.ps1",
                target.display()
            ));
        }
        let _ = std::fs::remove_file(&old);
        Ok(())
    }
}

/// Failure classes of an explicit update: connectivity (exit 2) vs install
/// work (exit 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    /// The latest release could not be determined (network/API/parse).
    Latest(String),
    /// The download/checksum/replacement failed; the current binary is intact.
    Install(String),
}

impl UpdateError {
    /// Exit code convention: 2 for connectivity/API, 1 for anything else.
    pub fn exit_code(&self) -> i32 {
        match self {
            UpdateError::Latest(_) => 2,
            UpdateError::Install(_) => 1,
        }
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UpdateError::Latest(m) | UpdateError::Install(m) => f.write_str(m),
        }
    }
}

/// Outcome of an explicit `leantmcp update` run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    /// Already on the latest (stable) release.
    UpToDate {
        /// Installed version.
        installed: Version,
        /// Latest version queried.
        latest: Version,
    },
    /// Installed via cargo: nothing replaced; print the cargo command.
    Managed {
        /// Suggested command.
        command: &'static str,
    },
    /// Binary replaced successfully.
    Updated {
        /// Previous version.
        installed: Version,
        /// Newly installed version.
        latest: Version,
        /// Path replaced.
        path: PathBuf,
    },
}

/// Full explicit update flow (testable with injected paths/endpoints/clock).
pub async fn perform_update(
    installed: Version,
    current_exe: &Path,
    cargo_home: Option<&Path>,
    endpoints: &Endpoints,
    cache: Option<&Path>,
    now: i64,
) -> Result<UpdateOutcome, UpdateError> {
    let latest = fetch_latest(EXPLICIT_TIMEOUT, endpoints)
        .await
        .map_err(UpdateError::Latest)?;
    if !is_newer(installed, latest.version) {
        return Ok(UpdateOutcome::UpToDate {
            installed,
            latest: latest.version,
        });
    }
    if install_mode_for(current_exe, cargo_home) == InstallMode::CargoManaged {
        return Ok(UpdateOutcome::Managed {
            command: "cargo install leantime-mcp --force",
        });
    }
    let asset = asset_name(std::env::consts::OS, std::env::consts::ARCH).ok_or_else(|| {
        UpdateError::Install(format!(
            "no release asset for this platform ({}/{})",
            std::env::consts::OS,
            std::env::consts::ARCH
        ))
    })?;
    let base = endpoints.downloads_base.trim_end_matches('/');
    let asset_url = format!("{base}/{}/{asset}", latest.tag);
    let sha_url = format!("{asset_url}.sha256");

    let client = http_client(DOWNLOAD_TIMEOUT);
    let sha_body = download(&client, &sha_url)
        .await
        .map_err(|e| UpdateError::Install(format!("{e} — nothing replaced")))?;
    let sha_text = String::from_utf8_lossy(&sha_body);
    let expected = parse_sha256_file(&sha_text)
        .ok_or_else(|| UpdateError::Install("invalid .sha256 file — nothing replaced".into()))?;
    let bytes = download(&client, &asset_url)
        .await
        .map_err(|e| UpdateError::Install(format!("{e} — nothing replaced")))?;
    let actual = sha256_hex(&bytes);
    if actual != expected {
        return Err(UpdateError::Install(format!(
            "checksum mismatch (expected {expected}, got {actual}) — nothing replaced"
        )));
    }
    replace_binary(current_exe, &bytes).map_err(UpdateError::Install)?;
    if let Some(path) = cache {
        let _ = write_cache(
            path,
            &CacheState {
                checked_at: now,
                latest: Some(latest.version.to_string()),
            },
        );
    }
    Ok(UpdateOutcome::Updated {
        installed,
        latest: latest.version,
        path: current_exe.to_path_buf(),
    })
}
