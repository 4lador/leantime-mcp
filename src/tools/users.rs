//! `leantime_list_users` — user list for assignment, routed to the right
//! scope: the global roster when the role allows it; with a `projectId` (or
//! when only one project is visible) the project's own users, which works for
//! Editor / Company Manager roles on Leantime ≥ 3.19 where `users.getAll` is
//! admin-only (SPEC-023 follow-up).

use std::future::Future;
use std::pin::Pin;

use serde_json::{json, Value};

use crate::client::LeantimeClient;
use crate::compat::{denied_message, Cap};

use super::shared::{get_users_simplified, os, project_users_result, tool};
use super::{error_result, ok_result, ClientRef, Tool};

/// `(id, name)` of the projects visible to the key (from `Projects.getAll`).
fn visible_projects(payload: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(arr) = payload.as_array() {
        for p in arr {
            let id = p
                .get("id")
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_default();
            let id = id.trim_matches('"').to_string();
            if id.is_empty() {
                continue;
            }
            let name = p
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            out.push((id, name));
        }
    }
    out
}

async fn roster_or_project_fallback(c: &mut LeantimeClient) -> Value {
    // Reuse the process-wide capability memo (validated by SPEC-023): once
    // the global roster is known refused, skip the doomed call.
    let base = if c.capability_denied(Cap::UsersGlobal) {
        denied_message(
            Cap::UsersGlobal,
            &crate::client::ApiError::Rpc {
                code: -32001,
                message: "You are not allowed to perform this action.".into(),
                data: String::new(),
            },
        )
    } else {
        match get_users_simplified(c).await {
            Ok(users) => {
                let l: Vec<Value> = users
                    .iter()
                    .map(|(id, name)| json!({"id": id, "name": name}))
                    .collect();
                return ok_result(&json!(l));
            }
            Err(e) if e.is_permission_denied() => {
                c.mark_capability_denied(Cap::UsersGlobal);
                denied_message(Cap::UsersGlobal, &e)
            }
            Err(e) => return error_result(&e.to_string()),
        }
    };
    match c.call("Projects.getAll", json!({})).await {
        Ok(payload) => {
            let projects = visible_projects(&payload);
            match projects.len() {
                0 => error_result(&format!(
                    "{base} No project is visible to this API key — tick a project in Company Settings → API Keys (or make the project visible to everyone in the workspace)."
                )),
                // One visible project: transparently answer with its users —
                // the typical single-project API key.
                1 => project_users_result(c, &projects[0].0).await,
                _ => {
                    let list = projects
                        .iter()
                        .map(|(id, name)| {
                            if name.is_empty() {
                                id.clone()
                            } else {
                                format!("{id} ({name})")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    error_result(&format!(
                        "{base} Visible projects for this key: {list} — pass projectId to leantime_list_users (e.g. {{\"projectId\":\"{}\"}}) or call leantime_list_project_users.",
                        projects[0].0
                    ))
                }
            }
        }
        Err(e2) => error_result(&e2.to_string()),
    }
}

fn h_list_users(a: Value, cl: ClientRef) -> Pin<Box<dyn Future<Output = Value> + Send>> {
    Box::pin(async move {
        let mut c = cl.lock().await;
        // Explicit project scope: direct project-scoped call (least privilege,
        // no admin roster attempt).
        if let Some(pid) = a
            .get("projectId")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return project_users_result(&mut c, pid).await;
        }
        roster_or_project_fallback(&mut c).await
    })
}

pub(super) fn tools() -> Vec<Tool> {
    vec![tool(
        "leantime_list_users",
        "List users for assignment. Without projectId: the company roster when the role allows it (Administrator on Leantime ≥ 3.19), otherwise falls back to the users of the visible project (or lists the visible projects when several exist). Pass projectId to target a project directly — this also works for Editor / Company Manager roles.",
        vec![os(
            "projectId",
            "Optional project ID: return this project's users (also works for Editor / Company Manager roles on Leantime ≥ 3.19)",
        )],
        vec![],
        Box::new(h_list_users),
    )]
}
