//! Exhaustive local e2e — the Rust port of tests/e2e/local.test.ts.
//!
//! Opt-in: requires LEANTIME_E2E=local + LEANTIME_URL + LEANTIME_API_KEY
//! (typically the docker Leantime from the leantime-mcp repo at :8090).
//!
//! Safety rails (identical to the TS suite):
//! - capture-on-create: every delete path calls assert_captured() FIRST and
//!   refuses to delete anything this suite did not create;
//! - scoped reads only (searchCriteria.currentProject), never unscoped getAll;
//! - cleanup hides (state: -1) the scratch projects, never deletes them;
//! - final emptiness assertion: each scratch project must be left empty.

use std::collections::HashSet;

use serde_json::{json, Value};

use leantmcp::client::LeantimeClient;
use leantmcp::tools;

type ClientRef = std::sync::Arc<tokio::sync::Mutex<LeantimeClient>>;

struct CallResult {
    is_error: bool,
    text: String,
    parsed: Value,
}

struct E2e {
    client: ClientRef,
    registry: Vec<tools::Tool>,
    // scratch state (declaration order = execution order)
    projects: Vec<String>,
    sprint: Option<String>,
    milestone: Option<String>,
    ticket: Option<String>,
    subtask: Option<String>,
    // capture registry — the "only delete what we created" rail
    c_tickets: HashSet<String>,
    c_comments: HashSet<String>,
    c_timesheets: HashSet<String>,
    c_projects: HashSet<String>,
}

impl E2e {
    fn new(url: &str, key: &str) -> Self {
        Self {
            client: std::sync::Arc::new(tokio::sync::Mutex::new(LeantimeClient::new(url, key))),
            registry: tools::create_registry(),
            projects: Vec::new(),
            sprint: None,
            milestone: None,
            ticket: None,
            subtask: None,
            c_tickets: HashSet::new(),
            c_comments: HashSet::new(),
            c_timesheets: HashSet::new(),
            c_projects: HashSet::new(),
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

    fn capture(&mut self, kind: &str, id: Value) -> String {
        let id_str = match &id {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        match kind {
            "tickets" => {
                self.c_tickets.insert(id_str.clone());
            }
            "comments" => {
                self.c_comments.insert(id_str.clone());
            }
            "timesheets" => {
                self.c_timesheets.insert(id_str.clone());
            }
            "projects" => {
                self.c_projects.insert(id_str.clone());
            }
            _ => panic!("unknown capture kind"),
        }
        id_str
    }

    fn assert_captured(&self, kind: &str, id: &str) {
        let present = match kind {
            "tickets" => self.c_tickets.contains(id),
            "comments" => self.c_comments.contains(id),
            "timesheets" => self.c_timesheets.contains(id),
            "projects" => self.c_projects.contains(id),
            _ => panic!("unknown capture kind"),
        };
        assert!(
            present,
            "SAFETY: refusing to delete {} {} — not created by this suite",
            kind, id
        );
    }
}

// ---------------------------------------------------------------- assertions

fn ok<'a>(r: &'a CallResult, label: &str) -> &'a CallResult {
    assert!(!r.is_error, "[{}] unexpected error: {}", label, r.text);
    r
}

fn err_contains(r: &CallResult, needle: &str, label: &str) {
    assert!(r.is_error, "[{}] expected an error, got: {}", label, r.text);
    assert!(
        r.text.contains(needle),
        "[{}] error should contain {:?}, got: {}",
        label,
        needle,
        r.text
    );
}

fn id_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// SPEC-011: every ticket-patch envelope surfaces the route actually used —
/// `tickets.patchTicket` (Leantime ≥ v3.9.0) or `tickets.patch` (≤ v3.8.x,
/// after the -32601 capability probe). Which one is version-dependent; that
/// one of them is present and honest is not.
fn assert_api_method(v: &Value, label: &str) {
    let m = v["apiMethod"]
        .as_str()
        .unwrap_or_else(|| panic!("[{}] missing apiMethod: {}", label, v));
    assert!(
        m == "tickets.patchTicket" || m == "tickets.patch",
        "[{}] unexpected apiMethod: {}",
        label,
        m
    );
}

// ---------------------------------------------------------------- the suite

#[tokio::test]
async fn local_e2e_exhaustive() {
    if std::env::var("LEANTIME_E2E").ok().as_deref() != Some("local") {
        eprintln!("  ⚠ SKIPPED: set LEANTIME_E2E=local (+ LEANTIME_URL, LEANTIME_API_KEY) to run");
        return;
    }
    let url = std::env::var("LEANTIME_URL").expect("LEANTIME_URL");
    let key = std::env::var("LEANTIME_API_KEY").expect("LEANTIME_API_KEY");
    std::env::set_var("LEANTIME_MCP_DESTRUCTIVE_POLICY", "ask");

    let mut e = E2e::new(&url, &key);
    let ts = jiff::Timestamp::now().as_millisecond();
    let today = jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .date()
        .to_string();

    // ================================================================ 1. projects & clients
    println!("— projects & clients");

    let clients = ok(
        &e.call("leantime_list_clients", json!({})).await,
        "list_clients",
    )
    .parsed
    .clone();
    assert!(
        !clients.as_array().map(|a| a.is_empty()).unwrap_or(true),
        "no client to attach the project to — is this a fresh instance?"
    );

    let r = e
        .call(
            "leantime_create_project",
            json!({
                "name": format!("e2e-scratch-{}", ts), "clientId": "1",
                "details": "Scratch **e2e** project — auto-created",
            }),
        )
        .await;
    let pid = e.capture("projects", ok(&r, "create_project").parsed["id"].clone());
    e.projects.push(pid.clone());
    println!("  scratch project: {}", pid);

    let proj = ok(
        &e.call("leantime_get_project", json!({"projectId": pid}))
            .await,
        "get_project",
    )
    .parsed
    .clone();
    let details = proj["details"].as_str().unwrap_or("");
    assert!(
        details.contains("<strong>e2e</strong>"),
        "markdown not converted: {}",
        details
    );

    ok(
        &e.call("leantime_get_project_progress", json!({"projectId": pid}))
            .await,
        "get_project_progress",
    );
    ok(
        &e.call(
            "leantime_update_project",
            json!({"projectId": pid, "name": format!("e2e-scratch-{}-renamed", ts)}),
        )
        .await,
        "update_project",
    );

    // findProject mangles ids ("id-modified") — both sides normalize via split('-')
    let found = ok(
        &e.call("leantime_find_projects", json!({"term": "e2e-scratch"}))
            .await,
        "find_projects",
    )
    .parsed
    .clone();
    let found_match = found
        .as_array()
        .map(|arr| {
            arr.iter()
                .any(|p| id_str(&p["id"]).split('-').next().unwrap_or("") == pid)
        })
        .unwrap_or(false);
    assert!(found_match, "scratch project not found via find_projects");

    // fresh project: empty user list is legitimate — loud-skip philosophy
    ok(
        &e.call("leantime_list_project_users", json!({"projectId": pid}))
            .await,
        "list_project_users",
    );

    let projects = ok(
        &e.call("leantime_list_projects", json!({})).await,
        "list_projects",
    )
    .parsed
    .clone();
    let listed = projects
        .as_array()
        .map(|arr| arr.iter().any(|p| id_str(&p["id"]) == pid))
        .unwrap_or(false);
    assert!(listed, "scratch project not in list_projects");

    // ================================================================ 2. sprints CRUD + current
    println!("— sprints");
    let r = e
        .call(
            "leantime_create_sprint",
            json!({
                "projectId": pid, "name": "e2e Sprint",
                "startDate": "2026-01-01", "endDate": "2030-12-31", // spans "today"
            }),
        )
        .await;
    // Sprints are NOT tickets (zp_sprints) and there is no delete_sprint tool —
    // they are torn down with the scratch project. Capturing a sprint id into
    // the ticket set made cleanup delete_ticket() a random unrelated id.
    let sprint = id_str(&ok(&r, "create_sprint").parsed["id"]);
    e.sprint = Some(sprint.clone());

    ok(
        &e.call(
            "leantime_update_sprint",
            json!({"sprintId": sprint, "name": "e2e Sprint renamed"}),
        )
        .await,
        "update_sprint",
    );

    let current = ok(
        &e.call("leantime_get_current_sprint", json!({"projectId": pid}))
            .await,
        "get_current_sprint",
    )
    .parsed
    .clone();
    assert_eq!(
        id_str(&current["current"]["id"]),
        sprint,
        "current sprint should be the one spanning today"
    );

    let sprints = ok(
        &e.call("leantime_list_sprints", json!({"projectId": pid}))
            .await,
        "list_sprints",
    )
    .parsed
    .clone();
    let listed = sprints
        .as_array()
        .map(|arr| arr.iter().any(|s| id_str(&s["id"]) == sprint))
        .unwrap_or(false);
    assert!(listed, "sprint not in list_sprints");

    // ================================================================ 3. milestones
    println!("— milestones");
    let r = e
        .call(
            "leantime_create_milestone",
            json!({"projectId": pid, "headline": "no-assignment"}),
        )
        .await;
    err_contains(
        &r,
        "Assignment required",
        "create_milestone without assignment",
    );

    let r = e.call("leantime_create_milestone", json!({
        "projectId": pid, "editorId": "1", "headline": "Jalon e2e", "description": "Jalon **e2e**",
    })).await;
    let milestone = e.capture("tickets", ok(&r, "create_milestone").parsed["id"].clone());
    e.milestone = Some(milestone.clone());

    let milestones = ok(
        &e.call("leantime_list_milestones", json!({"projectId": pid}))
            .await,
        "list_milestones",
    )
    .parsed
    .clone();
    let all_milestones = milestones
        .as_array()
        .map(|arr| arr.iter().all(|m| m["type"] == json!("milestone")))
        .unwrap_or(false);
    assert!(all_milestones, "list_milestones returned a non-milestone");

    let upd = ok(
        &e.call(
            "leantime_update_milestone",
            json!({"milestoneId": milestone, "headline": "Jalon e2e renamed"}),
        )
        .await,
        "update_milestone",
    )
    .parsed
    .clone();
    assert_eq!(
        upd["ok"],
        json!(true),
        "update_milestone envelope must report ok — real patch responses are [true], not true: {}",
        upd
    );
    assert_api_method(&upd, "update_milestone");

    let progress = ok(
        &e.call(
            "leantime_get_milestone_progress",
            json!({"milestoneId": milestone}),
        )
        .await,
        "get_milestone_progress",
    )
    .parsed
    .clone();
    assert!(
        progress["percentDone"].is_number(),
        "percentDone should be a number: {}",
        progress
    );

    // ================================================================ 4. tickets
    println!("— tickets");
    let r = e
        .call(
            "leantime_create_ticket",
            json!({"projectId": pid, "headline": "no-assignment"}),
        )
        .await;
    err_contains(
        &r,
        "Assignment required",
        "create_ticket without assignment",
    );
    let r = e
        .call(
            "leantime_create_ticket",
            json!({"projectId": pid, "headline": "bad-editor", "editorId": "999"}),
        )
        .await;
    err_contains(&r, "does not exist", "create_ticket with unknown editorId");

    let r = e
        .call(
            "leantime_create_ticket",
            json!({
                "projectId": pid, "headline": "Ticket e2e",
                "description": "## Contexte\n\n- [ ] étape\n- point",
                "sprintId": sprint, "milestoneId": milestone, "editorId": "1",
            }),
        )
        .await;
    let ticket = e.capture("tickets", ok(&r, "create_ticket").parsed["id"].clone());
    e.ticket = Some(ticket.clone());

    let t = ok(
        &e.call(
            "leantime_get_ticket",
            json!({"projectId": pid, "ticketId": ticket}),
        )
        .await,
        "get_ticket",
    )
    .parsed
    .clone();
    let desc = t["description"].as_str().unwrap_or("");
    assert!(
        desc.contains("<h2>Contexte</h2>"),
        "heading not converted: {}",
        desc
    );
    assert!(
        desc.contains("data-type=\"taskList\""),
        "task list not converted: {}",
        desc
    );
    assert_eq!(id_str(&t["editorId"]), "1");

    // Field-wiping regression: headline-only patch must NOT wipe editorId/sprint
    let upd = ok(
        &e.call(
            "leantime_update_ticket",
            json!({"ticketId": ticket, "headline": "Ticket e2e renamed"}),
        )
        .await,
        "update_ticket",
    )
    .parsed
    .clone();
    assert_eq!(
        upd["ok"],
        json!(true),
        "update_ticket envelope must report ok — real patch responses are [true], not true: {}",
        upd
    );
    assert_api_method(&upd, "update_ticket");
    let t2 = ok(
        &e.call(
            "leantime_get_ticket",
            json!({"projectId": pid, "ticketId": ticket}),
        )
        .await,
        "get_ticket re-read",
    )
    .parsed
    .clone();
    assert_eq!(id_str(&t2["editorId"]), "1", "patch wiped editorId");
    assert!(
        t2["headline"].as_str().unwrap_or("").contains("renamed"),
        "headline not renamed"
    );
    assert_eq!(id_str(&t2["sprint"]), sprint, "patch wiped sprint");

    // Scoping regression: another project's tickets must NOT leak into ours
    let r = e
        .call(
            "leantime_create_project",
            json!({"name": format!("e2e-other-{}", ts), "clientId": "1"}),
        )
        .await;
    let other_pid = e.capture(
        "projects",
        ok(&r, "create other project").parsed["id"].clone(),
    );
    e.projects.push(other_pid.clone());
    let r = e
        .call(
            "leantime_create_ticket",
            json!({
                "projectId": other_pid, "headline": "other-project ticket", "unassigned": true,
            }),
        )
        .await;
    let other_tid = e.capture(
        "tickets",
        ok(&r, "create other ticket").parsed["id"].clone(),
    );

    let listed = ok(
        &e.call("leantime_list_tickets", json!({"projectId": pid}))
            .await,
        "list_tickets",
    )
    .parsed
    .clone();
    let arr = listed.as_array().expect("list_tickets array");
    assert!(
        arr.iter().any(|t| id_str(&t["id"]) == ticket),
        "our ticket missing from list"
    );
    assert!(
        !arr.iter().any(|t| id_str(&t["id"]) == other_tid),
        "SCOPING LEAK: other project's ticket visible"
    );
    for t in arr {
        assert_eq!(
            id_str(&t["projectId"]),
            pid,
            "SCOPING LEAK: foreign projectId in list"
        );
    }

    // Subtasks
    let r = e
        .call(
            "leantime_create_ticket",
            json!({
                "projectId": pid, "headline": "Sous-tâche e2e",
                "dependingTicketId": ticket, "unassigned": true,
            }),
        )
        .await;
    let subtask = e.capture("tickets", ok(&r, "create_subtask").parsed["id"].clone());
    e.subtask = Some(subtask.clone());
    let subtasks = ok(
        &e.call("leantime_list_subtasks", json!({"ticketId": ticket}))
            .await,
        "list_subtasks",
    )
    .parsed
    .clone();
    assert!(
        subtasks
            .as_array()
            .map(|a| a.iter().any(|s| id_str(&s["id"]) == subtask))
            .unwrap_or(false),
        "subtask not listed"
    );

    // Reads
    let mine = ok(
        &e.call(
            "leantime_my_tasks",
            json!({"userId": "1", "projectId": pid}),
        )
        .await,
        "my_tasks",
    )
    .parsed
    .clone();
    assert!(
        mine.as_array()
            .map(|a| a.iter().any(|t| id_str(&t["id"]) == ticket))
            .unwrap_or(false),
        "ticket not in my_tasks"
    );
    let options = ok(
        &e.call("leantime_get_ticket_options", json!({"projectId": pid}))
            .await,
        "get_ticket_options",
    )
    .parsed
    .clone();
    for k in ["priorities", "efforts", "kanban", "types"] {
        assert!(options.get(k).is_some(), "options missing {}", k);
    }
    let statuses = ok(
        &e.call("leantime_get_statuses", json!({"projectId": pid}))
            .await,
        "get_statuses",
    )
    .parsed
    .clone();
    assert!(
        statuses.as_object().map(|o| !o.is_empty()).unwrap_or(false),
        "statuses empty"
    );
    ok(
        &e.call("leantime_get_ticket_types", json!({"projectId": pid}))
            .await,
        "get_ticket_types",
    );
    let users = ok(
        &e.call("leantime_list_users", json!({})).await,
        "list_users",
    )
    .parsed
    .clone();
    assert!(
        users
            .as_array()
            .map(|a| a.iter().any(|u| id_str(&u["id"]) == "1"))
            .unwrap_or(false),
        "user 1 not in list_users"
    );

    // ================================================================ 5. comments + timesheets
    println!("— comments + timesheets");
    ok(
        &e.call("leantime_list_comments", json!({"ticketId": ticket}))
            .await,
        "list_comments (fresh: empty ok)",
    );

    ok(
        &e.call(
            "leantime_add_comment",
            json!({
                "ticketId": ticket, "text": "Commentaire **e2e** avec `code`",
            }),
        )
        .await,
        "add_comment",
    );
    let comments = ok(
        &e.call("leantime_list_comments", json!({"ticketId": ticket}))
            .await,
        "list_comments",
    )
    .parsed
    .clone();
    let carr = comments.as_array().expect("comments array");
    assert_eq!(carr.len(), 1, "expected exactly 1 comment");
    let ctext = carr[0]["text"].as_str().unwrap_or("");
    assert!(
        ctext.contains("<strong>e2e</strong>"),
        "comment markdown not converted: {}",
        ctext
    );
    let comment = e.capture("comments", carr[0]["id"].clone());

    ok(
        &e.call(
            "leantime_update_comment",
            json!({"commentId": comment, "text": "Commentaire **e2e** édité"}),
        )
        .await,
        "update_comment",
    );

    ok(&e.call("leantime_log_time", json!({
        "ticketId": ticket, "hours": 1.5, "kind": "DEVELOPMENT", "date": today, "description": "e2e work",
    })).await, "log_time add");
    ok(
        &e.call(
            "leantime_log_time",
            json!({
                "ticketId": ticket, "hours": 2.0, "kind": "TESTING", "date": today, "mode": "set",
            }),
        )
        .await,
        "log_time set",
    );

    let time = ok(
        &e.call("leantime_get_ticket_time", json!({"ticketId": ticket}))
            .await,
        "get_ticket_time",
    )
    .parsed
    .clone();
    let total = time["totalHours"]
        .as_f64()
        .or_else(|| time["totalHours"].as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(f64::NAN);
    assert!(
        (total - 3.5).abs() < 0.01,
        "totalHours should be ~3.5, got {}",
        total
    );

    let sheets = ok(
        &e.call(
            "leantime_list_timesheets",
            json!({
                "dateFrom": today, "dateTo": today, "projectId": pid,
            }),
        )
        .await,
        "list_timesheets",
    )
    .parsed
    .clone();
    let sarr = sheets.as_array().expect("timesheets array");
    assert_eq!(
        sarr.len(),
        2,
        "expected exactly 2 entries today, got {} — dateTo end-of-day broken?",
        sarr.len()
    );
    let mut ts_entries = Vec::new();
    for s in sarr {
        ts_entries.push(e.capture("timesheets", s["id"].clone()));
    }

    // ================================================================ 6. bulk operations
    println!("— bulk (fresh client to isolate state)");
    // Direct RPC probe: the array-wrapped-id quirk at API level.
    // Id shape is version-dependent: 3.7.3 wraps the scalar (`["10"]`,
    // Jsonrpc settype), 3.13.2 returns the bare id (`10`) — capture BOTH,
    // or the probe ticket escapes the cleanup-only-captured-ids rail and
    // the final emptiness assertion fails on modern instances.
    {
        let mut probe = LeantimeClient::new(&url, &key);
        let direct = probe.call("tickets.addTicket", json!({
            "values": {"headline": "bulk direct probe", "projectId": pid.parse::<i64>().unwrap_or_default(), "editorId": "1"},
        })).await.expect("direct RPC probe");
        let direct_id = match direct.as_array().and_then(|a| a.first()) {
            Some(v) => Some(v.clone()),
            None => match &direct {
                Value::Number(_) | Value::String(_) => Some(direct.clone()),
                _ => None,
            },
        };
        if let Some(id) = direct_id {
            e.capture("tickets", id);
        }
    }

    let mut bulk_specs = Vec::new();
    for i in 0..9 {
        let mut spec = json!({
            "headline": format!("bulk ticket {}", i + 1),
            "description": "Description **bulk**",
            "type": "task",
        });
        if i % 2 == 0 {
            spec["editorId"] = json!("1");
        } else {
            spec["unassigned"] = json!(true);
        }
        bulk_specs.push(spec);
    }
    let bulk = ok(
        &e.call(
            "leantime_bulk_create_tickets",
            json!({"projectId": pid, "tickets": bulk_specs}),
        )
        .await,
        "bulk_create",
    )
    .parsed
    .clone();
    assert_eq!(
        bulk["summary"]["created"],
        json!(9),
        "bulk create summary: {} — per-item results: {}",
        bulk["summary"],
        serde_json::to_string(&bulk["results"]).unwrap_or_default()
    );
    assert_eq!(bulk["summary"]["failed"], json!(0));
    let mut bulk_ids: Vec<String> = Vec::new();
    for r in bulk["results"].as_array().expect("results") {
        assert!(r["ok"] == json!(true), "BULK ERROR: {}", r);
        bulk_ids.push(e.capture("tickets", r["id"].clone()));
    }

    // Bulk subtask
    let bulk = ok(&e.call("leantime_bulk_create_tickets", json!({
        "projectId": pid,
        "tickets": [{"headline": "bulk subtask", "dependingTicketId": bulk_ids[0], "unassigned": true}],
    })).await, "bulk subtask").parsed.clone();
    let bulk_subtask = e.capture("tickets", bulk["results"][0]["id"].clone());

    // All-or-nothing validation
    let r = e
        .call(
            "leantime_bulk_create_tickets",
            json!({
                "projectId": pid,
                "tickets": [{"headline": "ok", "unassigned": true}, {"headline": "BAD"}],
            }),
        )
        .await;
    err_contains(&r, "NOTHING was created", "bulk all-or-nothing");

    // Timeout warning (#632): a 19-item dry-run must flag the estimated
    // duration, while a 2-item dry-run stays silent. Zero writes either way.
    let warn_tickets: Vec<Value> = (1..=19)
        .map(|i| json!({"headline": format!("bulk warn {}", i), "unassigned": true}))
        .collect();
    let r = ok(
        &e.call(
            "leantime_bulk_create_tickets",
            json!({"projectId": pid, "dryRun": true, "tickets": warn_tickets}),
        )
        .await,
        "bulk dry-run timeout warning",
    )
    .parsed
    .clone();
    assert_eq!(r["dryRun"], json!(true));
    let w = r["warnings"].as_array().expect("warnings array");
    assert_eq!(w.len(), 1, "expected the timeout warning: {:?}", w);
    assert!(w[0].as_str().unwrap().contains("Estimated duration"));
    let r = ok(
        &e.call(
            "leantime_bulk_create_tickets",
            json!({
                "projectId": pid,
                "dryRun": true,
                "tickets": [{"headline": "bulk small", "unassigned": true}],
            }),
        )
        .await,
        "bulk dry-run small batch",
    )
    .parsed
    .clone();
    assert_eq!(r["warnings"], json!([]));

    // Bulk update: first 5 → status 0
    let updates: Vec<Value> = bulk_ids
        .iter()
        .take(5)
        .map(|id| {
            json!({
                "ticketId": id, "status": 0, "headline": "bulk ticket updated",
            })
        })
        .collect();
    let bulk = ok(
        &e.call(
            "leantime_bulk_update_tickets",
            json!({"projectId": pid, "updates": updates}),
        )
        .await,
        "bulk_update",
    )
    .parsed
    .clone();
    assert_eq!(
        bulk["summary"]["created"],
        json!(5),
        "bulk update summary: {}",
        bulk["summary"]
    );
    assert_api_method(&bulk["summary"], "bulk_update summary");
    // One key at the summary level — never per item.
    assert!(
        bulk["results"][0].get("apiMethod").is_none(),
        "apiMethod must stay at summary level: {}",
        bulk["results"][0]
    );
    let t = ok(
        &e.call(
            "leantime_get_ticket",
            json!({"projectId": pid, "ticketId": bulk_ids[0]}),
        )
        .await,
        "verify bulk update",
    )
    .parsed
    .clone();
    assert_eq!(id_str(&t["status"]), "0", "status not updated");

    // Bulk schedule: first 3 → sprint
    let schedules: Vec<Value> = bulk_ids
        .iter()
        .take(3)
        .map(|id| {
            json!({
                "ticketId": id, "sprintId": sprint,
            })
        })
        .collect();
    let bulk = ok(
        &e.call(
            "leantime_bulk_schedule_tickets",
            json!({"projectId": pid, "schedules": schedules}),
        )
        .await,
        "bulk_schedule",
    )
    .parsed
    .clone();
    assert_eq!(
        bulk["summary"]["created"],
        json!(3),
        "bulk schedule summary: {}",
        bulk["summary"]
    );
    assert_api_method(&bulk["summary"], "bulk_schedule summary");
    let t = ok(
        &e.call(
            "leantime_get_ticket",
            json!({"projectId": pid, "ticketId": bulk_ids[0]}),
        )
        .await,
        "verify bulk schedule",
    )
    .parsed
    .clone();
    assert_eq!(id_str(&t["sprint"]), sprint, "sprint not scheduled");

    // ================================================================ 7. destructive gating
    println!("— destructive gating");
    // (kind, id, tool, id-param name)
    let cycles: Vec<(&str, String, &str, &str)> = vec![
        (
            "tickets",
            e.subtask.clone().expect("subtask"),
            "leantime_delete_ticket",
            "ticketId",
        ),
        (
            "comments",
            comment.clone(),
            "leantime_delete_comment",
            "commentId",
        ),
        (
            "timesheets",
            ts_entries[0].clone(),
            "leantime_delete_timesheet_entry",
            "entryId",
        ),
    ];
    for (kind, id, tool_name, param) in &cycles {
        e.assert_captured(kind, id);
        let mut req = json!({ *param: id });
        let r = e.call(tool_name, req.clone()).await;
        err_contains(&r, "Confirmation required", tool_name);
        req["confirm"] = json!(true);
        let r = e.call(tool_name, req).await;
        ok(&r, tool_name);
        match *kind {
            "tickets" => {
                e.c_tickets.remove(id);
            }
            "comments" => {
                e.c_comments.remove(id);
            }
            "timesheets" => {
                e.c_timesheets.remove(id);
            }
            _ => {}
        }
    }

    // Milestone delete: refused then confirmed
    let milestone_id = e.milestone.clone().expect("milestone");
    e.assert_captured("tickets", &milestone_id);
    let r = e
        .call(
            "leantime_delete_milestone",
            json!({"milestoneId": milestone_id}),
        )
        .await;
    err_contains(&r, "Confirmation required", "delete_milestone refuse");
    let r = e
        .call(
            "leantime_delete_milestone",
            json!({"milestoneId": milestone_id, "confirm": true}),
        )
        .await;
    ok(&r, "delete_milestone confirm");
    e.c_tickets.remove(&milestone_id);

    // deny policy: refused even with confirm
    std::env::set_var("LEANTIME_MCP_DESTRUCTIVE_POLICY", "deny");
    let r = e
        .call(
            "leantime_delete_ticket",
            json!({"ticketId": bulk_subtask, "confirm": true}),
        )
        .await;
    err_contains(&r, "deny", "deny policy refuses");
    std::env::set_var("LEANTIME_MCP_DESTRUCTIVE_POLICY", "ask");

    // ================================================================ 8. cleanup
    println!("— cleanup (captured ids only)");
    let comment_ids: Vec<String> = e.c_comments.clone().into_iter().collect();
    for id in &comment_ids {
        e.assert_captured("comments", id);
        ok(
            &e.call(
                "leantime_delete_comment",
                json!({"commentId": id, "confirm": true}),
            )
            .await,
            "cleanup comment",
        );
        e.c_comments.remove(id);
    }
    let ts_ids: Vec<String> = e.c_timesheets.clone().into_iter().collect();
    for id in &ts_ids {
        e.assert_captured("timesheets", id);
        ok(
            &e.call(
                "leantime_delete_timesheet_entry",
                json!({"entryId": id, "confirm": true}),
            )
            .await,
            "cleanup timesheet",
        );
        e.c_timesheets.remove(id);
    }
    let ticket_ids: Vec<String> = e.c_tickets.clone().into_iter().collect();
    for id in &ticket_ids {
        e.assert_captured("tickets", id);
        let r = e
            .call(
                "leantime_delete_ticket",
                json!({"ticketId": id, "confirm": true}),
            )
            .await;
        ok(&r, &format!("cleanup ticket {}", id));
        e.c_tickets.remove(id);
    }

    // Emptiness assertion — scoped read only
    {
        let mut c = e.client.lock().await;
        for pid in &e.projects {
            let r = c
                .call(
                    "tickets.getAll",
                    json!({
                        "searchCriteria": {"currentProject": pid}, "limit": 500,
                    }),
                )
                .await
                .expect("cleanup emptiness check");
            let leftovers: Vec<String> = r
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|t| t["headline"].as_str().unwrap_or("?").to_string())
                        .collect()
                })
                .unwrap_or_default();
            assert!(
                leftovers.is_empty(),
                "scratch project {} not empty after cleanup — leftover: {:?}",
                pid,
                leftovers
            );
        }

        // Hide, don't delete
        for pid in &e.projects {
            c.call(
                "projects.editProject",
                json!({
                    "id": pid, "values": {"name": "e2e-scratch-hidden", "state": -1},
                }),
            )
            .await
            .expect("hide project");
        }
    }

    assert!(
        e.c_tickets.is_empty(),
        "captured tickets not empty after cleanup"
    );
    assert!(
        e.c_comments.is_empty(),
        "captured comments not empty after cleanup"
    );
    assert!(
        e.c_timesheets.is_empty(),
        "captured timesheets not empty after cleanup"
    );
    // (projects set intentionally not emptied — hiding is their cleanup)

    std::env::set_var("LEANTIME_MCP_DESTRUCTIVE_POLICY", "ask");
    println!("✓ e2e exhaustive: all sections green");
}

/// SPEC-012 — restore roundtrip against the REAL instance: create source
/// content (milestone → ticket → subtask → comment), CLI backup, CLI
/// restore, then verify on the restored project that ids were actually
/// remapped (never `""`) and the content re-reads correctly. This is the
/// test that would have caught the bare-id regression on ≥ v3.8.0 — and
/// the three contract jobs (3.7.3 / 3.13.2 / latest) now keep both wire
/// shapes covered forever.
#[tokio::test]
async fn restore_roundtrip_remaps_ids_and_persists() {
    if std::env::var("LEANTIME_E2E").ok().as_deref() != Some("local") {
        eprintln!("  ⚠ SKIPPED: set LEANTIME_E2E=local (+ LEANTIME_URL, LEANTIME_API_KEY) to run");
        return;
    }
    let url = std::env::var("LEANTIME_URL").expect("LEANTIME_URL");
    let key = std::env::var("LEANTIME_API_KEY").expect("LEANTIME_API_KEY");
    let ts = jiff::Timestamp::now().as_millisecond();
    let bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_leantmcp"));

    let mut e = E2e::new(&url, &key);

    // ================================================================ source content
    println!("— restore roundtrip: source content");
    let r = e
        .call(
            "leantime_create_project",
            json!({"name": format!("e2e-restore-src-{}", ts), "clientId": "1"}),
        )
        .await;
    let src_pid = e.capture(
        "projects",
        ok(&r, "create_restore_source").parsed["id"].clone(),
    );
    e.projects.push(src_pid.clone());

    let mid = e.capture(
        "tickets",
        ok(
            &e.call(
                "leantime_create_milestone",
                json!({"projectId": src_pid, "headline": "Jalon restore e2e", "editorId": "1"}),
            )
            .await,
            "create_restore_milestone",
        )
        .parsed["id"]
            .clone(),
    );
    let tid = e.capture(
        "tickets",
        ok(
            &e.call(
                "leantime_create_ticket",
                json!({
                    "projectId": src_pid, "headline": "Ticket restore e2e",
                    "milestoneId": mid, "editorId": "1",
                }),
            )
            .await,
            "create_restore_ticket",
        )
        .parsed["id"]
            .clone(),
    );
    let sid = e.capture(
        "tickets",
        ok(
            &e.call(
                "leantime_create_ticket",
                json!({
                    "projectId": src_pid, "headline": "Sous-tâche restore e2e",
                    "dependingTicketId": tid, "unassigned": true,
                }),
            )
            .await,
            "create_restore_subtask",
        )
        .parsed["id"]
            .clone(),
    );
    ok(
        &e.call(
            "leantime_add_comment",
            json!({"ticketId": tid, "text": "Commentaire **restore** e2e"}),
        )
        .await,
        "add_restore_comment",
    );
    println!(
        "  source: project={} milestone={} ticket={} subtask={}",
        src_pid, mid, tid, sid
    );

    // ================================================================ backup via CLI
    println!("— restore roundtrip: backup");
    let outdir = std::env::temp_dir().join(format!("leantmcp-e2e-restore-{}", ts));
    std::fs::create_dir_all(&outdir).expect("backup outdir");
    let out = tokio::process::Command::new(&bin)
        .args(["backup", "--project", &src_pid, "--full", "--output"])
        .arg(&outdir)
        .env("LEANTIME_URL", &url)
        .env("LEANTIME_API_KEY", &key)
        .output()
        .await
        .expect("run leantmcp backup");
    assert!(
        out.status.success(),
        "backup failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut backups: Vec<std::path::PathBuf> = std::fs::read_dir(&outdir)
        .expect("read outdir")
        .filter_map(|e| e.ok().map(|p| p.path()))
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("json"))
        .collect();
    assert_eq!(backups.len(), 1, "expected exactly one backup file");
    let backup = backups.swap_remove(0);
    println!("  backup: {}", backup.display());

    // ================================================================ restore via CLI
    println!("— restore roundtrip: restore");
    let out = tokio::process::Command::new(&bin)
        .args(["restore"])
        .arg(&backup)
        .arg("--confirm")
        .env("LEANTIME_URL", &url)
        .env("LEANTIME_API_KEY", &key)
        .stdin(std::process::Stdio::null()) // a status-gap prompt must fail, never hang
        .output()
        .await
        .expect("run leantmcp restore");
    assert!(
        out.status.success(),
        "restore failed: {}\nstdout: {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let manifest_path = backup.with_extension("restore-manifest.json");
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    let new_pid = id_str(&manifest["target"]["projectId"]);
    assert!(
        !new_pid.is_empty() && new_pid != "0",
        "restored project id missing from manifest: {}",
        manifest
    );
    e.projects.push(new_pid.clone()); // hide it on cleanup

    // THE regression assertion: no old→new mapping may carry an empty id.
    for kind in ["milestones", "sprints", "tickets"] {
        if let Some(map) = manifest["mapping"][kind].as_object() {
            for (old, new) in map {
                let new = new.as_str().unwrap_or("");
                assert!(
                    !new.is_empty() && new != "0",
                    "SPEC-012 regression: mapping {kind} {old} → {new:?} (silent empty id) — manifest: {manifest}"
                );
            }
        }
    }
    println!(
        "  restored into project {} — mappings: {:?}",
        new_pid, manifest["mapping"]
    );

    // ================================================================ persistence on the restored project
    println!("— restore roundtrip: persistence");
    let milestones = ok(
        &e.call("leantime_list_milestones", json!({"projectId": new_pid}))
            .await,
        "list_milestones_restored",
    )
    .parsed
    .clone();
    let ms = milestones.as_array().expect("milestones array");
    assert_eq!(ms.len(), 1, "one milestone restored");
    let new_mid = id_str(&ms[0]["id"]);
    assert_eq!(
        id_str(&manifest["mapping"]["milestones"][&mid]),
        new_mid,
        "milestone mapping mismatch"
    );
    assert_eq!(ms[0]["headline"], json!("Jalon restore e2e"));

    let tickets = ok(
        &e.call("leantime_list_tickets", json!({"projectId": new_pid}))
            .await,
        "list_tickets_restored",
    )
    .parsed
    .clone();
    let tickets = tickets.as_array().expect("tickets array");
    // list_tickets includes the milestone row (a milestone IS a ticket row
    // in Leantime) — filter it: ticket + subtask must be there.
    let tasks: Vec<&Value> = tickets
        .iter()
        .filter(|t| t["type"] != json!("milestone"))
        .collect();
    assert_eq!(
        tasks.len(),
        2,
        "ticket + subtask restored, got {}: {:?}",
        tickets.len(),
        tickets
    );
    let new_tid = id_str(&manifest["mapping"]["tickets"][&tid]);
    let new_sid = id_str(&manifest["mapping"]["tickets"][&sid]);

    let t = ok(
        &e.call(
            "leantime_get_ticket",
            json!({"projectId": new_pid, "ticketId": new_tid}),
        )
        .await,
        "get_restored_ticket",
    )
    .parsed
    .clone();
    assert_eq!(t["headline"], json!("Ticket restore e2e"));
    assert_eq!(
        id_str(&t["milestoneid"]),
        new_mid,
        "restored ticket's milestone ref not remapped to the real new milestone"
    );

    let s = ok(
        &e.call(
            "leantime_get_ticket",
            json!({"projectId": new_pid, "ticketId": new_sid}),
        )
        .await,
        "get_restored_subtask",
    )
    .parsed
    .clone();
    assert_eq!(s["headline"], json!("Sous-tâche restore e2e"));
    assert_eq!(
        id_str(&s["dependingTicketId"]),
        new_tid,
        "restored subtask's parent ref not remapped to the real new ticket"
    );

    let comments = ok(
        &e.call("leantime_list_comments", json!({"ticketId": new_tid}))
            .await,
        "list_comments_restored",
    )
    .parsed
    .clone();
    let n_comments = comments.as_array().map(|a| a.len()).unwrap_or(0);
    assert!(n_comments >= 1, "comment not restored (got {n_comments})");

    println!("✓ restore roundtrip: ids remapped, content persisted — all green");
}

/// SPEC-013 — FULL LOOP: `leantmcp setup hermes` writes the sandboxed
/// config, and Hermes's OWN health probe (`hermes mcp test`) accepts the
/// generated file end-to-end. This is the reliability test for the
/// generated artifact itself — not just its shape.
/// Opt-in: LEANTIME_E2E=local (instance up) and a hermes binary (env
/// HERMES_BIN, default: ~/.local/bin/hermes — skipped when absent, e.g. CI).
#[tokio::test]
async fn setup_hermes_generated_config_passes_hermes_mcp_test() {
    if std::env::var("LEANTIME_E2E").ok().as_deref() != Some("local") {
        eprintln!("  ⚠ SKIPPED: set LEANTIME_E2E=local (+ LEANTIME_URL, LEANTIME_API_KEY) to run");
        return;
    }
    let url = std::env::var("LEANTIME_URL").expect("LEANTIME_URL");
    let key = std::env::var("LEANTIME_API_KEY").expect("LEANTIME_API_KEY");
    let home = std::env::var("HOME").expect("HOME");
    let default_hermes = std::path::PathBuf::from(&home).join(".local/bin/hermes");
    let hermes = std::env::var_os("HERMES_BIN")
        .map(std::path::PathBuf::from)
        .unwrap_or(default_hermes);
    if !hermes.exists() {
        eprintln!(
            "  ⚠ SKIPPED: hermes binary not found at {} (set HERMES_BIN)",
            hermes.display()
        );
        return;
    }

    let ts = jiff::Timestamp::now().as_millisecond();
    let sandbox = std::env::temp_dir().join(format!("leantmcp-e2e-hermes-setup-{}", ts));

    // 1. `setup hermes` against the SANDBOX home (never the real ~/.hermes).
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_leantmcp"))
        .arg("setup")
        .arg("hermes")
        .env("HOME", &sandbox)
        .env("USERPROFILE", &sandbox)
        .env("LEANTIME_URL", &url)
        .env("LEANTIME_API_KEY", &key)
        .output()
        .await
        .expect("run leantmcp setup hermes");
    assert!(
        out.status.success(),
        "setup hermes failed: {}\nstdout: {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );

    // 2. The generated file is the minimal bare command — no secrets.
    let config_path = sandbox.join(".hermes/config.yaml");
    let content = std::fs::read_to_string(&config_path).expect("generated config");
    assert!(content.contains("mcp_servers:"), "{content}");
    assert!(content.contains("  leantime:"), "{content}");
    assert!(!content.contains("lt_"), "no API key literal: {content}");
    assert!(
        !content.contains("LEANTIME_API"),
        "no API key env: {content}"
    );

    // 3. Hermes's own probe accepts the generated file (HOME points at the
    // sandbox so hermes reads THIS config). The connect spawns leantmcp,
    // which resolves its credentials from the SANDBOX keyring (seeded by
    // setup's ensure_keyring from the env we passed).
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(240),
        tokio::process::Command::new(&hermes)
            .args(["mcp", "test", "leantime"])
            .env("HOME", &sandbox)
            .env("USERPROFILE", &sandbox)
            .stdin(std::process::Stdio::null())
            .output(),
    )
    .await
    .expect("hermes mcp test timed out after 240s")
    .expect("spawn hermes mcp test");
    assert!(
        out.status.success(),
        "hermes mcp test failed (exit {:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let _ = std::fs::remove_dir_all(&sandbox);
    println!("✓ setup hermes → hermes mcp test: full loop green");
}
