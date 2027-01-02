//! Cross-domain helpers shared by the tool modules.

use serde_json::{json, Value};

use crate::client::LeantimeClient;

use super::{error_result, ok_result, Handler, Tool, ToolAnnotations};

/// The three reusable description fragments used across tool schemas.
pub(super) const MARKDOWN_HINT: &str = "Markdown (## headings, lists, - [ ] checklists, **bold**, `code`, links) — converted to rich HTML for Leantime's editor";
/// Assignment rule shown to agents on create tools.
pub(super) const ASSIGNMENT_HINT: &str =
    "You MUST ask the user who to assign to. Pass editorId or unassigned: true.";
/// Schema description of the `idempotencyKey` parameter (mutation creates).
pub(super) const IDEMPOTENCY_HINT: &str = "Reuse the same key to safely retry this exact call — a retried call with an already-succeeded key returns the original result without writing again. Generate a fresh key for each new logical operation";
/// Creation tools journal unconfirmed outcomes too (SPEC-020): a replay of a
/// retained uncertainty sends no mutation and resurfaces the uncertainty.
pub(super) const TICKET_CREATION_IDEMPOTENCY_HINT: &str = "Reuse the same key for the same call to replay a retained result without writing again — including a retained unconfirmed outcome (no mutation is sent; reconcile with Leantime first). Generate a fresh key for each new logical operation";

/// Idempotency gate for mutation handlers: `Ok(None)` = proceed (miss or no
/// key), `Ok(Some(env))` = replay — return it directly, `Err(msg)` =
/// actionable error (invalid key, or key already used by another tool).
pub(super) fn idempotency_check(
    c: &LeantimeClient,
    key: Option<&str>,
    tool: &'static str,
) -> Result<Option<Value>, String> {
    let Some(key) = key else {
        return Ok(None);
    };
    crate::idempotency::validate_key(key)?;
    match crate::idempotency::lookup(c.idempotency_dir(), key, tool) {
        crate::idempotency::Lookup::Hit(mut result) => {
            if let Some(obj) = result.as_object_mut() {
                obj.insert("idempotentReplay".into(), Value::Bool(true));
            }
            Ok(Some(result))
        }
        crate::idempotency::Lookup::Mismatch(other) => Err(format!(
            "idempotencyKey \"{}\" was already used by {} — use a fresh key for each new logical operation",
            key, other
        )),
        crate::idempotency::Lookup::Miss => Ok(None),
    }
}

/// Record a successful result under the key. Returns a warning string on
/// journal failure — the mutation succeeded, so a journal issue must not
/// fail the response.
pub(super) fn idempotency_note(
    c: &LeantimeClient,
    key: Option<&str>,
    tool: &'static str,
    result: &Value,
) -> Option<String> {
    let key = key?;
    crate::idempotency::record(c.idempotency_dir(), key, tool, result).err()
}

/// Replay a recorded creation entry (SPEC-020): a retained unconfirmed
/// outcome resurfaces as an ERROR envelope — no mutation is sent, and the
/// recorded uncertainty is surfaced for reconciliation — while a confirmed
/// result replays as a normal success envelope.
pub(super) fn replay_creation_result(replay: &Value) -> Value {
    match replay.get("unconfirmedCreation").and_then(Value::as_str) {
        Some(message) => error_result(&format!(
            "{message} — a previous call with this idempotencyKey was left unconfirmed; reconcile with Leantime before reusing a fresh key."
        )),
        None => ok_result(replay),
    }
}

/// Run a creation through the hardened path and journal its outcome
/// (SPEC-020): confirmed → `{id}` + journal; [`ApiError::UnconfirmedCreate`]
/// → error envelope + `{"unconfirmedCreation": message}` journaled under the
/// key (a same-key replay then sends NO mutation); any other error → plain
/// error envelope.
pub(super) async fn create_ticket_result(
    c: &mut LeantimeClient,
    values: Value,
    key: Option<&str>,
    tool: &'static str,
    assignment_warning: Option<&str>,
) -> Value {
    match c.create_ticket(values).await {
        Ok(id) => {
            let mut result = json!({ "id": id });
            if let Some(w) = idempotency_note(c, key, tool, &result) {
                result["idempotencyWarning"] = json!(w);
            }
            if let Some(w) = assignment_warning {
                result["assignmentWarning"] = json!(w);
            }
            ok_result(&result)
        }
        Err(error @ crate::client::ApiError::UnconfirmedCreate(_)) => {
            let message = error.to_string();
            let mut result = error_result(&message);
            if let Some(key) = key {
                if let Some(w) = crate::idempotency::record(
                    c.idempotency_dir(),
                    key,
                    tool,
                    &json!({ "unconfirmedCreation": message }),
                )
                .err()
                {
                    result["idempotencyWarning"] = json!(w);
                }
            }
            result
        }
        Err(e) => error_result(&e.to_string()),
    }
}

/// Rate-limit note shown on bulk tools.
pub(super) const RATE_LIMIT_NOTE: &str = "The server transparently retries on 429 rate limits. On low-limit instances (10 req/min default), large batches may take several minutes — prefer chunks of ≤ 10 items per call.";

/// Typical MCP client timeout (opencode ≈ 60 s). A batch estimated to
/// outlast it must be flagged BEFORE execution — the client may abort with
/// a timeout while the server keeps writing, which reads as a failure.
pub(super) const TYPICAL_CLIENT_TIMEOUT_SECS: u64 = 60;
/// Safety margin: warn when the estimate crosses timeout − margin.
const TIMEOUT_WARNING_MARGIN_SECS: u64 = 10;

/// Pessimistic duration estimate for a sequential batch of `n` API calls
/// against an instance allowing `rate_limit` req/min. The first burst
/// (`rate_limit` calls) passes untrottled; every full window beyond costs
/// ~60 s of 429 backoff; each call adds a flat per-request latency.
pub(super) fn estimated_batch_seconds(n: usize, rate_limit: u32) -> u64 {
    let n = (n.max(1)) as u64;
    let rate = rate_limit.max(1) as u64;
    let extra_windows = n.saturating_sub(1) / rate;
    extra_windows * 60 + n * 2
}

/// The early warning #632 asks for: a batch whose ESTIMATED duration
/// exceeds a typical MCP client timeout must not present as a silent
/// client-side failure. `None` when the batch should complete comfortably
/// inside the budget.
pub(super) fn batch_timeout_warning(n: usize, rate_limit: u32) -> Option<String> {
    let est = estimated_batch_seconds(n, rate_limit);
    if est <= TYPICAL_CLIENT_TIMEOUT_SECS - TIMEOUT_WARNING_MARGIN_SECS {
        return None;
    }
    Some(format!(
        "Estimated duration ~{}min{}s for {} API calls at ~{}/req-min — longer than typical MCP client timeouts (~{}s): the client may abort with a timeout while this server keeps writing. Prefer chunks of ≤ {} items per call; always pass an idempotencyKey; if a client timeout occurs, VERIFY the result (list/get) before any retry — do not blind-retry.",
        est / 60,
        est % 60,
        n,
        rate_limit,
        TYPICAL_CLIENT_TIMEOUT_SECS,
        rate_limit,
    ))
}

/// The rule quoted verbatim in assignment-enforcement errors.
pub(super) const ASSIGNMENT_RULE: &str =
    "You MUST ask the user who the ticket should be assigned to before calling this tool.";

/// Valid hour kinds for `timesheets.logTime`.
pub(super) const HOUR_KINDS: [&str; 6] = [
    "GENERAL_BILLABLE",
    "GENERAL_NOT_BILLABLE",
    "PROJECTMANAGEMENT",
    "DEVELOPMENT",
    "BUGFIXING_NOT_BILLABLE",
    "TESTING",
];

/// Maximum items per bulk batch.
pub(super) const MAX_BATCH: usize = 50;

/// Schema description of the `dryRun` parameter (shared by all mutation tools).
pub(super) const DRY_RUN_DESC: &str =
    "Validate without executing — returns what would change without making any API call";

/// True when the caller asked for a dry run.
pub(super) fn wants_dry_run(a: &Value) -> bool {
    a.get("dryRun").and_then(|v| v.as_bool()).unwrap_or(false)
}

/// Standard dry-run verdict. A failed validation is NOT an MCP error — the
/// dry-run did its job; the agent reads `valid` and `errors`.
pub(super) fn dry_run_result(
    valid: bool,
    errors: Vec<String>,
    changes: Vec<Value>,
    warnings: Vec<String>,
) -> Value {
    super::ok_result(&serde_json::json!({
        "dryRun": true,
        "valid": valid,
        "errors": errors,
        "changes": changes,
        "warnings": warnings,
    }))
}

/// Loose equality for dry-run from/to comparisons: numeric strings compare
/// numerically ("3" == 3), everything else compares as strings.
pub(super) fn loose_eq(a: &Value, b: &Value) -> bool {
    if a == b {
        return true;
    }
    let s = |v: &Value| match v {
        Value::String(x) => x.clone(),
        other => other.to_string(),
    };
    if let (Some(x), Some(y)) = (s(a).parse::<f64>().ok(), s(b).parse::<f64>().ok()) {
        return x == y;
    }
    s(a) == s(b)
}

/// Build the dry-run change list for an update: `from`/`to` per provided
/// field, resolved against the current entity. `status_map` (optional) adds
/// a human-readable `label` on status changes. Returns (changes, warnings) —
/// a warning is emitted when the field already holds the target value.
/// `description` is deliberately NOT mapped here (markdown→HTML makes the
/// from-value noisy); handlers push a `to`-only entry for it.
pub(super) fn dry_run_changes(
    args: &Value,
    current: &Value,
    field_map: &[(&str, &str)],
    status_map: Option<&Value>,
) -> (Vec<Value>, Vec<String>) {
    let mut changes = Vec::new();
    let mut warnings = Vec::new();
    for (arg_key, entity_key) in field_map {
        let to = match args.get(arg_key) {
            Some(v) if !v.is_null() => v.clone(),
            _ => continue,
        };
        let from = current.get(*entity_key).cloned().unwrap_or(Value::Null);
        let same = loose_eq(&to, &from);
        let mut entry = serde_json::json!({"field": arg_key, "from": from, "to": to});
        if *arg_key == "status" {
            if let Some(sm) = status_map {
                let label = |v: &Value| -> String {
                    let key = match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    sm.get(&key)
                        .and_then(|l| l.get("name"))
                        .and_then(|n| n.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| key.clone())
                };
                entry["label"] = serde_json::json!(format!(
                    "{} → {}",
                    label(&entry["from"]),
                    label(&entry["to"])
                ));
            }
        }
        if same {
            warnings.push(format!("{} already has this value", arg_key));
        }
        changes.push(entry);
    }
    (changes, warnings)
}

/// Execution-time diff for result envelopes: fields that will actually
/// change (`changed`, with from/to) vs fields already holding the target
/// value (`unchanged`). Same mapping logic as `dry_run_changes`, but
/// split for the agent-facing response — "what did this call really do".
pub(super) fn execute_diff(
    args: &Value,
    current: &Value,
    field_map: &[(&str, &str)],
    status_map: Option<&Value>,
) -> (Vec<Value>, Vec<Value>) {
    let mut changed = Vec::new();
    let mut unchanged = Vec::new();
    for (arg_key, entity_key) in field_map {
        let to = match args.get(arg_key) {
            Some(v) if !v.is_null() => v.clone(),
            _ => continue,
        };
        let from = current.get(entity_key).cloned().unwrap_or(Value::Null);
        let same = loose_eq(&to, &from);
        let mut entry = Value::Null;
        if *arg_key == "status" {
            if let Some(sm) = status_map {
                let label = |v: &Value| -> String {
                    let key = match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    sm.get(&key)
                        .and_then(|l| l.get("name"))
                        .and_then(|n| n.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| key.clone())
                };
                entry = serde_json::json!({
                    "field": arg_key,
                    "from": from,
                    "to": to,
                    "label": format!("{} → {}", label(&from), label(&to)),
                });
            }
        }
        if entry.is_null() {
            entry = serde_json::json!({"field": arg_key, "from": from, "to": to});
        }
        if same {
            unchanged.push(serde_json::json!({"field": arg_key, "value": to}));
        } else {
            changed.push(entry);
        }
    }
    (changed, unchanged)
}

/// Leantime services report errors as objects like `{msg, type: "error"}` —
/// surface them as tool errors.
pub(crate) fn is_leantime_error(v: &Value) -> bool {
    v.get("type").and_then(|t| t.as_str()) == Some("error") && v.get("msg").is_some()
}

/// Extract the `msg` field of a Leantime soft error.
pub(crate) fn leantime_error_msg(v: &Value) -> String {
    v.get("msg")
        .and_then(|m| m.as_str())
        .unwrap_or("Leantime error")
        .to_string()
}

/// Extract the newly created entity's id from an `addTicket`/`addProject`
/// response, tolerating BOTH wire shapes: bare scalar id on Leantime ≥
/// v3.8.0 (the Jsonrpc `settype` scalar-wrap removal — commit `0ab8dab0`)
/// and the single-element array wrap on ≤ v3.7.3 (SPEC-012). Anything
/// else (soft error `{msg, type}`, empty container, missing id) is
/// `None` — the caller must treat that as a FAILED creation with the raw
/// response surfaced, never as a silent empty id.
pub(crate) fn created_id(v: &Value) -> Option<&Value> {
    let effective = match v {
        Value::Array(a) if a.len() == 1 => &a[0],
        _ => v,
    };
    match effective {
        Value::Number(_) | Value::String(_) => Some(effective),
        _ => None,
    }
}

/// Interpret a mutation response as success/failure.
///
/// Leantime's JSON-RPC controller (`app/Domain/Api/Controllers/Jsonrpc.php`)
/// funnels every service return through `settype($response, 'array')`, which
/// wraps scalars in a single-element array: a successful `tickets.patch`
/// comes back as `[true]` and a failure as `[false]` — never a bare `true`.
/// Older/patched versions have also been seen returning plain scalars, so
/// anything that is neither a Leantime soft error nor a (possibly wrapped)
/// `false` counts as success.
pub(super) fn mutation_ok(v: &Value) -> bool {
    let effective = match v {
        Value::Array(a) if a.len() == 1 => &a[0],
        _ => v,
    };
    !(is_leantime_error(v) || effective == &Value::Bool(false))
}

/// True when a single-entity read came back "nothing there".
///
/// Same wire quirk as [`mutation_ok`]: the JSON-RPC controller wraps scalar
/// service returns in a single-element array, so a missing ticket reaches us
/// as `[false]` — and bare `false` or a soft-error object occur on other
/// versions. An empty container is treated as absent too: a real ticket,
/// milestone or comment is always a non-empty object with an id.
pub(super) fn is_absent(v: &Value) -> bool {
    let effective = match v {
        Value::Array(a) if a.len() == 1 => &a[0],
        _ => v,
    };
    match effective {
        Value::Bool(false) | Value::Null => true,
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

/// Fetch the global user roster (cached 5 min) as simplified `(id, name)`
/// pairs. `Err` keeps the typed [`crate::client::ApiError`] so callers can
/// tell a permission refusal (`-32001`) apart from a transport failure.
pub(super) async fn get_users_simplified(
    c: &mut LeantimeClient,
) -> Result<Vec<(String, String)>, crate::client::ApiError> {
    let users = c.get_users().await?;
    Ok(crate::compat::users_simplified(&users))
}

/// "1 (Ada Lovelace), 2 (Bob)" — used in error messages listing candidates.
pub(super) fn users_list(users: &[(String, String)]) -> String {
    users
        .iter()
        .map(|(id, name)| format!("{} ({})", id, name))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Project-scoped user list for assignment (the valid `editorId` candidates
/// for a project): `projects.getUsersAssignedToProject` works for Editor and
/// Company Manager roles on Leantime ≥ 3.19, where the global roster
/// (`users.getAll`) is admin-only. Shared by `leantime_list_project_users`
/// and the project fallback of `leantime_list_users`.
pub(super) async fn project_users_result(c: &mut LeantimeClient, pid: &str) -> Value {
    match c
        .call(
            "projects.getUsersAssignedToProject",
            json!({"projectId": pid}),
        )
        .await
    {
        Ok(r) => {
            let simplified: Vec<Value> = r
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|u| {
                            let mut o = json!({
                                "id": u.get("id").map(|v| match v { Value::String(s) => json!(s), other => json!(other.to_string()) }).unwrap_or(json!("")),
                                "name": format!("{} {}",
                                    u.get("firstname").and_then(|v| v.as_str()).unwrap_or(""),
                                    u.get("lastname").and_then(|v| v.as_str()).unwrap_or("")).trim(),
                            });
                            if let Some(role) = u.get("projectRole") {
                                if !role.is_null() {
                                    o["role"] = role.clone();
                                }
                            }
                            o
                        })
                        .collect()
                })
                .unwrap_or_default();
            ok_result(&json!(simplified))
        }
        Err(e) if e.is_permission_denied() => error_result(&crate::compat::denied_message(
            crate::compat::Cap::UsersOfProject,
            &e,
        )),
        Err(e) => error_result(&e.to_string()),
    }
}

/// Assignment enforcement on create (SPEC-023). `users` is `None` when the
/// key cannot obtain a user list (non-admin role on Leantime ≥ 3.19 without
/// a project-scoped fallback): a provided `editorId` is then accepted
/// UNVERIFIED and a warning returned — validation degrades, it never blocks
/// a write the key is otherwise allowed to make. Error messages match the TS
/// edition (the confirm prompt normalizes its double-space template artifact
/// — TS renders "delete this  ticket", we emit "delete this ticket").
pub(super) fn check_assignment(
    args: &Value,
    users: Option<&[(String, String)]>,
    degraded_warning: &str,
) -> Result<Option<String>, String> {
    let editor_id = args.get("editorId").filter(|v| !v.is_null());
    let unassigned = args
        .get("unassigned")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if editor_id.is_none() && !unassigned {
        let candidates = match users {
            Some(users) => users_list(users),
            None => {
                "(list unavailable for this API key — use leantime_list_project_users)".to_string()
            }
        };
        return Err(format!(
            "Assignment required: {} Then pass either editorId or unassigned: true (ONLY if the user explicitly opted out of assignment). Available users: {}",
            ASSIGNMENT_RULE, candidates
        ));
    }
    if let Some(id) = editor_id {
        let Some(users) = users else {
            return Ok(Some(degraded_warning.to_string()));
        };
        let id_str = match id {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        if !users.iter().any(|(uid, _)| *uid == id_str) {
            return Err(format!(
                "editorId \"{}\" does not exist. Available users: {}",
                id_str,
                users_list(users)
            ));
        }
    }
    Ok(None)
}

/// editorId validation on update (SPEC-023) — only when the assignment
/// actually changes. `users: None` → accepted unverified with a warning.
pub(super) fn check_editor_id(
    editor_id: &Value,
    users: Option<&[(String, String)]>,
    degraded_warning: &str,
) -> Result<Option<String>, String> {
    let Some(users) = users else {
        return Ok(Some(degraded_warning.to_string()));
    };
    let id_str = match editor_id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    if !users.iter().any(|(uid, _)| *uid == id_str) {
        return Err(format!(
            "editorId \"{}\" does not exist. Available users: {}",
            id_str,
            users_list(users)
        ));
    }
    Ok(None)
}

/// LEANTIME_MCP_DESTRUCTIVE_POLICY: ask (default) | deny | allow.
/// Messages match the TS edition, except the confirm prompt normalizes its
/// double-space template artifact ("delete this ticket", not "delete this  ticket").
pub(super) fn check_destructive(confirm: Option<bool>, what: &str) -> Result<(), String> {
    let policy = std::env::var("LEANTIME_MCP_DESTRUCTIVE_POLICY")
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    match policy.as_str() {
        "deny" => Err(format!(
            "Destructive operations are disabled on this server (LEANTIME_MCP_DESTRUCTIVE_POLICY=deny). Deleting this {} is refused. Ask the server administrator to change the policy if this deletion is really needed.",
            what
        )),
        "allow" => Ok(()),
        _ => {
            if confirm != Some(true) {
                Err(format!(
                    "Confirmation required: ask the user for EXPLICIT approval to delete this {}, then retry with confirm: true. NEVER pass confirm: true without the user's explicit consent.",
                    what
                ))
            } else {
                Ok(())
            }
        }
    }
}

/// Numeric coercion mirroring TS `Number()`: numbers pass through, numeric
/// strings parse, anything else falls back to the default.
pub(super) fn num_coerce(v: Option<&Value>, default: f64) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(default),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(default),
        _ => default,
    }
}

/// Leantime dates come as "YYYY-MM-DD" or "YYYY-MM-DD HH:MM:SS" — epoch
/// millis, local time (matches the TS `new Date(...)` semantics).
pub(super) fn parse_leantime_ts(s: &str) -> Option<i64> {
    parse_leantime_ts_in(jiff::tz::TimeZone::system(), s)
}

/// Testable core of [`parse_leantime_ts`] — the timezone is injected so the
/// DST-ambiguity semantics can be exercised deterministically in tests.
fn parse_leantime_ts_in(tz: jiff::tz::TimeZone, s: &str) -> Option<i64> {
    let normalized = if s.len() == 10 {
        format!("{}T00:00:00", s)
    } else {
        s.replace(' ', "T")
    };
    jiff::fmt::strtime::parse("%Y-%m-%dT%H:%M:%S", &normalized)
        .ok()
        .and_then(|t| t.to_datetime().ok())
        // `unambiguous()` REJECTS ambiguous/nonexistent times (DST folds and
        // gaps) — the same `None` chrono's `Local.from_local_datetime(&dt)
        // .single()` produced, so ambiguous wall times yield no timestamp.
        .and_then(|dt| tz.to_ambiguous_zoned_datetime(dt).unambiguous().ok())
        .map(|z| z.timestamp().as_millisecond())
}

// ---------------------------------------------------------------------------
// JSON-schema property helpers
// ---------------------------------------------------------------------------

fn schema(props: Vec<(String, Value)>, required: Vec<&str>) -> Value {
    let mut properties = serde_json::Map::new();
    for (k, v) in props {
        properties.insert(k, v);
    }
    serde_json::json!({ "type": "object", "properties": properties, "required": required })
}

/// Build a Tool from its parts (schema assembled from the property list).
pub(super) fn tool(
    name: &'static str,
    description: impl Into<String>,
    props: Vec<(String, Value)>,
    required: Vec<&str>,
    handler: Handler,
) -> Tool {
    tool_with_annotations(
        name,
        description,
        props,
        required,
        handler,
        ToolAnnotations::readonly(),
    )
}

/// Build a Tool with explicit MCP annotations.
pub(super) fn tool_with_annotations(
    name: &'static str,
    description: impl Into<String>,
    props: Vec<(String, Value)>,
    required: Vec<&str>,
    handler: Handler,
    annotations: ToolAnnotations,
) -> Tool {
    Tool {
        name,
        description: description.into(),
        schema: schema(props, required),
        annotations,
        handler,
    }
}

/// Required string property.
pub(super) fn rs(name: &str, desc: impl Into<String>) -> (String, Value) {
    (
        name.to_string(),
        serde_json::json!({ "type": "string", "description": desc.into() }),
    )
}

/// Optional string property.
pub(super) fn os(name: &str, desc: impl Into<String>) -> (String, Value) {
    (
        name.to_string(),
        serde_json::json!({ "type": "string", "description": desc.into(), "optional": true }),
    )
}

/// Optional number property.
pub(super) fn on(name: &str, desc: impl Into<String>) -> (String, Value) {
    (
        name.to_string(),
        serde_json::json!({ "type": "number", "description": desc.into(), "optional": true }),
    )
}

/// Required number property.
pub(super) fn rn(name: &str, desc: impl Into<String>) -> (String, Value) {
    (
        name.to_string(),
        serde_json::json!({ "type": "number", "description": desc.into() }),
    )
}

/// Optional boolean property.
pub(super) fn ob(name: &str, desc: impl Into<String>) -> (String, Value) {
    (
        name.to_string(),
        serde_json::json!({ "type": "boolean", "description": desc.into(), "optional": true }),
    )
}

// ---------------------------------------------------------------------------
// Tests — parse_leantime_ts (jiff migration semantics)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod leantime_ts_tests {
    use super::parse_leantime_ts_in;

    fn paris() -> jiff::tz::TimeZone {
        jiff::tz::TimeZone::get("Europe/Paris").unwrap()
    }

    fn as_paris_civil(ms: i64) -> String {
        jiff::Timestamp::from_millisecond(ms)
            .unwrap()
            .to_zoned_datetime(paris())
            .datetime()
            .to_string()
    }

    #[test]
    fn date_only_resolves_to_local_midnight() {
        let ms = parse_leantime_ts_in(paris(), "2026-06-15").unwrap();
        assert_eq!(as_paris_civil(ms), "2026-06-15T00:00:00");
    }

    #[test]
    fn datetime_with_space_takes_the_local_offset() {
        // June = CEST (+02:00): the same wall time in UTC would land 2 h off.
        let ms = parse_leantime_ts_in(paris(), "2026-06-15 14:30:00").unwrap();
        assert_eq!(as_paris_civil(ms), "2026-06-15T14:30:00");
    }

    #[test]
    fn iso_t_separator_is_accepted_too() {
        let ms = parse_leantime_ts_in(paris(), "2026-06-15T14:30:00").unwrap();
        assert_eq!(as_paris_civil(ms), "2026-06-15T14:30:00");
    }

    #[test]
    fn invalid_shapes_yield_none() {
        assert_eq!(parse_leantime_ts_in(paris(), "not-a-date"), None);
        assert_eq!(parse_leantime_ts_in(paris(), "2026-13-45"), None);
        assert_eq!(parse_leantime_ts_in(paris(), ""), None);
        assert_eq!(parse_leantime_ts_in(paris(), "2026-06-15 25:00:00"), None);
    }

    #[test]
    fn dst_gap_and_fold_yield_none_like_chrono_single() {
        // 2026-03-29 02:30 falls INSIDE Paris's spring-forward gap
        // (+01:00 → +02:00 at 02:00→03:00): the wall time never occurred.
        assert_eq!(parse_leantime_ts_in(paris(), "2026-03-29 02:30:00"), None);
        // 2026-10-25 02:30 occurs TWICE (fall-back fold at 03:00→02:00):
        // ambiguous → no timestamp, matching chrono's `.single()`.
        assert_eq!(parse_leantime_ts_in(paris(), "2026-10-25 02:30:00"), None);
        // The unambiguous instants around the transition still resolve.
        assert!(parse_leantime_ts_in(paris(), "2026-03-29 01:30:00").is_some());
        assert!(parse_leantime_ts_in(paris(), "2026-03-29 03:30:00").is_some());
    }
}
