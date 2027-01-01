use std::future::Future;
use std::pin::Pin;

use serde_json::{json, Value};

use crate::markdown::markdown_to_html;

use super::shared::*;
use super::{error_result, ok_result, ClientRef, Tool, ToolAnnotations};

fn bulk_summary(results: Vec<Value>) -> Value {
    let total = results.len();
    let created = results
        .iter()
        .filter(|r| r.get("ok") == Some(&json!(true)))
        .count();
    // SPEC-020: unconfirmed items are neither created nor failed — the
    // instance may have persisted them. Counted separately so the caller
    // reconciles instead of blind-retrying the batch.
    let unconfirmed = results
        .iter()
        .filter(|r| r.get("unconfirmed") == Some(&json!(true)))
        .count();
    json!({ "summary": { "total": total, "created": created, "failed": total - created - unconfirmed, "unconfirmed": unconfirmed }, "results": results })
}

/// Records one successful write's route, tracking mid-batch divergence.
/// The capability memo makes every write of a batch share one route —
/// EXCEPT when the self-heal (SPEC-011) flips Legacy→Modern because the
/// instance was upgraded while the batch ran. The summary must never
/// report one route when two were used.
fn record_route(wrote: &mut Option<&'static str>, mixed: &mut bool, api_method: &'static str) {
    match *wrote {
        None => *wrote = Some(api_method),
        Some(m) if m == api_method => {}
        Some(_) => *mixed = true,
    }
}

/// Summary tail shared by both bulk patch tools: `apiMethod` at summary
/// level (never per item), with an explicit `from->to` marker plus a
/// warnings entry when the batch switched routes mid-flight; empty items
/// (all-failed batch) carry no apiMethod at all.
fn summary_route_and_warnings(
    summary: &mut Value,
    wrote: Option<&'static str>,
    mixed: bool,
    mut warnings: Vec<Value>,
) {
    if let Some(m) = wrote {
        summary["summary"]["apiMethod"] = json!(if mixed {
            format!("{m}->tickets.patchTicket")
        } else {
            m.to_string()
        });
    }
    if mixed {
        warnings.push(json!({
            "field": "apiMethod",
            "reason": "route switched mid-batch — items before the switch wrote via tickets.patch, the rest via tickets.patchTicket (instance upgraded while the batch ran)",
        }));
    }
    if !warnings.is_empty() {
        summary["warnings"] = Value::Array(warnings);
    }
}

fn check_batch_len(len: usize) -> Result<(), String> {
    if len == 0 {
        return Err("Batch must contain at least 1 item.".into());
    }
    if len > MAX_BATCH {
        return Err(format!("Batch too large: max {} items.", MAX_BATCH));
    }
    Ok(())
}

/// Ticket payload for one bulk-create item (shared by the write path and
/// the dry-run preview so they can never drift apart).
fn build_create_payload(pid_num: &Value, t: &Value) -> Value {
    let mut v = json!({ "headline": t.get("headline"), "projectId": pid_num.clone() });
    if let Some(d) = t.get("description").and_then(|x| x.as_str()) {
        v["description"] = json!(markdown_to_html(d));
    }
    for (k, dst) in [
        ("type", "type"),
        ("priority", "priority"),
        ("editorId", "editorId"),
        ("tags", "tags"),
        ("dateToFinish", "dateToFinish"),
        ("planHours", "planHours"),
        ("dependingTicketId", "dependingTicketId"),
    ] {
        if let Some(x) = t.get(k) {
            v[dst] = x.clone();
        }
    }
    if let Some(x) = t.get("milestoneId") {
        v["milestoneid"] = x.clone();
    }
    if let Some(x) = t.get("sprintId") {
        v["sprint"] = x.clone();
    }
    v
}

/// Extract the new-ticket id from an addTicket response.
///
/// Wire shapes verified on real instances: 3.7.3 wraps the scalar service
/// return in a single-element array (`["42"]` — the Jsonrpc `settype`
/// quirk), 3.13.2 returns the bare id (`42`, or `"42"` as a string).
/// Returns `None` when the body carries no usable id — Leantime soft
/// errors, booleans, containers with != 1 element — so the caller can
/// surface the RAW body: a create that succeeded but whose id could not
/// be parsed must never masquerade as a clean failure row without its
/// evidence.
fn h_bulk_create(a: Value, cl: ClientRef) -> Pin<Box<dyn Future<Output = Value> + Send>> {
    Box::pin(async move {
        let mut c = cl.lock().await;
        let idem_key = a.get("idempotencyKey").and_then(|v| v.as_str());
        match idempotency_check(&c, idem_key, "leantime_bulk_create_tickets") {
            Ok(Some(replay)) => return ok_result(&replay),
            Ok(None) => {}
            Err(e) => return error_result(&e),
        }
        let pid = a.get("projectId").and_then(|v| v.as_str()).unwrap_or("");
        let tickets = a
            .get("tickets")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if let Err(e) = check_batch_len(tickets.len()) {
            return error_result(&e);
        }
        // SPEC-023: the users list is only needed to validate editorIds, and
        // only items carrying one — `unassigned:true` batches skip every
        // users call (the Leantime ≥ 3.19 non-admin path).
        let needs_users = tickets
            .iter()
            .any(|t| t.get("editorId").map(|v| !v.is_null()).unwrap_or(false));
        let mut assignment_warning: Option<String> = None;
        let users: Option<Vec<(String, String)>> = if needs_users {
            let vu = match c.validation_users(Some(pid)).await {
                Ok(v) => v,
                Err(e) => return error_result(&e.to_string()),
            };
            if vu.users.is_none() {
                assignment_warning = vu.warning.clone();
            }
            vu.users
        } else {
            None
        };

        // ---- Phase 1: Upfront validation (zero API writes) ----
        let mut errors = Vec::new();
        for (i, t) in tickets.iter().enumerate() {
            let idx = i + 1;
            let headline = t.get("headline").and_then(|v| v.as_str()).unwrap_or("");
            let has_editor = t.get("editorId").map(|v| !v.is_null()).unwrap_or(false);
            let unassigned = t
                .get("unassigned")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !has_editor && !unassigned {
                errors.push(format!(
                    "Item {} (\"{}\"): assignment required — pass editorId or unassigned: true",
                    idx, headline
                ));
            }
            if let (Some(eid), Some(users)) = (t.get("editorId"), users.as_deref()) {
                let eid_str = match eid {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                if !users.iter().any(|(uid, _)| *uid == eid_str) {
                    errors.push(format!(
                        "Item {}: editorId \"{}\" does not exist. Available: {}",
                        idx,
                        eid_str,
                        users_list(users)
                    ));
                }
            }
        }
        if !errors.is_empty() {
            if wants_dry_run(&a) {
                return dry_run_result(false, errors, vec![], vec![]);
            }
            return error_result(&format!(
                "Validation failed — NOTHING was created (all-or-nothing):\n{}",
                errors.join("\n")
            ));
        }

        // ---- Phase 1.5: dry run — same payload preview, zero writes ----
        if wants_dry_run(&a) {
            let pid_num: Value = pid.parse::<i64>().map(|n| json!(n)).unwrap_or(json!(pid));
            let items: Vec<Value> = tickets
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let v = build_create_payload(&pid_num, t);
                    let fields: Vec<Value> = v
                        .as_object()
                        .map(|o| {
                            o.iter()
                                .map(|(k, val)| json!({"field": k, "to": val}))
                                .collect()
                        })
                        .unwrap_or_default();
                    json!({
                        "index": i + 1,
                        "valid": true,
                        "headline": t.get("headline"),
                        "fields": fields,
                    })
                })
                .collect();
            let changes = vec![
                json!({"field": "tickets", "to": format!("{} items would be created", items.len())}),
            ];
            // Early timeout warning (#632): a batch estimated to outlast a
            // typical MCP client timeout is flagged BEFORE any write.
            let mut warnings: Vec<String> = Vec::new();
            if let Some(w) = &assignment_warning {
                warnings.push(w.clone());
            }
            warnings.extend(batch_timeout_warning(tickets.len(), c.rate_limit()));
            return ok_result(&json!({
                "dryRun": true,
                "valid": true,
                "errors": [],
                "changes": changes,
                "warnings": warnings,
                "items": items,
            }));
        }

        // ---- Phase 2: Sequential creation ----
        // Leantime's addTicket expects an int projectId in the bulk path
        // (isUserAssignedToProject receives null on a string) — coerce to number.
        let pid_num: Value = pid.parse::<i64>().map(|n| json!(n)).unwrap_or(json!(pid));
        let mut results = Vec::new();
        for (i, t) in tickets.iter().enumerate() {
            let v = build_create_payload(&pid_num, t);

            // SPEC-020: hardened create path per item — an unconfirmed item
            // (response lost/malformed) is neither created nor failed. Bulk
            // item ids stay stringified (historical shape).
            match c.create_ticket(v).await {
                Ok(id) => {
                    let id_str = match id {
                        Value::String(s) => s,
                        other => other.to_string(),
                    };
                    results.push(json!({ "index": i + 1, "ok": true, "id": id_str }));
                }
                Err(e @ crate::client::ApiError::UnconfirmedCreate(_)) => {
                    results.push(
                        json!({ "index": i + 1, "ok": false, "unconfirmed": true, "error": e.to_string() }),
                    );
                }
                Err(e) => {
                    results.push(json!({ "index": i + 1, "ok": false, "error": e.to_string() }))
                }
            }
        }
        let mut summary = bulk_summary(results);
        // Same warning on the execution envelope: even when the client
        // times out, the final (or replayed) result explains what happened.
        let mut warnings: Vec<Value> = Vec::new();
        if let Some(w) = &assignment_warning {
            warnings.push(json!(w));
        }
        if let Some(w) = batch_timeout_warning(tickets.len(), c.rate_limit()) {
            warnings.push(json!(w));
        }
        if !warnings.is_empty() {
            summary["warnings"] = json!(warnings);
        }
        if let Some(w) = idempotency_note(&c, idem_key, "leantime_bulk_create_tickets", &summary) {
            let mut warned = summary;
            warned["idempotencyWarning"] = json!(w);
            return ok_result(&warned);
        }
        ok_result(&summary)
    })
}

/// Patch payload for one bulk-update item (shared by the write path and
/// the dry-run preview).
fn build_update_payload(u: &Value) -> Value {
    let mut ch = json!({});
    if let Some(v) = u.get("headline") {
        ch["headline"] = v.clone();
    }
    if let Some(d) = u.get("description").and_then(|x| x.as_str()) {
        ch["description"] = json!(markdown_to_html(d));
    }
    for (k, dst) in [
        ("type", "type"),
        ("status", "status"),
        ("priority", "priority"),
        ("editorId", "editorId"),
        ("tags", "tags"),
        ("storypoints", "storypoints"),
        ("dateToFinish", "dateToFinish"),
        ("planHours", "planHours"),
    ] {
        if let Some(x) = u.get(k) {
            ch[dst] = x.clone();
        }
    }
    if let Some(x) = u.get("milestoneId") {
        ch["milestoneid"] = x.clone();
    }
    if let Some(x) = u.get("sprintId") {
        ch["sprint"] = x.clone();
    }
    ch
}

fn h_bulk_update(a: Value, cl: ClientRef) -> Pin<Box<dyn Future<Output = Value> + Send>> {
    Box::pin(async move {
        let mut c = cl.lock().await;
        let updates = a
            .get("updates")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if let Err(e) = check_batch_len(updates.len()) {
            return error_result(&e);
        }
        // Upfront: validate any editorId changes. SPEC-023: when the key
        // cannot list users (non-admin on Leantime ≥ 3.19), the check falls
        // back to the project's users; if that is unavailable too, the update
        // proceeds with a warning instead of blocking.
        let editor_ids: Vec<&Value> = updates
            .iter()
            .filter_map(|u| u.get("editorId"))
            .filter(|v| !v.is_null())
            .collect();
        let mut assignment_warning: Option<String> = None;
        if !editor_ids.is_empty() {
            let project_hint = a.get("projectId").and_then(|v| v.as_str());
            let vu = match c.validation_users(project_hint).await {
                Ok(v) => v,
                Err(e) => return error_result(&e.to_string()),
            };
            match vu.users.as_deref() {
                Some(users) => {
                    for id in &editor_ids {
                        let id_str = match id {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        if !users.iter().any(|(uid, _)| *uid == id_str) {
                            // Message byte-parity with the TS edition (bulk.ts).
                            if wants_dry_run(&a) {
                                return dry_run_result(
                                    false,
                                    vec![format!(
                                        "editorId \"{}\" does not exist — NOTHING was updated. Available: {}",
                                        id_str,
                                        users_list(users)
                                    )],
                                    vec![],
                                    vec![],
                                );
                            }
                            return error_result(&format!(
                                "editorId \"{}\" does not exist — NOTHING was updated. Available: {}",
                                id_str,
                                users_list(users)
                            ));
                        }
                    }
                }
                None => assignment_warning = vu.warning.clone(),
            }
        }

        // ---- Dry run: per-item verdicts, zero writes ----
        if wants_dry_run(&a) {
            let mut items = Vec::new();
            let mut all_valid = true;
            for (i, u) in updates.iter().enumerate() {
                let tid = match u.get("ticketId") {
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                    None => String::new(),
                };
                let ch = build_update_payload(u);
                if ch.as_object().map(|o| o.is_empty()).unwrap_or(true) {
                    all_valid = false;
                    items.push(json!({ "index": i + 1, "id": tid, "valid": false, "errors": ["no fields to update"] }));
                    continue;
                }
                let fields: Vec<Value> = ch
                    .as_object()
                    .map(|o| {
                        o.iter()
                            .map(|(k, val)| json!({"field": k, "to": val}))
                            .collect()
                    })
                    .unwrap_or_default();
                items.push(json!({ "index": i + 1, "id": tid, "valid": true, "fields": fields }));
            }
            let mut warnings: Vec<String> = Vec::new();
            if let Some(w) = &assignment_warning {
                warnings.push(w.clone());
            }
            warnings.extend(batch_timeout_warning(updates.len(), c.rate_limit()));
            return ok_result(&json!({
                "dryRun": true,
                "valid": all_valid,
                "errors": [],
                "changes": [],
                "warnings": warnings,
                "items": items,
            }));
        }

        let mut results = Vec::new();
        let mut wrote_method: Option<&'static str> = None;
        let mut mixed_route = false;
        for (i, u) in updates.iter().enumerate() {
            let tid = match u.get("ticketId") {
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => String::new(),
            };
            let ch = build_update_payload(u);

            if ch.as_object().map(|o| o.is_empty()).unwrap_or(true) {
                results.push(json!({ "index": i + 1, "ok": false, "id": tid, "error": "no fields to update" }));
                continue;
            }
            match c.patch_ticket_compat(&tid, ch).await {
                Ok((r, api_method)) => {
                    // One route per batch, EXCEPT a mid-batch self-heal
                    // (instance upgraded while the batch ran) — tracked,
                    // and the summary reports the switch explicitly.
                    record_route(&mut wrote_method, &mut mixed_route, api_method);
                    let ok = mutation_ok(&r);
                    results.push(json!({ "index": i + 1, "ok": ok, "id": tid }));
                }
                Err(e) => results.push(
                    json!({ "index": i + 1, "ok": false, "id": tid, "error": e.to_string() }),
                ),
            }
        }
        let mut summary = bulk_summary(results);
        let mut warnings = Vec::new();
        if let Some(w) = &assignment_warning {
            warnings.push(json!(w));
        }
        if let Some(w) = batch_timeout_warning(updates.len(), c.rate_limit()) {
            warnings.push(json!(w));
        }
        summary_route_and_warnings(&mut summary, wrote_method, mixed_route, warnings);
        ok_result(&summary)
    })
}

fn h_bulk_schedule(a: Value, cl: ClientRef) -> Pin<Box<dyn Future<Output = Value> + Send>> {
    Box::pin(async move {
        let mut c = cl.lock().await;
        let schedules = a
            .get("schedules")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if let Err(e) = check_batch_len(schedules.len()) {
            return error_result(&e);
        }
        let mut results = Vec::new();
        let mut wrote_method: Option<&'static str> = None;
        let mut mixed_route = false;
        for (i, s) in schedules.iter().enumerate() {
            let tid = match s.get("ticketId") {
                Some(Value::String(t)) => t.clone(),
                Some(other) => other.to_string(),
                None => String::new(),
            };
            let mut ch = json!({});
            if let Some(v) = s.get("sprintId") {
                ch["sprint"] = v.clone();
            }
            if let Some(v) = s.get("editFrom") {
                ch["editFrom"] = v.clone();
            }
            if let Some(v) = s.get("editTo") {
                ch["editTo"] = v.clone();
            }

            if ch.as_object().map(|o| o.is_empty()).unwrap_or(true) {
                results.push(json!({ "index": i + 1, "ok": false, "id": tid, "error": "nothing to schedule" }));
                continue;
            }
            match c.patch_ticket_compat(&tid, ch).await {
                Ok((r, api_method)) => {
                    record_route(&mut wrote_method, &mut mixed_route, api_method);
                    let ok = mutation_ok(&r);
                    results.push(json!({ "index": i + 1, "ok": ok, "id": tid }));
                }
                Err(e) => results.push(
                    json!({ "index": i + 1, "ok": false, "id": tid, "error": e.to_string() }),
                ),
            }
        }
        let mut summary = bulk_summary(results);
        let mut warnings = Vec::new();
        // No dry-run phase on this tool — the execution envelope is the
        // only place the timeout warning can live.
        if let Some(w) = batch_timeout_warning(schedules.len(), c.rate_limit()) {
            warnings.push(json!(w));
        }
        summary_route_and_warnings(&mut summary, wrote_method, mixed_route, warnings);
        ok_result(&summary)
    })
}

// ---------------------------------------------------------------------------
// Registry — bulk tools (part of the 43-tool registry)
// ---------------------------------------------------------------------------

pub(super) fn tools() -> Vec<Tool> {
    let rate = RATE_LIMIT_NOTE;
    vec![
        tool_with_annotations("leantime_bulk_create_tickets", format!("Create multiple tickets in one call (max {}). ALL items are validated BEFORE anything is created — if any item fails validation (missing assignment, unknown editorId), nothing is created. Descriptions are Markdown, converted to rich HTML per ticket. Each item requires editorId or unassigned: true. ALWAYS call with dryRun: true first — validate the whole batch and show the per-item preview, then execute on approval.{}", MAX_BATCH, rate),
            vec![rs("projectId", "The project ID"), ("tickets".to_string(), json!({"type": "array", "description": format!("Array of ticket specifications (max {})", MAX_BATCH), "minItems": 1, "maxItems": MAX_BATCH})), ob("dryRun", DRY_RUN_DESC), os("idempotencyKey", TICKET_CREATION_IDEMPOTENCY_HINT)],
            vec!["projectId", "tickets"], Box::new(h_bulk_create), ToolAnnotations::write()),
        tool_with_annotations("leantime_bulk_update_tickets", format!("Update multiple tickets in one call (max {}). Uses the patch API — only provided fields change. Results are per-item: some may succeed while others fail. ALWAYS call with dryRun: true first — validate the whole batch and show the per-item preview, then execute on approval.{}", MAX_BATCH, rate),
            vec![rs("projectId", "The project ID"), ("updates".to_string(), json!({"type": "array", "description": format!("Array of ticket updates (max {})", MAX_BATCH), "minItems": 1, "maxItems": MAX_BATCH})), ob("dryRun", DRY_RUN_DESC)],
            vec!["projectId", "updates"], Box::new(h_bulk_update), ToolAnnotations::write()),
        tool_with_annotations("leantime_bulk_schedule_tickets", format!("Schedule multiple tickets at once (max {}): assign to a sprint and/or set editFrom/editTo dates. Uses the safe patch API. {}", MAX_BATCH, rate),
            vec![rs("projectId", "The project ID"), ("schedules".to_string(), json!({"type": "array", "description": format!("Array of ticket schedules (max {})", MAX_BATCH), "minItems": 1, "maxItems": MAX_BATCH}))],
            vec!["projectId", "schedules"], Box::new(h_bulk_schedule), ToolAnnotations::write()),
    ]
}
