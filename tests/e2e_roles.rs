//! SPEC-023 role & scope e2e against a real Leantime instance.
//!
//! Opt-in: `LEANTIME_E2E=roles` + `LEANTIME_URL` + role keys
//! (`LEANTIME_API_KEY_EDITOR` / `LEANTIME_API_KEY_MANAGER` or the files
//! `${LEANTIME_KEY_DIR:-/tmp}/key-editor` / `key-manager` written by
//! `scripts/local-instance-bootstrap.sh`).
//!
//! `LEANTIME_E2E_STRICT_PERMS=1` (set on the Leantime ≥ 3.19 jobs) asserts
//! the role boundaries strictly. Without it (older images) a capability may
//! legally succeed (pre-3.19 did not enforce page permissions on project
//! methods) — an error must still be the actionable permission message.
//!
//! Safety rails: every created entity is captured; cleanup deletes the
//! tickets/comments/timesheets created here and hides (state -1) the scratch
//! projects — never deletes anything this suite did not create.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use leantmcp::client::LeantimeClient;
use leantmcp::tools;

type ClientRef = std::sync::Arc<tokio::sync::Mutex<LeantimeClient>>;

struct CallResult {
    is_error: bool,
    text: String,
    parsed: Value,
}

struct RoleE2e {
    client: ClientRef,
    registry: Vec<tools::Tool>,
    tag: String,
    tickets: Vec<String>,
    comments: Vec<String>,
    projects: Vec<String>,
}

fn strict_perms() -> bool {
    std::env::var("LEANTIME_E2E_STRICT_PERMS").ok().as_deref() == Some("1")
}

fn role_key(kind: &str) -> Option<String> {
    let env_name = match kind {
        "editor" => "LEANTIME_API_KEY_EDITOR",
        _ => "LEANTIME_API_KEY_MANAGER",
    };
    if let Ok(v) = std::env::var(env_name) {
        if !v.trim().is_empty() {
            return Some(v.trim().to_string());
        }
    }
    let dir = std::env::var("LEANTIME_KEY_DIR").unwrap_or_else(|_| "/tmp".into());
    let path = std::path::Path::new(&dir).join(format!("key-{}", kind));
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn url() -> Option<String> {
    std::env::var("LEANTIME_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
}

fn enabled() -> bool {
    std::env::var("LEANTIME_E2E").ok().as_deref() == Some("roles")
}

impl RoleE2e {
    fn new(role: &str, key: &str, url: &str) -> Self {
        let client = LeantimeClient::new(url, key);
        let tag = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        Self {
            client: std::sync::Arc::new(tokio::sync::Mutex::new(client)),
            registry: tools::create_registry(),
            tag: format!("e2e-roles-{}-{}", role, tag),
            tickets: Vec::new(),
            comments: Vec::new(),
            projects: Vec::new(),
        }
    }

    fn handler(&self, name: &str) -> &tools::Tool {
        self.registry
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("tool {} not found", name))
    }

    async fn call(&self, name: &str, args: Value) -> CallResult {
        let tool = self.handler(name);
        let r = (tool.handler)(args, self.client.clone()).await;
        let text = r["content"][0]["text"].as_str().unwrap_or("").to_string();
        let is_error = r["isError"] == json!(true);
        let parsed = serde_json::from_str::<Value>(&text)
            .unwrap_or_else(|_| json!(text.strip_prefix("Error: ").unwrap_or(&text)));
        CallResult {
            is_error,
            text,
            parsed,
        }
    }
}

fn ok<'a>(r: &'a CallResult, label: &str) -> &'a CallResult {
    assert!(!r.is_error, "[{}] unexpected error: {}", label, r.text);
    r
}

fn err_contains(r: &CallResult, needles: &[&str], label: &str) {
    assert!(r.is_error, "[{}] expected an error, got: {}", label, r.text);
    for needle in needles {
        assert!(
            r.text.contains(needle),
            "[{}] error should contain {:?}, got: {}",
            label,
            needle,
            r.text
        );
    }
}

/// A permission denial: the actionable message must carry the missing
/// right/role wording (never the raw Leantime one-liner only).
fn assert_actionable_denial(r: &CallResult, role: &str, label: &str) {
    err_contains(r, &["permission denied", role], label);
}

fn id_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
    .trim_matches('"')
    .to_string()
}

#[tokio::test]
async fn editor_role_e2e() {
    if !enabled() {
        eprintln!("  ⚠ SKIPPED: set LEANTIME_E2E=roles (+ LEANTIME_URL, role keys) to run");
        return;
    }
    let Some(url) = url() else {
        eprintln!("  ⚠ SKIPPED: LEANTIME_URL missing");
        return;
    };
    let Some(key) = role_key("editor") else {
        eprintln!("  ⚠ SKIPPED: no Editor key (LEANTIME_API_KEY_EDITOR or key-editor file)");
        return;
    };
    let mut e = RoleE2e::new("editor", &key, &url);

    // Project scope: the bootstrap key is assigned to a visible project.
    let r = e.call("leantime_list_projects", json!({})).await;
    let projects = ok(&r, "list_projects").parsed.clone();
    let pid = projects
        .as_array()
        .and_then(|a| a.first())
        .and_then(|p| p.get("id"))
        .map(id_str)
        .unwrap_or_else(|| panic!("Editor key sees no project: {}", r.text));
    let pid = pid.as_str();
    println!("  editor project: {}", pid);

    // Project-scoped users list works for any role (editorId candidates).
    let r = e
        .call("leantime_list_project_users", json!({"projectId": pid}))
        .await;
    let project_users = ok(&r, "list_project_users").parsed.clone();
    let editor_id = project_users
        .as_array()
        .and_then(|a| a.first())
        .and_then(|u| u.get("id"))
        .map(id_str);

    // Clients: direct (old) or derived from projects (3.19 fallback) — ok either way.
    let r = e.call("leantime_list_clients", json!({})).await;
    let clients = ok(&r, "list_clients").parsed.clone();
    let client_id = clients
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c| c.get("id"))
        .map(id_str)
        .unwrap_or_else(|| "1".into());

    // Global roster: Administrator-only on ≥ 3.19. The tool is project-aware:
    // without projectId it falls back to the visible project's users (single
    // project) or lists the visible projects when several exist; with an
    // explicit projectId it calls the project scope directly.
    let r = e.call("leantime_list_users", json!({})).await;
    if r.is_error {
        assert!(strict_perms(), "[list_users] unexpected error: {}", r.text);
        assert_actionable_denial(&r, "Administrator", "list_users");
        assert!(r.text.contains("projectId"), "{}", r.text);
    } else {
        let users = &ok(&r, "list_users").parsed;
        assert!(
            users.as_array().map(|a| !a.is_empty()).unwrap_or(false),
            "list_users returned no users: {}",
            r.text
        );
    }

    let r = e
        .call("leantime_list_users", json!({"projectId": pid}))
        .await;
    let scoped = ok(&r, "list_users(projectId)").parsed.clone();
    if let Some(expected) = editor_id.as_deref() {
        let found = scoped
            .as_array()
            .map(|a| {
                a.iter()
                    .any(|u| u.get("id").map(id_str).as_deref() == Some(expected))
            })
            .unwrap_or(false);
        assert!(
            found,
            "user {} not in list_users(projectId) result: {}",
            expected, r.text
        );
    }

    // Company-wide timesheets report: manager+ on ≥ 3.19.
    let r = e
        .call(
            "leantime_list_timesheets",
            json!({"dateFrom": "2020-01-01", "dateTo": "2030-01-01"}),
        )
        .await;
    if r.is_error {
        assert_actionable_denial(&r, "Company Manager", "list_timesheets");
    } else {
        assert!(
            !strict_perms(),
            "[list_timesheets] must be refused for Editor on ≥ 3.19"
        );
    }

    // Project creation/edition: manager+ on ≥ 3.19; pre-3.19 did not enforce.
    let scratch_name = format!("{}-scratch", e.tag);
    let r = e
        .call(
            "leantime_create_project",
            json!({"name": scratch_name, "clientId": client_id}),
        )
        .await;
    if r.is_error {
        assert_actionable_denial(&r, "Company Manager", "create_project");
    } else {
        assert!(
            !strict_perms(),
            "[create_project] must be refused for Editor on ≥ 3.19"
        );
        let new_pid = id_str(&r.parsed["id"]);
        if !new_pid.is_empty() {
            e.projects.push(new_pid);
        }
    }

    let r = e
        .call(
            "leantime_update_project",
            json!({"projectId": pid, "name": scratch_name}),
        )
        .await;
    if r.is_error {
        assert_actionable_denial(&r, "Company Manager", "update_project");
    } else {
        assert!(
            !strict_perms(),
            "[update_project] must be refused for Editor on ≥ 3.19"
        );
    }

    // Tickets: unassigned create must work with ZERO users calls (the
    // Leantime ≥ 3.19 non-admin path); editorId validation falls back to
    // the project's users.
    let headline = format!("{}-ticket", e.tag);
    let r = e
        .call(
            "leantime_create_ticket",
            json!({"projectId": pid, "headline": headline, "unassigned": true}),
        )
        .await;
    let created = ok(&r, "create_ticket unassigned").parsed.clone();
    let tid = id_str(&created["id"]);
    assert!(!tid.is_empty(), "no ticket id in {}", r.text);
    e.tickets.push(tid.clone());

    if let Some(eid) = &editor_id {
        let h2 = format!("{}-ticket-editor", e.tag);
        let r = e
            .call(
                "leantime_create_ticket",
                json!({"projectId": pid, "headline": h2, "editorId": eid}),
            )
            .await;
        let c2 = ok(&r, "create_ticket with editorId").parsed.clone();
        assert!(
            c2.get("assignmentWarning").is_none(),
            "editorId should validate against project users: {}",
            r.text
        );
        let t2 = id_str(&c2["id"]);
        e.tickets.push(t2.clone());

        let r = e
            .call(
                "leantime_update_ticket",
                json!({"ticketId": t2, "editorId": eid, "headline": format!("{}-updated", e.tag)}),
            )
            .await;
        let u = ok(&r, "update_ticket editorId").parsed.clone();
        assert!(
            u.get("assignmentWarning").is_none(),
            "editorId should validate against project users: {}",
            r.text
        );
    }

    // Comments: add, list, delete (Editor holds comments.create).
    let r = e
        .call(
            "leantime_add_comment",
            json!({"ticketId": tid, "text": format!("{}-comment", e.tag)}),
        )
        .await;
    ok(&r, "add_comment");
    let r = e
        .call("leantime_list_comments", json!({"ticketId": tid}))
        .await;
    let comments = ok(&r, "list_comments").parsed.clone();
    let comment_id = comments
        .as_array()
        .and_then(|a| {
            a.iter().find(|c| {
                c.get("text")
                    .or_else(|| c.get("comment"))
                    .and_then(|t| t.as_str())
                    .map(|t| t.contains(&format!("{}-comment", e.tag)))
                    .unwrap_or(false)
            })
        })
        .and_then(|c| c.get("id"))
        .map(id_str);
    if let Some(cid) = comment_id {
        e.comments.push(cid.clone());
        let r = e
            .call(
                "leantime_delete_comment",
                json!({"commentId": cid, "confirm": true}),
            )
            .await;
        ok(&r, "delete_comment");
        e.comments.clear();
    } else {
        eprintln!("  ⚠ comment id not found in list_comments: {}", r.text);
    }

    // Log time on the unassigned ticket; cleanup the entry before deleting
    // the ticket (never leave booked time behind).
    let r = e
        .call("leantime_log_time", json!({"ticketId": tid, "hours": 1}))
        .await;
    ok(&r, "log_time");
    let r = e
        .call("leantime_get_ticket_time", json!({"ticketId": tid}))
        .await;
    ok(&r, "get_ticket_time");

    // Cleanup its timesheet entry (own entries only — editor's own-time
    // permission). Resolve our own API user id via users.getUser (self).
    {
        let mut c = e.client.lock().await;
        let own = c.call("users.getUser", json!({})).await.ok();
        let own_id = own
            .as_ref()
            .and_then(|v| {
                v.as_array()
                    .and_then(|a| a.first())
                    .or(Some(v))
                    .and_then(|o| o.get("id"))
            })
            .map(id_str);
        if let Some(uid) = own_id {
            if let Ok(entries) = c
                .call(
                    "timesheets.getAll",
                    json!({"dateFrom": "2020-01-01", "dateTo": "2030-01-01", "userId": uid}),
                )
                .await
            {
                if let Some(arr) = entries.as_array() {
                    for entry in arr {
                        let entry_ticket = entry
                            .get("ticketId")
                            .or_else(|| entry.get("ticket"))
                            .map(id_str);
                        if entry_ticket.as_deref() == Some(tid.as_str()) {
                            if let Some(eid) = entry.get("id").map(id_str) {
                                let _ = c.call("timesheets.deleteTime", json!({"id": eid})).await;
                            }
                        }
                    }
                }
            }
        }
    }

    // Cleanup tickets (captured this run only).
    for t in std::mem::take(&mut e.tickets) {
        let r = e
            .call(
                "leantime_delete_ticket",
                json!({"ticketId": t, "confirm": true}),
            )
            .await;
        ok(&r, "delete_ticket cleanup");
    }
    // Hide (never delete) any project this suite created.
    for p in std::mem::take(&mut e.projects) {
        let mut c = e.client.lock().await;
        let _ = c
            .call(
                "projects.editProject",
                json!({"id": p, "values": {"name": format!("{}-hidden", e.tag), "state": -1}}),
            )
            .await;
    }
    assert!(e.comments.is_empty(), "captured comments not cleaned");
    println!("✓ e2e roles: Editor green");
}

#[tokio::test]
async fn company_manager_role_e2e() {
    if !enabled() {
        eprintln!("  ⚠ SKIPPED: set LEANTIME_E2E=roles (+ LEANTIME_URL, role keys) to run");
        return;
    }
    let Some(url) = url() else {
        eprintln!("  ⚠ SKIPPED: LEANTIME_URL missing");
        return;
    };
    let Some(key) = role_key("manager") else {
        eprintln!(
            "  ⚠ SKIPPED: no Company Manager key (LEANTIME_API_KEY_MANAGER or key-manager file)"
        );
        return;
    };
    let mut e = RoleE2e::new("manager", &key, &url);

    let r = e.call("leantime_list_projects", json!({})).await;
    let projects = ok(&r, "list_projects").parsed.clone();
    assert!(
        projects.as_array().map(|a| !a.is_empty()).unwrap_or(false),
        "Manager key sees no project: {}",
        r.text
    );
    let first_pid = projects
        .as_array()
        .and_then(|a| a.first())
        .and_then(|p| p.get("id"))
        .map(id_str)
        .unwrap_or_default();

    let r = e.call("leantime_list_clients", json!({})).await;
    let clients = ok(&r, "list_clients").parsed.clone();
    let client_id = clients
        .as_array()
        .and_then(|a| a.first())
        .and_then(|c| c.get("id"))
        .map(id_str)
        .unwrap_or_else(|| "1".into());

    // Company-wide timesheets: manager+ — allowed on every version.
    let r = e
        .call(
            "leantime_list_timesheets",
            json!({"dateFrom": "2020-01-01", "dateTo": "2030-01-01"}),
        )
        .await;
    ok(&r, "list_timesheets");

    // Global roster stays Administrator-only on ≥ 3.19 even for manager;
    // `leantime_list_users` routes to project scope instead (single visible
    // project fallback, actionable list when several, or explicit projectId).
    let r = e.call("leantime_list_users", json!({})).await;
    if r.is_error {
        assert!(strict_perms(), "[list_users] unexpected error: {}", r.text);
        assert_actionable_denial(&r, "Administrator", "list_users");
        assert!(
            r.text.contains("Visible projects") || r.text.contains("No project is visible"),
            "{}",
            r.text
        );
        assert!(r.text.contains("projectId"), "{}", r.text);
    } else {
        assert!(
            r.parsed.is_array(),
            "list_users should return a user array: {}",
            r.text
        );
    }

    let r = e
        .call("leantime_list_users", json!({"projectId": first_pid}))
        .await;
    let scoped = ok(&r, "list_users(projectId)").parsed.clone();
    assert!(
        scoped.is_array(),
        "list_users(projectId) should return an array: {}",
        r.text
    );

    // Project creation + immediate access: the key created the project, so
    // it must be able to read it and work inside it without extra ticking.
    let name = format!("{}-project", e.tag);
    let r = e
        .call(
            "leantime_create_project",
            json!({"name": name, "clientId": client_id}),
        )
        .await;
    let created = ok(&r, "create_project").parsed.clone();
    let pid = id_str(&created["id"]);
    assert!(!pid.is_empty(), "no project id in {}", r.text);
    e.projects.push(pid.clone());

    let r = e.call("leantime_list_projects", json!({})).await;
    let projects = ok(&r, "list_projects after create").parsed.clone();
    let visible = projects
        .as_array()
        .map(|a| {
            a.iter()
                .any(|p| p.get("id").map(id_str).as_deref() == Some(pid.as_str()))
        })
        .unwrap_or(false);
    assert!(
        visible,
        "project created by the key is not visible to it: {}",
        r.text
    );

    let r = e
        .call("leantime_get_project", json!({"projectId": pid}))
        .await;
    ok(&r, "get_project created");

    let r = e
        .call(
            "leantime_update_project",
            json!({"projectId": pid, "name": format!("{}-renamed", e.tag)}),
        )
        .await;
    ok(&r, "update_project");

    let r = e
        .call(
            "leantime_create_ticket",
            json!({"projectId": pid, "headline": format!("{}-ticket", e.tag), "unassigned": true}),
        )
        .await;
    let ticket = ok(&r, "create_ticket in new project").parsed.clone();
    let tid = id_str(&ticket["id"]);
    assert!(!tid.is_empty(), "no ticket id in {}", r.text);
    e.tickets.push(tid.clone());

    // Cleanup: delete the ticket, hide the scratch project.
    let r = e
        .call(
            "leantime_delete_ticket",
            json!({"ticketId": tid, "confirm": true}),
        )
        .await;
    ok(&r, "delete_ticket cleanup");
    e.tickets.clear();
    for p in std::mem::take(&mut e.projects) {
        let mut c = e.client.lock().await;
        let hidden = c
            .call(
                "projects.editProject",
                json!({"id": p, "values": {"name": format!("{}-hidden", e.tag), "state": -1}}),
            )
            .await;
        assert!(
            hidden.is_ok(),
            "hide scratch project {} failed: {:?}",
            p,
            hidden.err().map(|e| e.to_string())
        );
    }
    println!("✓ e2e roles: Company Manager green");
}
