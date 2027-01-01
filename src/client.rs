use serde_json::{json, Value};
use std::time::Duration;

const MAX_429_RETRIES: usize = 5;
const MAX_NETWORK_RETRIES: usize = 2;
const DEFAULT_RATE_LIMIT_PER_MIN: u32 = 10;
/// Ticket creation on the wire — strict typed envelope (SPEC-020).
const ADD_TICKET_RPC: &str = "leantime.rpc.tickets.addTicket";
/// Both patch wire routes (SPEC-011 negotiation): write responses must be
/// fully correlated (SPEC-020).
const PATCH_RPC_ROUTES: [&str; 2] = [
    "leantime.rpc.tickets.patchTicket",
    "leantime.rpc.tickets.patch",
];

/// RPC methods that only read state — safe to retry on transient 5xx,
/// because replaying them has no side effects. Default-deny: any method
/// not listed here is treated as a mutation and is not retried on 5xx.
const READ_METHODS: &[&str] = &[
    "Clients.getAll",
    "api.config.getSystemInfo",
    "projects.getUsersAssignedToProject",
    "Projects.getAll",
    "users.getAssignableRoles",
    "comments.getComments",
    "projects.findProject",
    "projects.getProject",
    "projects.getProjectProgress",
    "sprints.getAllSprints",
    "sprints.getSprint",
    "tickets.getAll",
    "tickets.getAllOpenUserTickets",
    "tickets.getAllSubtasks",
    "tickets.getEffortLabels",
    "tickets.getKanbanColumns",
    "tickets.getPriorityLabels",
    "tickets.getStatusLabels",
    "tickets.getTicket",
    "tickets.getTicketTypes",
    "timesheets.getAll",
    "users.getAll",
];

/// True when the request body carries a known read-only method.
fn is_read_request(body: &Value) -> bool {
    body.get("method")
        .and_then(|m| m.as_str())
        .and_then(|m| m.strip_prefix("leantime.rpc."))
        .is_some_and(|m| READ_METHODS.contains(&m))
}

/// Items requested per `tickets.getAll` call on completeness paths
/// (backup, restore verification, milestone progress, project_context).
/// Deliberately high: these results are processed server-side and never
/// dumped into an LLM context whole. Override for huge instances via
/// `LEANTIME_MCP_FETCH_LIMIT`; a non-parsable value falls back to the
/// default. The real backstop is the 64 MB streaming response cap.
pub const DEFAULT_FETCH_LIMIT: usize = 10_000;

/// Effective completeness fetch limit (env override, no numeric clamp —
/// admin-controlled, same trust level as LEANTIME_URL).
pub fn fetch_limit() -> usize {
    std::env::var("LEANTIME_MCP_FETCH_LIMIT")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_FETCH_LIMIT)
}

/// Per-request progress emitter for MCP `notifications/progress`.
///
/// Installed by the server loop when the caller supplied a
/// `_meta.progressToken`; `None` otherwise (the MCP spec forbids
/// unsolicited notifications): no emitter, no notifications — a silent
/// client receives nothing. Lines are
/// handed to a single stdout writer task through `tx`, keeping the wire
/// free of interleaved writes. Emission points: every completed API call
/// (`step`) and every 429 backoff wait (`stall`) — the stalls are what let
/// timeout-aware clients keep a long bulk batch alive.
pub struct ProgressSink {
    token: Value,
    total: Option<u64>,
    done: u64,
    tx: tokio::sync::mpsc::UnboundedSender<String>,
}

impl ProgressSink {
    /// Build a sink for one `tools/call`: the client-supplied token, the
    /// best-effort total hint (array length + preparatory calls) and the
    /// shared stdout writer channel.
    pub fn new(
        token: Value,
        total: Option<u64>,
        tx: tokio::sync::mpsc::UnboundedSender<String>,
    ) -> Self {
        Self {
            token,
            total,
            done: 0,
            tx,
        }
    }

    /// Build one `notifications/progress` line and hand it to the writer.
    /// Send failures are ignored: a dead writer task means the session is
    /// ending — notifications are best-effort by design.
    fn send(&self, progress: u64, message: &str) {
        let mut params = json!({
            "progressToken": self.token,
            "progress": progress,
            "message": message,
        });
        if let Some(total) = self.total {
            params["total"] = json!(total);
        }
        let line = json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": params,
        })
        .to_string();
        let _ = self.tx.send(format!("{}\n", line));
    }

    /// One API call completed — bump the counter and announce it.
    pub fn step(&mut self, method: &str) {
        self.done += 1;
        let message = format!("{} done", method);
        self.send(self.done, &message);
    }

    /// Rate-limit backoff started — announce WITHOUT counting the call
    /// (it has not completed; the counter only grows on `step`).
    pub fn stall(&self, wait_ms: u64) {
        let message = format!("rate limit — waiting ~{}s", (wait_ms + 500) / 1000);
        self.send(self.done, &message);
    }
}

/// Leantime JSON-RPC client: adaptive 429 retry, 502/503/504 retry,
/// status-map and user caches, response size cap.
pub struct LeantimeClient {
    base_url: String,
    api_key: String,
    rpc_id: u64,
    http: reqwest::Client,
    /// Dedicated client for ticket creation (SPEC-020): no redirects (a
    /// followed 307/308 re-validates the POST body) and no transport-level
    /// re-sends (hyper silently re-emits a POST on a reused connection
    /// whose send failed before any byte) — both double-creation vectors.
    ticket_create_http: reqwest::Client,
    discovered_rate_limit: Option<u32>,
    status_cache: std::collections::HashMap<String, Value>,
    user_cache: Option<(Vec<Value>, std::time::Instant)>,
    /// Base directory of the idempotency journal (instance profile dir).
    /// `None` until configured — handlers refuse `idempotencyKey` calls
    /// rather than silently skipping the journal.
    idempotency_dir: Option<std::path::PathBuf>,
    /// Progress emitter for the in-flight `tools/call`, when the caller
    /// opted in via `progressToken`. Taken/restored around each request so
    /// the retry loop can announce 429 waits without borrow conflicts.
    progress: Option<ProgressSink>,
    /// Negotiated route for ticket patches ([`PatchRoute`]). `None` until
    /// the first patch probes the instance; `Some` from then on — the
    /// probe answer is unambiguous, so it is never re-asked.
    patch_route: Option<PatchRoute>,
    /// SPEC-023 capability memo: company-wide capabilities observed as
    /// refused (`-32001`) by this process. Project-scoped refusals are never
    /// memoized (another project may succeed).
    pub(crate) capability_denials: std::collections::HashSet<crate::compat::Cap>,
    /// SPEC-023 diagnostic cache: Leantime version (one probe per process).
    pub(crate) version_cache: Option<crate::compat::Version>,
    /// Whether the version probe ran (its answer may be `None`).
    pub(crate) version_checked: bool,
    /// SPEC-023 diagnostic cache: the key's own role (one probe per process).
    pub(crate) role_cache: Option<crate::compat::RoleInfo>,
    /// Whether the role probe ran (its answer may be `None`).
    pub(crate) role_checked: bool,
}

/// Which RPC method ticket patches go through on this instance —
/// negotiated once per client, then remembered for the client's lifetime
/// (the MCP server builds exactly one client per process, so this is
/// effectively a process-wide capability memo).
///
/// Why a negotiation at all: Leantime ≥ v3.9.0 gates its JSON-RPC surface
/// behind a `@api` docblock allowlist (`Jsonrpc.php`, commit `dd8e7ac6`).
/// `Tickets::patch()` never carried `@api`, so on those instances every
/// `tickets.patch` call is refused with -32601 "Method is not available
/// via API: patch". `Tickets::patchTicket()` carries `@api` from its
/// introduction (v3.9.0) through latest, delegates to `patch()` internally,
/// and its patchable-field list covers everything this server sends —
/// so it is the primary method. On ≤ v3.8.x instances `patchTicket` does
/// not exist yet (the controller answers -32601 "Method doesn't exist:
/// patchTicket" BEFORE any write) and ungated `patch` passes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PatchRoute {
    /// Modern instances (≥ v3.9.0): `patchTicket {"id", "values"}`.
    PatchTicket,
    /// Legacy instances (≤ v3.8.x): `patch {"id", "params"}` — note the
    /// different parameter name; it mirrors the PHP method signature
    /// `patch($id, $params)`.
    Patch,
}

impl PatchRoute {
    /// JSON-RPC method name as sent on the wire (without the
    /// `leantime.rpc.` prefix — [`LeantimeClient::call`] adds it).
    fn method(self) -> &'static str {
        match self {
            PatchRoute::PatchTicket => "tickets.patchTicket",
            PatchRoute::Patch => "tickets.patch",
        }
    }

    /// Named parameter carrying the field map: `values` for `patchTicket`,
    /// `params` for `patch`.
    fn params_key(self) -> &'static str {
        match self {
            PatchRoute::PatchTicket => "values",
            PatchRoute::Patch => "params",
        }
    }
}

/// Template prefix of the ≥ v3.9.0 Jsonrpc controller's @api-gate refusal
/// (`Jsonrpc.php`: `"Method is not available via API: {method}"`). On the
/// real wire the sentence arrives either whole in `message` or split with
/// the sentence in `data` (the ≤ v3.8.x shape this client also matches:
/// message="Method not found", data="Method is not available via API:
/// patch").
const GATE_ERROR_PREFIX: &str = "Method is not available via API: ";

/// Whether an RPC -32601 (`message` and `data` concatenated, order
/// irrelevant) is the @api-gate refusal naming EXACTLY `method`. The name
/// is matched as the full token after the prefix — `"patchTicket"` must
/// never satisfy a check for `"patch"` (only the method actually
/// dispatched can be named, but matching exactly keeps a future gating of
/// `patchTicket` from being misread as a `patch` gate).
fn is_gate_error_for(message: &str, data: &str, method: &str) -> bool {
    let text = format!("{} {}", message, data);
    let Some(pos) = text.find(GATE_ERROR_PREFIX) else {
        return false;
    };
    let after = &text[pos + GATE_ERROR_PREFIX.len()..];
    let name = after
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next();
    name == Some(method)
}

/// Stable identity key for a ticket across fetches — ids arrive as strings
/// or numbers depending on the API version.
fn id_key(item: &Value) -> String {
    match item.get("id") {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

/// Error returned by the Leantime JSON-RPC client. Every variant carries an
/// actionable, human-readable message (surfaced verbatim to tool callers).
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// The request could not be sent or the response not be read.
    #[error("Network error: {0}")]
    Network(String),
    /// A malformed JSON body came back with a successful status.
    #[error("Parse error: {0}")]
    Parse(String),
    /// Non-2xx HTTP status after retries.
    #[error("Leantime API error: {status} {reason}")]
    Http {
        /// HTTP status code.
        status: u16,
        /// Canonical reason phrase (best effort).
        reason: String,
    },
    /// JSON-RPC level error returned with a 200.
    #[error("Leantime RPC error [{code}]: {message}{data}")]
    Rpc {
        /// JSON-RPC error code.
        code: i64,
        /// Error message from the instance.
        message: String,
        /// Data suffix, already carrying its " — " separator ("" when absent).
        data: String,
    },
    /// 429 persisted beyond the retry budget.
    #[error("Rate limit exhausted after {retries} retries{waited} — the instance allows ~{limit} req/min. Wait ~60 seconds or reduce the batch size.")]
    RateLimit {
        /// Number of retries performed.
        retries: usize,
        /// Pre-built "(waited ~Ns per retry)" clause ("" when never waited).
        waited: String,
        /// Discovered (or default) requests-per-minute allowance.
        limit: u32,
    },
    /// Response body exceeded the size cap.
    #[error("Response too large ({0} bytes, max 64 MB)")]
    TooLarge(u64),
    /// A transient 5xx arrived after a mutation was sent: the instance may
    /// or may not have applied the change. Deliberately not retried — a
    /// blind retry can duplicate it.
    #[error("Ambiguous outcome: the instance returned HTTP {status} after the request was sent — the change may or may not have been applied. Verify the result (re-read the entity) before retrying; a blind retry can duplicate the change.")]
    Ambiguous {
        /// The transient 5xx status the instance returned.
        status: u16,
    },
    /// Leantime rejected the creation outright — a soft error (`{type:
    /// "error", msg}`) inside a correlated success envelope. Definite
    /// rejection: nothing was written.
    #[error("Leantime rejected ticket creation: {0}")]
    CreateRejected(String),
    /// A ticket may have been created, but the response cannot confirm it
    /// (malformed/unconfirmed envelope, or a correlated success with no
    /// usable id). Deliberately not retried.
    #[error("Unconfirmed ticket creation: {0} — the instance may have persisted the ticket; re-read the project's tickets before retrying.")]
    UnconfirmedCreate(String),
    /// A patch may have been applied, but the response cannot confirm it.
    /// Terminal: never retried, never a route-fallback/self-heal signal
    /// (SPEC-020).
    #[error("Unconfirmed ticket update: invalid JSON-RPC response — the update may or may not have been applied. Re-read the ticket before retrying.")]
    UnconfirmedPatchResponse,
    /// Defensive: the retry loop exited without returning.
    #[error("Unreachable state — please report this bug")]
    Unreachable,
}

/// Typed classification of a JSON-RPC refusal the connector knows how to
/// react to (SPEC-023). Additive on top of [`ApiError::Rpc`] — existing call
/// sites and tests keep matching `Rpc`; new capability code classifies via
/// [`ApiError::refusal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// `-32001`: the API key's role (or its project scope) denies the action.
    PermissionDenied,
    /// `-32601`: method unknown or not exposed via the `@api` allowlist.
    MethodUnavailable,
}

impl ApiError {
    /// Typed refusal classification, when this error is a JSON-RPC refusal.
    pub fn refusal(&self) -> Option<Refusal> {
        match self {
            ApiError::Rpc { code: -32001, .. } => Some(Refusal::PermissionDenied),
            ApiError::Rpc { code: -32601, .. } => Some(Refusal::MethodUnavailable),
            _ => None,
        }
    }

    /// True for `-32001` ("You are not allowed to perform this action").
    pub fn is_permission_denied(&self) -> bool {
        self.refusal() == Some(Refusal::PermissionDenied)
    }

    /// True for `-32601` (unknown method or `@api` gate refusal).
    pub fn is_method_unavailable(&self) -> bool {
        self.refusal() == Some(Refusal::MethodUnavailable)
    }
}

/// Typed strict envelope of an addTicket response (SPEC-020). Serde rejects
/// duplicate fields (a JSON `Value` would silently overwrite them), and the
/// `present` deserializer keeps an explicit `null` distinct from an absent
/// field — so `result` and `error` are genuinely XOR-checked.
#[derive(serde::Deserialize)]
struct CreateTicketEnvelope {
    jsonrpc: String,
    id: u64,
    #[serde(default, deserialize_with = "present")]
    result: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    error: Option<CreateTicketRpcError>,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum CreateTicketRpcError {
    Object {
        code: i64,
        message: String,
        data: Option<Value>,
    },
}

/// Deserialize `Some(value)` only when the field is present — combined with
/// `#[serde(default)]`, absence and explicit `null` stay distinguishable.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// Build the shared [`ApiError::Rpc`] from parsed envelope fields.
fn rpc_error(code: i64, message: &str, data: Option<&str>) -> ApiError {
    ApiError::Rpc {
        code,
        message: message.to_string(),
        data: match data {
            Some(d) if !d.is_empty() => format!(" — {d}"),
            _ => String::new(),
        },
    }
}

/// Strict typed parse of an addTicket response (SPEC-020). A correlated
/// success yields the result for tolerant id extraction (SPEC-012 shapes,
/// inside the envelope); a correlated error is a definite rejection; ANY
/// other shape is uncertainty — the instance may have persisted the ticket.
fn ticket_create_envelope(raw: &[u8], request: &Value) -> Result<Value, ApiError> {
    let unconfirmed = || ApiError::UnconfirmedCreate("invalid JSON-RPC response".into());
    // A response to a single request must be an object — serde would also
    // happily deserialize a struct from an array of its fields.
    if raw.iter().copied().find(|b| !b.is_ascii_whitespace()) != Some(b'{') {
        return Err(unconfirmed());
    }
    let envelope: CreateTicketEnvelope = serde_json::from_slice(raw).map_err(|_| unconfirmed())?;
    if envelope.jsonrpc != "2.0" || request["id"].as_u64() != Some(envelope.id) {
        return Err(unconfirmed());
    }
    match (envelope.result, envelope.error) {
        (Some(result), None) => Ok(result),
        (
            None,
            Some(CreateTicketRpcError::Object {
                code,
                message,
                data,
            }),
        ) => Err(rpc_error(
            code,
            &message,
            data.as_ref().and_then(Value::as_str),
        )),
        _ => Err(unconfirmed()),
    }
}

/// Outcome of ONE HTTP round trip — retry policy stays with the caller
/// ([`request_with_retries`]) so the sequential and concurrent paths share
/// one implementation.
enum RoundTrip {
    Ok(Value),
    /// 429 with the server's delay hint (Retry-After / X-RateLimit-Retry-After,
    /// already capped) and rate-limit hint, when present.
    TooManyRequests {
        header_delay_ms: Option<u64>,
        limit_hint: Option<u32>,
    },
    /// 502/503/504 — transient server trouble, worth retrying.
    ServerError {
        status: u16,
        reason: String,
    },
    /// Terminal: network error, parse error, oversized body, non-retryable
    /// HTTP status, or a JSON-RPC error object.
    Fail(ApiError),
}

/// Apply the auth header for a stored secret (SPEC-023): a Leantime API key
/// (`lt_…`) travels in `x-api-key`; a personal access token travels in
/// `Authorization: Bearer …` (Leantime refuses each header for the other
/// kind). Single choke point for every request path.
fn apply_auth(req: reqwest::RequestBuilder, secret: &str) -> reqwest::RequestBuilder {
    if secret.starts_with("lt_") {
        req.header("x-api-key", secret)
    } else {
        req.bearer_auth(secret)
    }
}

/// One HTTP attempt: send, classify, cap and parse the response.
async fn rpc_roundtrip(
    http: &reqwest::Client,
    url: &str,
    api_key: &str,
    body: &Value,
) -> RoundTrip {
    let mut resp = match apply_auth(http.post(url).json(body), api_key).send().await {
        Ok(r) => r,
        Err(e) => return RoundTrip::Fail(ApiError::Network(e.to_string())),
    };

    let status = resp.status().as_u16();
    let reason = resp.status().canonical_reason().unwrap_or("?").to_string();

    if [502, 503, 504].contains(&status) {
        return RoundTrip::ServerError { status, reason };
    }

    if status == 429 {
        let header_delay_ms = LeantimeClient::parse_retry_after(&resp);
        let limit_hint = resp
            .headers()
            .get("X-RateLimit-Limit")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|v| *v > 0); // 0 would cause a division by zero downstream
        return RoundTrip::TooManyRequests {
            header_delay_ms,
            limit_hint,
        };
    }

    if !resp.status().is_success() {
        return RoundTrip::Fail(ApiError::Http { status, reason });
    }

    // Bound the buffered response: a hostile instance must not be able
    // to OOM the process with a giant body. Chunked responses have no
    // content-length, so the cap is enforced WHILE accumulating, not
    // after the fact.
    const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
    if let Some(len) = resp.content_length() {
        if len as usize > MAX_RESPONSE_BYTES {
            return RoundTrip::Fail(ApiError::TooLarge(len));
        }
    }
    let mut raw = Vec::new();
    loop {
        let chunk = match resp.chunk().await {
            Ok(c) => c,
            Err(e) => return RoundTrip::Fail(ApiError::Network(e.to_string())),
        };
        let Some(chunk) = chunk else { break };
        if raw.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return RoundTrip::Fail(ApiError::TooLarge((raw.len() + chunk.len()) as u64));
        }
        raw.extend_from_slice(&chunk);
    }
    // SPEC-020: ticket creation answers a strict typed envelope — result XOR
    // error, correlated id, object form required. Any other shape is
    // UNCERTAINTY (the instance may have persisted the ticket), never a
    // plain failure.
    if body["method"] == ADD_TICKET_RPC {
        return match ticket_create_envelope(&raw, body) {
            Ok(result) => RoundTrip::Ok(result),
            Err(error) => RoundTrip::Fail(error),
        };
    }

    // SPEC-020: both patch routes must answer a correlated envelope — on
    // success as well as on failure. A malformed one may follow an applied
    // mutation: terminal uncertainty, never a success, and a malformed
    // -32601 still never acts as a capability signal (SPEC-014).
    let is_patch_route = PATCH_RPC_ROUTES.contains(&body["method"].as_str().unwrap_or(""));
    let json: Value = match serde_json::from_slice(&raw) {
        Ok(v) => v,
        Err(_) if is_patch_route => return RoundTrip::Fail(ApiError::UnconfirmedPatchResponse),
        Err(e) => return RoundTrip::Fail(ApiError::Parse(e.to_string())),
    };

    if is_patch_route {
        // Correlation: id PRESENCE (matching the SPEC-014 gate's documented
        // deviation — the transport is strictly sequential, responses pair
        // by the transport; equality is only meaningful when pipelined).
        // The typed addTicket envelope above keeps full id equality for
        // creations, where every response is also freshly parsed.
        let correlated = json.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
            && !json.get("id").map(Value::is_null).unwrap_or(true);
        let result = json.get("result");
        let error = json.get("error");
        let malformed = !correlated
            || result.is_some() == error.is_some()
            || (error.is_some()
                && (error.and_then(|e| e.get("code")).is_none()
                    || error.and_then(|e| e.get("message")).is_none()));
        if malformed {
            if error.and_then(|e| e.get("code")).and_then(Value::as_i64) == Some(-32601) {
                return RoundTrip::Fail(ApiError::Parse(
                    "Invalid method rejection response (uncorrelated JSON-RPC error)".into(),
                ));
            }
            return RoundTrip::Fail(ApiError::UnconfirmedPatchResponse);
        }
    }

    if let Some(err) = json.get("error") {
        let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
        // SPEC-014: a -32601 refusal is a CAPABILITY signal — the SPEC-011
        // route fallback and the self-heal flip both trust it. Before it can
        // act as one, require a well-formed JSON-RPC 2.0 error response:
        // jsonrpc "2.0", an error with no sibling result, and a non-null
        // id. A response failing this is parsed garbage, not a capability
        // answer — surfaced as ApiError::Parse (propagated; never memoized,
        // never a fallback trigger).
        //
        // Deviation from SPEC-014 as written: strict id-equality against
        // the request id protects a multiplexed transport; this client is
        // strictly sequential (one POST per call, response paired by the
        // transport), so requiring id PRESENCE is the meaningful check
        // here. Revisit if the transport is ever pipelined.
        if code == -32601
            && (json.get("jsonrpc").and_then(|v| v.as_str()) != Some("2.0")
                || json.get("result").is_some()
                || json.get("id").map(Value::is_null).unwrap_or(true))
        {
            return RoundTrip::Fail(ApiError::Parse(
                "Invalid method rejection response (uncorrelated JSON-RPC error)".into(),
            ));
        }
        return RoundTrip::Fail(ApiError::Rpc {
            code,
            message: err
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("?")
                .to_string(),
            data: match err.get("data").and_then(|d| d.as_str()) {
                Some(d) if !d.is_empty() => format!(" — {}", d),
                _ => String::new(),
            },
        });
    }

    RoundTrip::Ok(json.get("result").cloned().unwrap_or(Value::Null))
}

/// Drive one logical request through the shared retry policy:
/// 429 ≤ [`MAX_429_RETRIES`] with server-hinted or rate-derived delays,
/// 502/503/504 ≤ [`MAX_NETWORK_RETRIES`]. `discovered_rate_limit` persists
/// the instance's allowance when shared (sequential path) and stays
/// per-request when spawned (concurrent path) — safe either way because
/// the policy is reactive: the instance's limiter governs throughput.
/// `progress` (sequential path only) receives a notification per 429 wait.
async fn request_with_retries(
    http: &reqwest::Client,
    url: &str,
    api_key: &str,
    body: &Value,
    discovered_rate_limit: &mut Option<u32>,
    progress: Option<&mut ProgressSink>,
) -> Result<Value, ApiError> {
    let mut network_retries = 0u32;
    let mut last_429_delay = 0u64;

    for attempt in 0..=(MAX_429_RETRIES + MAX_NETWORK_RETRIES) {
        match rpc_roundtrip(http, url, api_key, body).await {
            RoundTrip::Ok(v) => return Ok(v),
            RoundTrip::ServerError { status, reason } => {
                // A 5xx after a mutation is ambiguous: the instance may have
                // applied the change before the response was lost. Reads are
                // retried transparently; mutations surface an explicit error
                // instead of risking a duplicate.
                if !is_read_request(body) {
                    return Err(ApiError::Ambiguous { status });
                }
                if (network_retries as usize) < MAX_NETWORK_RETRIES {
                    network_retries += 1;
                    let delay = if network_retries == 1 { 500 } else { 1000 };
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    continue;
                }
                return Err(ApiError::Http {
                    status,
                    reason: format!("{} (retried {} times)", reason, MAX_NETWORK_RETRIES),
                });
            }
            RoundTrip::TooManyRequests {
                header_delay_ms,
                limit_hint,
            } => {
                if discovered_rate_limit.is_none() {
                    *discovered_rate_limit = limit_hint;
                }
                if attempt < MAX_429_RETRIES {
                    let limit = discovered_rate_limit.unwrap_or(DEFAULT_RATE_LIMIT_PER_MIN);
                    let rate_delay = (60_000 / limit as u64).max(1000);
                    last_429_delay = header_delay_ms.unwrap_or(rate_delay);
                    if let Some(p) = progress.as_deref() {
                        p.stall(last_429_delay);
                    }
                    tokio::time::sleep(Duration::from_millis(last_429_delay)).await;
                    continue;
                }
                let limit = discovered_rate_limit.unwrap_or(DEFAULT_RATE_LIMIT_PER_MIN);
                return Err(ApiError::RateLimit {
                    retries: MAX_429_RETRIES,
                    waited: if last_429_delay > 0 {
                        format!(" (waited ~{}s per retry)", (last_429_delay + 500) / 1000)
                    } else {
                        String::new()
                    },
                    limit,
                });
            }
            RoundTrip::Fail(e) => return Err(e),
        }
    }

    Err(ApiError::Unreachable)
}

impl LeantimeClient {
    /// Build a client for one Leantime instance.
    pub fn new(base_url: &str, api_key: &str) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key: api_key.to_string(),
            rpc_id: 0,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                // TLS builder failures are virtually impossible with rustls;
                // falling back to the default client beats panicking in a library.
                .unwrap_or_default(),
            ticket_create_http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .build()
                // Same near-impossibility; the safety property degrades with
                // the default client but the strict envelope still holds.
                .unwrap_or_default(),
            discovered_rate_limit: None,
            status_cache: std::collections::HashMap::new(),
            user_cache: None,
            idempotency_dir: None,
            progress: None,
            patch_route: None,
            capability_denials: std::collections::HashSet::new(),
            version_cache: None,
            version_checked: false,
            role_cache: None,
            role_checked: false,
        }
    }

    /// Pin the idempotency journal to an instance profile directory.
    pub fn with_idempotency_dir(mut self, dir: impl Into<std::path::PathBuf>) -> Self {
        self.idempotency_dir = Some(dir.into());
        self
    }

    /// The configured journal base directory, if any.
    pub fn idempotency_dir(&self) -> Option<&std::path::Path> {
        self.idempotency_dir.as_deref()
    }

    /// The instance base URL this client talks to (trailing slash stripped).
    /// URL-building tools derive browser deep links from it.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// The instance's requests-per-minute allowance: discovered from 429
    /// headers when one has been seen, the documented default otherwise.
    /// Bulk tools read it to estimate batch duration.
    pub fn rate_limit(&self) -> u32 {
        self.discovered_rate_limit
            .unwrap_or(DEFAULT_RATE_LIMIT_PER_MIN)
    }

    /// Install the progress emitter for the request being dispatched
    /// (sequential path only — the server loop serializes dispatch).
    pub fn set_progress(
        &mut self,
        token: Value,
        total: Option<u64>,
        tx: tokio::sync::mpsc::UnboundedSender<String>,
    ) {
        self.progress = Some(ProgressSink::new(token, total, tx));
    }

    /// Drop the emitter — a `tools/call` is done, the next one starts clean
    /// even if it carries no `progressToken`.
    pub fn clear_progress(&mut self) {
        self.progress = None;
    }

    /// Call a Leantime JSON-RPC method (`method` without the `leantime.rpc.` prefix).
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, ApiError> {
        self.rpc_id += 1;
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "method": format!("leantime.rpc.{}", method),
            "params": params,
            "id": self.rpc_id,
        });
        let url = format!("{}/api/jsonrpc", self.base_url);
        // take/restore keeps the borrows disjoint (http vs progress) and
        // leaves no stale emitter if a future refactor returns early.
        let mut progress = self.progress.take();
        let result = request_with_retries(
            &self.http,
            &url,
            &self.api_key,
            &body,
            &mut self.discovered_rate_limit,
            progress.as_mut(),
        )
        .await;
        if let Some(p) = progress.as_mut() {
            p.step(method);
        }
        self.progress = progress;
        result
    }

    /// Create a ticket/milestone through the hardened create path (SPEC-020):
    /// dedicated HTTP client (no redirects, no transport re-sends — both
    /// double-creation vectors), strict typed envelope, one application
    /// attempt. 429s retry transparently (a 429 never executes server-side);
    /// 5xx/network surface [`ApiError::Ambiguous`] like any write. Id
    /// extraction stays tolerant INSIDE the correlated result (SPEC-012
    /// shapes: bare int/string, `["42"]` wrap); a Leantime soft error inside
    /// a correlated success is a definite rejection; anything else is
    /// [`ApiError::UnconfirmedCreate`]. The extracted id keeps its wire
    /// shape (number or string) — callers needing strings stringify.
    pub async fn create_ticket(&mut self, values: Value) -> Result<Value, ApiError> {
        self.rpc_id += 1;
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "method": ADD_TICKET_RPC,
            "params": { "values": values },
            "id": self.rpc_id,
        });
        let url = format!("{}/api/jsonrpc", self.base_url);
        // Progress flows exactly like `call` (take/restore; a step lands
        // after the attempt regardless of outcome).
        let mut progress = self.progress.take();
        let result = request_with_retries(
            &self.ticket_create_http,
            &url,
            &self.api_key,
            &body,
            &mut self.discovered_rate_limit,
            progress.as_mut(),
        )
        .await;
        if let Some(p) = progress.as_mut() {
            p.step("tickets.addTicket");
        }
        self.progress = progress;
        let result = result?;
        if crate::tools::is_leantime_error(&result) {
            return Err(ApiError::CreateRejected(crate::tools::leantime_error_msg(
                &result,
            )));
        }
        match crate::tools::created_id(&result) {
            Some(id) => Ok(id.clone()),
            None => Err(ApiError::UnconfirmedCreate(format!(
                "correlated success response without a usable id — raw: {result}"
            ))),
        }
    }

    /// Patch a ticket (or milestone — a milestone is a ticket) through the
    /// instance's available method, negotiating once and remembering the
    /// answer ([`PatchRoute`]).
    ///
    /// Contract (SPEC-011):
    /// - First call probes `tickets.patchTicket` with `{"id", "values"}` —
    ///   modern instances (≥ v3.9.0) accept it directly, so the majority
    ///   path never wastes a request.
    /// - The unambiguous "method not exposed" -32601 that names
    ///   `patchTicket` (in the message OR the data field — the ≤ v3.8.x
    ///   controller answers "Method doesn't exist: patchTicket" split
    ///   across both, BEFORE dispatching, so the probe is a server-side
    ///   no-op) switches the route to `tickets.patch` with `{"id",
    ///   "params"}` and MEMORIZES it: later calls go straight to `patch`.
    /// - Everything else — network errors, 429s, business errors, any
    ///   -32601 that does not name `patchTicket` — is NEVER memoized and
    ///   propagates as-is: a memoized route must be a proven capability,
    ///   not a guessed one.
    ///
    /// - Self-heal (stale memo): if the MEMORIZED legacy route hits the
    ///   @api gate refusal naming exactly `patch`, the only producer of
    ///   that error is a ≥ v3.9.0 controller — i.e. the instance was
    ///   upgraded while this process kept its Legacy memo (`patch` is
    ///   never gated on ≤ v3.8.x, so this cannot false-fire there). The
    ///   route flips to `patchTicket` and retries ONCE; the retry's own
    ///   failure propagates and can never re-enter the arm (only the
    ///   Legacy route flips, and the flip happens before the retry).
    ///
    /// Returns `(response, method actually used)` — `method` is the wire
    /// name (`"tickets.patchTicket"` | `"tickets.patch"`), ready to be
    /// surfaced as `apiMethod` in the caller's result envelope. Partial
    /// semantics are preserved on every route: only the provided keys are
    /// in `values`/`params`, omitted fields are never reset.
    pub async fn patch_ticket_compat(
        &mut self,
        id: &str,
        values: Value,
    ) -> Result<(Value, &'static str), ApiError> {
        let route = match self.patch_route {
            Some(r) => r,
            None => {
                match self
                    .call("tickets.patchTicket", json!({ "id": id, "values": values }))
                    .await
                {
                    Ok(v) => {
                        self.patch_route = Some(PatchRoute::PatchTicket);
                        return Ok((v, PatchRoute::PatchTicket.method()));
                    }
                    Err(ApiError::Rpc {
                        code: -32601,
                        ref message,
                        ref data,
                    }) if format!("{}{}", message, data).contains("patchTicket") => {
                        // Legacy (or future un-exposed) instance: remember
                        // BEFORE the fallback call — the probe answer is
                        // definitive even if the fallback itself fails.
                        // The method name can arrive in EITHER field: the
                        // 3.7.3 controller answers message="Method not
                        // found" + data="Method doesn't exist: patchTicket"
                        // (data carries the client's ` — ` separator), older
                        // ones put the whole sentence in the message.
                        self.patch_route = Some(PatchRoute::Patch);
                        let v = self
                            .call("tickets.patch", json!({ "id": id, "params": values }))
                            .await?;
                        return Ok((v, PatchRoute::Patch.method()));
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        let method = route.method();
        let params = json!({ "id": id, (route.params_key()): &values });
        match self.call(method, params).await {
            Ok(v) => Ok((v, method)),
            Err(ApiError::Rpc {
                code: -32601,
                ref message,
                ref data,
            }) if route == PatchRoute::Patch && is_gate_error_for(message, data, "patch") => {
                self.patch_route = Some(PatchRoute::PatchTicket);
                let v = self
                    .call(
                        PatchRoute::PatchTicket.method(),
                        json!({ "id": id, "values": &values }),
                    )
                    .await?;
                Ok((v, PatchRoute::PatchTicket.method()))
            }
            Err(e) => Err(e),
        }
    }

    /// Fetch `comments.getComments` for many tickets with bounded concurrency.
    /// Results come back in INPUT ORDER (deterministic backups); errors are
    /// per-ticket so a single failure does not drop the whole batch. Concurrency is
    /// an in-flight cap only — the retry policy stays reactive (429 backoff),
    /// so the instance's rate limit governs aggregate throughput.
    pub async fn get_comments_for_tickets(
        &mut self,
        ticket_ids: &[String],
        concurrency: usize,
    ) -> Vec<Result<Value, ApiError>> {
        if ticket_ids.is_empty() {
            return Vec::new();
        }
        let start_id = self.rpc_id + 1;
        self.rpc_id += ticket_ids.len() as u64;
        let http = self.http.clone();
        let url = format!("{}/api/jsonrpc", self.base_url);
        let api_key = self.api_key.clone();
        let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(concurrency.max(1)));

        let mut handles = Vec::with_capacity(ticket_ids.len());
        for (i, tid) in ticket_ids.iter().enumerate() {
            let http = http.clone();
            let url = url.clone();
            let api_key = api_key.clone();
            let tid = tid.clone();
            let sem = sem.clone();
            handles.push(tokio::spawn(async move {
                let _permit = sem
                    .acquire()
                    .await
                    .map_err(|e| ApiError::Network(e.to_string()))?;
                let body = serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "leantime.rpc.comments.getComments",
                    "params": {"module": "ticket", "entityId": tid},
                    "id": start_id + i as u64,
                });
                // Local limiter state per request: the shared &mut client
                // cannot cross the spawn boundary, and the policy is reactive
                // (429-driven) so per-request state is safe — the instance's
                // rate limit governs everyone regardless. No progress here:
                // the concurrent path serves CLI backup, not MCP calls.
                let mut discovered = None;
                request_with_retries(&http, &url, &api_key, &body, &mut discovered, None).await
            }));
        }
        let mut out = Vec::with_capacity(handles.len());
        for h in handles {
            match h.await {
                Ok(r) => out.push(r),
                Err(e) => out.push(Err(ApiError::Network(e.to_string()))),
            }
        }
        out
    }

    /// Parse Retry-After / X-RateLimit-Retry-After headers into milliseconds.
    /// Handles both "seconds" format and HTTP-date format (RFC 7231).
    /// Server-controlled values are capped so a hostile instance cannot
    /// freeze the whole server with an absurd delay.
    fn parse_retry_after(resp: &reqwest::Response) -> Option<u64> {
        const MAX_DELAY_MS: u64 = 60_000;
        let raw = if let Some(ra) = resp
            .headers()
            .get("Retry-After")
            .and_then(|v| v.to_str().ok())
        {
            if let Ok(secs) = ra.trim().parse::<u64>() {
                Some(secs.saturating_mul(1000))
            } else if let Ok(date) = jiff::fmt::rfc2822::parse(ra.trim()) {
                // HTTP-date format: delay = max(0, date - now)
                let now_ms = jiff::Timestamp::now().as_millisecond();
                Some((date.timestamp().as_millisecond() - now_ms).max(0) as u64)
            } else {
                None
            }
        } else {
            // X-RateLimit-Retry-After: seconds only
            resp.headers()
                .get("X-RateLimit-Retry-After")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(|s| s.saturating_mul(1000))
        };
        raw.map(|ms| ms.min(MAX_DELAY_MS))
    }

    /// Status map of a project (cached permanently per client).
    pub async fn get_status_map(&mut self, project_id: &str) -> Result<Value, ApiError> {
        if let Some(cached) = self.status_cache.get(project_id) {
            return Ok(cached.clone());
        }
        let result = self
            .call(
                "tickets.getStatusLabels",
                serde_json::json!({"projectId": project_id}),
            )
            .await?;
        self.status_cache
            .insert(project_id.to_string(), result.clone());
        Ok(result)
    }

    /// User list (cached 5 minutes).
    pub async fn get_users(&mut self) -> Result<Vec<Value>, ApiError> {
        if let Some((users, expires)) = &self.user_cache {
            if expires > &std::time::Instant::now() {
                return Ok(users.clone());
            }
        }
        let result = self.call("users.getAll", serde_json::json!({})).await?;
        let users = result.as_array().cloned().unwrap_or_default();
        self.user_cache = Some((
            users.clone(),
            std::time::Instant::now() + Duration::from_secs(300),
        ));
        Ok(users)
    }

    /// Status map key for a ticket's `status` field — numbers and numeric
    /// strings must both resolve to the same key ("3", not "\"3\"").
    fn status_key(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        }
    }

    /// Add statusLabel/statusType/statusColor to each item, in place.
    pub fn enrich_with_statuses(&self, items: &mut [Value], status_map: &Value) {
        for item in items.iter_mut() {
            if let Some(status) = item.get("status") {
                let key = Self::status_key(status);
                if let Some(info) = status_map.get(&key) {
                    if let Some(obj) = item.as_object_mut() {
                        obj.insert(
                            "statusLabel".into(),
                            info.get("name").cloned().unwrap_or(Value::Null),
                        );
                        obj.insert(
                            "statusType".into(),
                            info.get("statusType").cloned().unwrap_or(Value::Null),
                        );
                        obj.insert(
                            "statusColor".into(),
                            info.get("class").cloned().unwrap_or(Value::Null),
                        );
                    }
                }
            }
        }
    }

    /// Enrich a single ticket/milestone with statusLabel/statusType/statusColor.
    pub async fn enrich_single_with_statuses(&mut self, item: &mut Value, project_id: &str) {
        if let Ok(sm) = self.get_status_map(project_id).await {
            let mut vec = vec![std::mem::take(item)];
            self.enrich_with_statuses(&mut vec, &sm);
            *item = vec.remove(0);
        }
    }

    /// Completeness fetch of every ticket in a project (optionally filtered
    /// by extra searchCriteria such as `{"type": "milestone"}`), handling
    /// projects larger than the API's per-call limit via date-window
    /// bisection (pathological windows surface warnings).
    /// Fast path: a single unwindowed call —
    /// projects smaller than [`fetch_limit`] cost exactly one request (same
    /// as before chunking existed). When that call comes back full, the
    /// fetch falls back to date-window bisection over [1970, now + 2 days].
    /// Returns `(deduplicated items, warnings)`.
    pub async fn get_all_tickets_chunked(
        &mut self,
        project_id: &str,
        extra_criteria: Value,
    ) -> Result<(Vec<Value>, Vec<String>), ApiError> {
        let to = jiff::Timestamp::now()
            .to_zoned_datetime(jiff::tz::TimeZone::system())
            .datetime()
            .checked_add(jiff::Span::new().days(2))
            .unwrap_or_else(|_| jiff::civil::date(2100, 1, 1).at(0, 0, 0, 0));
        let from = jiff::civil::date(1970, 1, 1).at(0, 0, 0, 0);
        self.get_all_tickets_chunked_in(project_id, extra_criteria, from, to, 32)
            .await
    }

    /// Injectable core of [`get_all_tickets_chunked`] — fixed range and
    /// depth cap keep the bisection windows deterministic for tests.
    pub async fn get_all_tickets_chunked_in(
        &mut self,
        project_id: &str,
        extra_criteria: Value,
        from: jiff::civil::DateTime,
        to: jiff::civil::DateTime,
        max_depth: u32,
    ) -> Result<(Vec<Value>, Vec<String>), ApiError> {
        let limit = fetch_limit();
        let mut criteria = serde_json::json!({"currentProject": project_id});
        if let (Some(base), Some(ext)) = (criteria.as_object_mut(), extra_criteria.as_object()) {
            for (k, v) in ext {
                base.insert(k.clone(), v.clone());
            }
        }

        // Fast path: one unwindowed call. Below the limit the result is
        // complete by definition — zero extra requests for normal projects.
        let probe = self
            .call(
                "tickets.getAll",
                serde_json::json!({"searchCriteria": criteria.clone(), "limit": limit}),
            )
            .await?;
        // Order-preserving dedup: first occurrence wins, output order stays
        // the fetch order (deterministic for a given dataset).
        let mut out: Vec<Value> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for item in probe.as_array().cloned().unwrap_or_default() {
            if seen.insert(id_key(&item)) {
                out.push(item);
            }
        }
        if out.len() < limit {
            return Ok((out, Vec::new()));
        }

        // Truncation suspected — bisect [from, to] by modification date.
        // Ascending-order invariants that make this loss-free:
        // - a ticket's date only moves forward, so a ticket modified during
        //   the fetch reappears in a LATER window → duplicate, not loss
        //   (the id-keyed map absorbs duplicates);
        // - each call widens its window by ±1s because the API compares
        //   strictly (`date > from AND date < to`): without the overlap, a
        //   ticket exactly on a split boundary would fall in NO window.
        let mut warnings = Vec::new();
        let fmt = |d: jiff::civil::DateTime| {
            jiff::fmt::strtime::format("%Y-%m-%d %H:%M:%S", d)
                .expect("fixed strtime pattern is always valid")
        };
        let mut stack: Vec<(jiff::civil::DateTime, jiff::civil::DateTime, u32)> =
            vec![(from, to, 0)];
        while let Some((w_from, w_to, depth)) = stack.pop() {
            let lo = w_from - jiff::Span::new().seconds(1);
            let hi = w_to + jiff::Span::new().seconds(1);
            let mut sc = criteria.clone();
            sc["dateFrom"] = serde_json::json!(fmt(lo));
            sc["dateTo"] = serde_json::json!(fmt(hi));
            let batch = self
                .call(
                    "tickets.getAll",
                    serde_json::json!({"searchCriteria": sc, "limit": limit}),
                )
                .await?;
            let items = batch.as_array().cloned().unwrap_or_default();
            if items.len() < limit {
                for item in items {
                    if seen.insert(id_key(&item)) {
                        out.push(item);
                    }
                }
                continue;
            }
            if depth >= max_depth {
                for item in items {
                    if seen.insert(id_key(&item)) {
                        out.push(item);
                    }
                }
                warnings.push(format!(
                    "pagination depth cap reached for window [{} → {}] — tickets beyond the API limit inside this window may be missing (bulk import sharing one timestamp?); raise LEANTIME_MCP_FETCH_LIMIT",
                    fmt(w_from),
                    fmt(w_to)
                ));
                continue;
            }
            match (w_to - w_from)
                // days_are_24_hours: naive (timezone-less) windows, the same
                // uniform-day semantics chrono's NaiveDateTime arithmetic had.
                .total(jiff::SpanTotal::from(jiff::Unit::Second).days_are_24_hours())
                .ok()
                .map(|secs| (secs / 2.0).floor() as i64)
                .filter(|half| *half > 0)
            {
                Some(half) => {
                    if let Ok(mid) = w_from.checked_add(jiff::Span::new().seconds(half)) {
                        stack.push((w_from, mid, depth + 1));
                        stack.push((mid, w_to, depth + 1));
                        continue;
                    }
                    warnings.push(format!(
                        "pagination window arithmetic failed at [{} → {}] — this slice may be incomplete",
                        fmt(w_from),
                        fmt(w_to)
                    ));
                }
                _ => {
                    warnings.push(format!(
                        "pagination depth cap reached for window [{} → {}] — tickets beyond the API limit inside this window may be missing; raise LEANTIME_MCP_FETCH_LIMIT",
                        fmt(w_from),
                        fmt(w_to)
                    ));
                }
            }
        }
        Ok((out, warnings))
    }
}
