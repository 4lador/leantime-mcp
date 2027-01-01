use std::future::Future;
use std::pin::Pin;

use serde_json::{json, Value};

use crate::markdown::markdown_to_html;

use super::shared::*;
use super::{error_result, ok_result, ClientRef, Tool, ToolAnnotations};

fn h_list_milestones(a: Value, cl: ClientRef) -> Pin<Box<dyn Future<Output = Value> + Send>> {
    Box::pin(async move {
        let mut c = cl.lock().await;
        let pid = a.get("projectId").and_then(|v| v.as_str()).unwrap_or("");
        match c.call("tickets.getAll", json!({"searchCriteria": {"currentProject": pid, "type": "milestone"}, "limit": crate::client::fetch_limit()})).await {
            Ok(r) => {
                let sm = c.get_status_map(pid).await.unwrap_or(json!({}));
                let mut items = r.as_array().cloned().unwrap_or_default();
                c.enrich_with_statuses(&mut items, &sm);
                ok_result(&json!(items))
            }
            Err(e) => error_result(&e.to_string()),
        }
    })
}

fn h_get_milestone(a: Value, cl: ClientRef) -> Pin<Box<dyn Future<Output = Value> + Send>> {
    Box::pin(async move {
        let mut c = cl.lock().await;
        let pid = a.get("projectId").and_then(|v| v.as_str()).unwrap_or("");
        let mid = a.get("milestoneId").and_then(|v| v.as_str()).unwrap_or("");
        match c.call("tickets.getTicket", json!({"id": mid})).await {
            Ok(mut r) => {
                c.enrich_single_with_statuses(&mut r, pid).await;
                ok_result(&r)
            }
            Err(e) => error_result(&e.to_string()),
        }
    })
}

fn h_create_milestone(a: Value, cl: ClientRef) -> Pin<Box<dyn Future<Output = Value> + Send>> {
    Box::pin(async move {
        let mut c = cl.lock().await;
        let idem_key = a.get("idempotencyKey").and_then(|v| v.as_str());
        match idempotency_check(&c, idem_key, "leantime_create_milestone") {
            // SPEC-020: a retained unconfirmed outcome replays as an error
            // envelope — no mutation is sent.
            Ok(Some(replay)) => return replay_creation_result(&replay),
            Ok(None) => {}
            Err(e) => return error_result(&e),
        }

        // SPEC-023: users only when the assignment flow needs them (see
        // h_create_ticket); `unassigned:true` skips every users call.
        let has_editor = a.get("editorId").map(|v| !v.is_null()).unwrap_or(false);
        let unassigned = a
            .get("unassigned")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mut assignment_warning: Option<String> = None;
        if has_editor || !unassigned {
            let pid = a.get("projectId").and_then(|v| v.as_str());
            let vu = match c.validation_users(pid).await {
                Ok(v) => v,
                Err(e) => return error_result(&e.to_string()),
            };
            let warn = vu.warning.clone().unwrap_or_default();
            match check_assignment(&a, vu.users.as_deref(), &warn) {
                Ok(w) => assignment_warning = w,
                Err(e) => {
                    if wants_dry_run(&a) {
                        return dry_run_result(false, vec![e], vec![], vec![]);
                    }
                    return error_result(&e);
                }
            }
        }

        // Milestones are zp_tickets rows: addTicket with type "milestone" gives the
        // richest field support (quickAddMilestone drops the description entirely).
        let mut v = json!({"headline": a.get("headline"), "type": "milestone", "projectId": a.get("projectId")});
        if let Some(d) = a.get("description").and_then(|x| x.as_str()) {
            v["description"] = json!(markdown_to_html(d));
        }
        if let Some(x) = a.get("editorId") {
            v["editorId"] = x.clone();
        }
        if let Some(x) = a.get("dateToFinish") {
            v["dateToFinish"] = x.clone();
        }
        if let Some(x) = a.get("dependentMilestone") {
            v["milestoneid"] = x.clone();
        }

        if wants_dry_run(&a) {
            let changes: Vec<Value> = v
                .as_object()
                .map(|o| {
                    o.iter()
                        .map(|(k, val)| json!({"field": k, "to": val}))
                        .collect()
                })
                .unwrap_or_default();
            let warnings: Vec<String> = assignment_warning.into_iter().collect();
            return dry_run_result(true, vec![], changes, warnings);
        }

        // SPEC-020: hardened create path — strict envelope, dedicated HTTP
        // client, uncertainty journaled under the key.
        create_ticket_result(
            &mut c,
            v,
            idem_key,
            "leantime_create_milestone",
            assignment_warning.as_deref(),
        )
        .await
    })
}

fn h_update_milestone(a: Value, cl: ClientRef) -> Pin<Box<dyn Future<Output = Value> + Send>> {
    Box::pin(async move {
        let mut c = cl.lock().await;
        let mid = a.get("milestoneId").and_then(|v| v.as_str()).unwrap_or("");
        let mut assignment_warning: Option<String> = None;
        if let Some(editor_id) = a.get("editorId").filter(|v| !v.is_null()) {
            let vu = match c.validation_users_for_ticket(mid, None).await {
                Ok(v) => v,
                Err(e) => return error_result(&e.to_string()),
            };
            let warn = vu.warning.clone().unwrap_or_default();
            match check_editor_id(editor_id, vu.users.as_deref(), &warn) {
                Ok(w) => assignment_warning = w,
                Err(e) => return error_result(&e),
            }
        }
        let mut ch = json!({});
        if let Some(v) = a.get("headline") {
            ch["headline"] = v.clone();
        }
        if let Some(d) = a.get("description").and_then(|x| x.as_str()) {
            ch["description"] = json!(markdown_to_html(d));
        }
        if let Some(x) = a.get("editorId") {
            ch["editorId"] = x.clone();
        }
        if let Some(x) = a.get("status") {
            ch["status"] = x.clone();
        }
        if let Some(x) = a.get("dateToFinish") {
            ch["dateToFinish"] = x.clone();
        }
        if let Some(x) = a.get("dependentMilestone") {
            ch["milestoneid"] = x.clone();
        }

        if ch.as_object().map(|o| o.is_empty()).unwrap_or(true) {
            if wants_dry_run(&a) {
                return dry_run_result(
                    false,
                    vec!["Nothing to update: provide at least one field to change.".into()],
                    vec![],
                    vec![],
                );
            }
            return error_result("Nothing to update: provide at least one field to change.");
        }
        if wants_dry_run(&a) {
            // One read to resolve from-values (reads are harmless — mutations
            // never happen on a dry run).
            let ms = match c.call("tickets.getTicket", json!({"id": mid})).await {
                Ok(m) if !m.is_boolean() && !is_leantime_error(&m) => m,
                Ok(_) => {
                    return dry_run_result(
                        false,
                        vec![format!("Milestone {} not found.", mid)],
                        vec![],
                        vec![],
                    )
                }
                Err(e) => return error_result(&e.to_string()),
            };
            let pid = ms
                .get("projectId")
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_default();
            let sm = c.get_status_map(&pid).await.unwrap_or(json!({}));
            let field_map: &[(&str, &str)] = &[
                ("headline", "headline"),
                ("status", "status"),
                ("editorId", "editorId"),
                ("dateToFinish", "dateToFinish"),
                ("dependentMilestone", "milestoneid"),
            ];
            let (mut changes, mut warnings) = dry_run_changes(&a, &ms, field_map, Some(&sm));
            if let Some(d) = a.get("description").and_then(|x| x.as_str()) {
                changes.push(json!({"field": "description", "to": d}));
            }
            if let Some(w) = &assignment_warning {
                warnings.push(w.clone());
            }
            return dry_run_result(true, vec![], changes, warnings);
        }
        // Execute path: one pre-patch read for the changed/unchanged envelope.
        let ms = match c.call("tickets.getTicket", json!({"id": mid})).await {
            Ok(m) if !m.is_boolean() && !is_leantime_error(&m) => m,
            Ok(_) => return error_result(&format!("Milestone {} not found.", mid)),
            Err(e) => return error_result(&e.to_string()),
        };
        let pid = ms
            .get("projectId")
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default();
        let sm = c.get_status_map(&pid).await.unwrap_or(json!({}));
        let field_map: &[(&str, &str)] = &[
            ("headline", "headline"),
            ("status", "status"),
            ("editorId", "editorId"),
            ("dateToFinish", "dateToFinish"),
            ("dependentMilestone", "milestoneid"),
        ];
        let (changed, unchanged) = execute_diff(&a, &ms, field_map, Some(&sm));
        // quickUpdateMilestone reads projectId from the session (unset for API
        // keys) — use the safe generic ticket patch instead.
        match c.patch_ticket_compat(mid, ch).await {
            Ok((r, api_method)) => {
                let mut envelope = json!({
                    "ok": mutation_ok(&r),
                    "id": mid,
                    "apiMethod": api_method,
                    "changed": changed,
                    "unchanged": unchanged,
                    "warnings": unchanged.iter().map(|u| json!({
                        "field": u["field"],
                        "reason": "already had target value",
                    })).collect::<Vec<_>>(),
                });
                if let Some(w) = &assignment_warning {
                    envelope["assignmentWarning"] = json!(w);
                }
                ok_result(&envelope)
            }
            Err(e) => error_result(&e.to_string()),
        }
    })
}

fn h_get_milestone_progress(
    a: Value,
    cl: ClientRef,
) -> Pin<Box<dyn Future<Output = Value> + Send>> {
    Box::pin(async move {
        let mut c = cl.lock().await;
        let mid = a.get("milestoneId").and_then(|v| v.as_str()).unwrap_or("");
        let ms = match c.call("tickets.getTicket", json!({"id": mid})).await {
            Ok(m) => m,
            Err(e) => return error_result(&e.to_string()),
        };
        if ms.is_boolean() || is_leantime_error(&ms) {
            return error_result(&format!("Milestone {} not found.", mid));
        }
        let pid = ms
            .get("projectId")
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default();
        let tickets = match c
            .call(
                "tickets.getAll",
                json!({"searchCriteria": {"milestone": mid, "currentProject": pid}, "limit": crate::client::fetch_limit()}),
            )
            .await
        {
            Ok(t) => t,
            Err(e) => return error_result(&e.to_string()),
        };
        let sm = c.get_status_map(&pid).await.unwrap_or(json!({}));

        let default_effort = 3.0;
        let default_priority = 3.0;
        let mut total: f64 = 0.0;
        let mut done: f64 = 0.0;
        // Missing, null, "" — or a literal 0 ("not estimated") — all fall
        // back to the defaults. Otherwise a milestone of unestimated tickets
        // would weigh 0 and report 0% forever.
        let empty_or_missing = |v: Option<&Value>, s: &str| {
            v.is_none()
                || matches!(v, Some(Value::Null))
                || v.and_then(|x| x.as_str()) == Some(s)
                || num_coerce(v, f64::NAN) == 0.0
        };
        if let Some(arr) = tickets.as_array() {
            for t in arr {
                let effort = if empty_or_missing(t.get("storypoints"), "") {
                    default_effort
                } else {
                    num_coerce(t.get("storypoints"), default_effort)
                };
                let priority = if empty_or_missing(t.get("priority"), "") {
                    default_priority
                } else {
                    num_coerce(t.get("priority"), default_priority)
                };
                let factor: f64 = match priority as i64 {
                    1 => 2.0,
                    2 => 1.75,
                    3 => 1.5,
                    4 => 1.25,
                    _ => 1.0,
                };
                let score = effort * factor;
                total += score;
                let sk = t
                    .get("status")
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .unwrap_or_default();
                if let Some(l) = sm.get(&sk) {
                    if l.get("statusType").and_then(|v| v.as_str()) == Some("DONE") {
                        done += score;
                    }
                }
            }
        }
        let pct: f64 = if total == 0.0 {
            0.0
        } else {
            done / total * 100.0
        };
        ok_result(
            &json!({ "milestoneId": mid, "percentDone": (pct * 10.0).round() / 10.0, "tickets": tickets.as_array().map(|a| a.len()).unwrap_or(0) }),
        )
    })
}

fn h_delete_milestone(a: Value, cl: ClientRef) -> Pin<Box<dyn Future<Output = Value> + Send>> {
    Box::pin(async move {
        if let Err(e) = check_destructive(a.get("confirm").and_then(|v| v.as_bool()), "milestone") {
            return error_result(&e);
        }
        let mut c = cl.lock().await;
        let id = a.get("milestoneId").and_then(|v| v.as_str()).unwrap_or("");
        match c.call("tickets.deleteMilestone", json!({ "id": id })).await {
            Ok(r) => {
                if is_leantime_error(&r) {
                    return error_result(&leantime_error_msg(&r));
                }
                ok_result(&json!({ "deleted": true, "milestoneId": id }))
            }
            Err(e) => error_result(&e.to_string()),
        }
    })
}

pub(super) fn tools() -> Vec<Tool> {
    let md = MARKDOWN_HINT;
    let assignment = ASSIGNMENT_HINT;
    vec![
        tool("leantime_list_milestones", "List all milestones for a project",
            vec![rs("projectId", "The project ID")], vec!["projectId"], Box::new(h_list_milestones)),
        tool("leantime_get_milestone", "Get details of a specific milestone",
            vec![rs("projectId", "The project ID"), rs("milestoneId", "The milestone ID")], vec!["projectId", "milestoneId"], Box::new(h_get_milestone)),
        tool_with_annotations("leantime_create_milestone", format!("Create a milestone in a project. The description is {}. {} Pass the chosen editorId (get candidates with leantime_list_project_users(projectId)), or pass unassigned: true ONLY if the user explicitly said to leave it unassigned. Call directly when the user explicitly provided every value. Prefer dryRun: true first when you chose or inferred any value (type, priority, dates…) — show the proposed fields and ask for confirmation before executing.", md, assignment),
            vec![rs("projectId", "The project ID"), rs("headline", "Milestone title"), os("description", format!("Milestone description in {}", md)), os("editorId", "Assigned user ID (required unless unassigned: true)"), ob("unassigned", "Set to true ONLY when the user explicitly requested an unassigned milestone"), os("dateToFinish", "Due date (YYYY-MM-DD)"), os("dependentMilestone", "Parent milestone ID"), ob("dryRun", DRY_RUN_DESC), os("idempotencyKey", TICKET_CREATION_IDEMPOTENCY_HINT)],
            vec!["projectId", "headline"], Box::new(h_create_milestone), ToolAnnotations::write()),
        tool_with_annotations("leantime_update_milestone", format!("Update an existing milestone. Only the provided fields are changed (Leantime's patch API — only the provided fields change). The description is {}. Call directly when every value was explicitly given or resolves unambiguously. Prefer dryRun: true first when you interpreted the request or chose values yourself — show the from → to diff and ask for confirmation before executing.", md),
            vec![rs("milestoneId", "The milestone ID"), os("headline", "New milestone title"), os("description", format!("New description in {}", md)), os("editorId", "New assigned user ID (validates against the project's users (leantime_list_project_users))"), on("status", "New status ID"), os("dateToFinish", "New due date (YYYY-MM-DD)"), os("dependentMilestone", "New parent milestone ID"), ob("dryRun", DRY_RUN_DESC)],
            vec!["milestoneId"], Box::new(h_update_milestone), ToolAnnotations::write()),
        tool("leantime_get_milestone_progress", "Get the completion percentage of a milestone (weighted by effort and priority of its tickets, mirroring Leantime's own formula)",
            vec![rs("milestoneId", "The milestone ID")], vec!["milestoneId"], Box::new(h_get_milestone_progress)),
        tool_with_annotations("leantime_delete_milestone", "Delete a milestone (its tickets are kept). Destructive: requires explicit user approval (confirm: true) unless LEANTIME_MCP_DESTRUCTIVE_POLICY is set otherwise.",
            vec![rs("milestoneId", "The milestone ID"), ob("confirm", "MUST be true to actually delete (ask the user for explicit approval first)")],
            vec!["milestoneId"], Box::new(h_delete_milestone), ToolAnnotations::destructive()),
    ]
}
